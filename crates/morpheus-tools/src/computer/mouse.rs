//! Pointer (mouse) component - validation and dispatch of pointer steps.
//!
//! This is a COMPONENT, not a tool: it knows how to validate and execute
//! ONE pointer step (click/double_click/right_click/move/down/up/scroll/
//! drag) against either desktop coordinates or an accessibility-tree
//! element, and nothing else. The pipeline tools (`computer_control`)
//! compose it with the keyboard ([`super::keyboard`]) and wait engines;
//! any future tool that needs pixel-precise mouse input can reuse it
//! without carrying the pipelines along.
//!
//! Targeting comes in two forms, validated to be mutually exclusive: raw
//! coordinates (`x`/`y`, position-dependent) or the element form
//! (`app`/`pid`/`surface` + `selector`), whose point resolves from the
//! element's CURRENT bounds at dispatch time - never stale.
use std::{
    sync::{Mutex, atomic::AtomicBool},
    time::Duration,
};

use xa11y::{Anchor, ClickOptions, ClickTarget, Key, MouseButton, Point, ScrollDelta};

use super::keyboard;
use super::snapshot::DEFAULT_TIMEOUT_MS;
use super::types::{ComputerControl, ObservedPointer, PointerAction, PointerAnchor};

static HELD_BUTTONS: Mutex<Vec<MouseButton>> = Mutex::new(Vec::new());

pub(super) fn has_held_buttons() -> bool {
    !HELD_BUTTONS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .is_empty()
}

pub(super) fn remember_held_button(button: MouseButton) {
    let mut held = HELD_BUTTONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if !held.contains(&button) {
        held.push(button);
    }
}

pub(super) fn release_button(sim: &xa11y::InputSim, button: MouseButton) -> xa11y::Result<()> {
    sim.mouse().up(button)?;
    HELD_BUTTONS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .retain(|held| *held != button);
    Ok(())
}

/// Minimum duration of a `drag` movement - below this the interpolation
/// degenerates to a jump, which drops intermediate hover/enter events.
pub const MIN_DRAG_MS: u64 = 50;

/// Default duration of a `drag` movement, in milliseconds.
pub const DEFAULT_DRAG_MS: u64 = 150;
const MAX_DRAG_MS: u64 = 10_000;

/// Pointer-step validation: one target form (coordinates XOR element, or
/// neither for `up`), action-specific fields, drag endpoint pairing.
///
/// `tool` names the calling pipeline in the error messages, so a future
/// consumer reports its own name instead of a hardcoded one.
///
/// # Errors
///
/// Returns `Err` for a partial coordinate pair, both target forms at once,
/// a targetless action other than `up`, a leaked element scope
/// (`app`/`pid` without `selector` or vice versa), `name` and `pid`
/// together, a 0-based `nth`/`count`, a stray `anchor`, a `scroll` without
/// deltas, a malformed drag (mixed endpoint forms, missing end point), a
/// `count`/`held`/`duration_ms`/`x2`/`y2`/`to_selector` applied to an
/// action that does not take it, or a `duration_ms` under [`MIN_DRAG_MS`].
pub fn validate(step: &ComputerControl, tool: &str) -> Result<(), String> {
    let action = step.action.unwrap_or_default();
    // Partial coordinates are a mistake, never a "default the other axis" -
    // a lone `x` would otherwise dispatch at (x, 0).
    if step.x.is_some() != step.y.is_some() {
        return Err(format!("{tool}: coordinates require BOTH `x` and `y`"));
    }
    let has_point = step.x.is_some() || step.y.is_some();
    let has_element = step.selector.is_some()
        || step.app.is_some()
        || step.pid.is_some()
        || step.surface.is_some();

    if let Some(target) = &step.observed {
        if has_point || has_element || step.nth.is_some() {
            return Err(format!(
                "{tool}: observed cannot be combined with coordinates, a selector, or an app scope"
            ));
        }
        if matches!(action, PointerAction::Drag | PointerAction::Up) {
            return Err(format!("{tool}: observed is unavailable for drag and up"));
        }
        match target {
            ObservedPointer::Element(element)
                if !element.observation_id.trim().is_empty() && element.element_id > 0 => {}
            ObservedPointer::Image(point)
                if !point.observation_id.trim().is_empty()
                    && point.image_x >= 0
                    && point.image_y >= 0
                    && step.anchor.is_none() => {}
            _ => {
                return Err(format!(
                    "{tool}: provide valid observation coordinates or a positive element ID; anchor applies to elements"
                ));
            }
        }
    }
    // Exactly one target form (or neither, which only `up` allows).
    if has_point && has_element {
        return Err(format!(
            "{tool}: use coordinates (`x`/`y`) OR the element form \
             (`app`/`pid`/`surface` + `selector`), not both"
        ));
    }
    if action != PointerAction::Up && !has_point && !has_element && step.observed.is_none() {
        return Err(format!(
            "{tool}: action `{}` requires a target - coordinates (`x`/`y`) \
             or the element form (`app`/`pid`/`surface` + `selector`)",
            action_name(action)
        ));
    }
    // Element form needs a selector AND exactly one root (app scope or a
    // shell surface - phase-6 field test: a surface+selector step is the
    // same element form, not a scope leak).
    if step.selector.is_some() && step.app.is_none() && step.pid.is_none() && step.surface.is_none()
    {
        return Err(format!(
            "{tool}: the element form requires `app`, `pid` or `surface` together with `selector`"
        ));
    }
    if (step.app.is_some() || step.pid.is_some() || step.surface.is_some())
        && step.selector.is_none()
    {
        return Err(format!(
            "{tool}: `app`/`pid`/`surface` without `selector` would leak the scope - \
             pass `selector`, or use coordinates (`x`/`y`)"
        ));
    }
    if step.app.is_some() && (step.pid.is_some() || step.surface.is_some()) {
        return Err(format!(
            "{tool}: target ONE of `app`/`pid`/`surface` - they cannot share a step"
        ));
    }
    if step.pid.is_some() && step.surface.is_some() {
        return Err(format!(
            "{tool}: target ONE of `app`/`pid`/`surface` - they cannot share a step"
        ));
    }
    if step.nth == Some(0) {
        return Err(format!(
            "{tool}: `nth` is 1-based; use 1 for the first match"
        ));
    }
    if step.nth.is_some() && step.selector.is_none() {
        return Err(format!("{tool}: `nth` requires `selector`"));
    }
    if step.anchor.is_some() && step.selector.is_none() && step.observed.is_none() {
        return Err(format!(
            "{tool}: `anchor` applies to the element form and requires `selector`"
        ));
    }

    match action {
        PointerAction::Scroll if step.dx.is_none() && step.dy.is_none() => {
            return Err(format!("{tool}: action `scroll` requires `dx` and/or `dy`"));
        }
        PointerAction::Drag => validate_drag(step, tool)?,
        // Click actions accept `count` and `held`.
        PointerAction::Click | PointerAction::DoubleClick | PointerAction::RightClick => {}
        // `count` and `held` are click/drag concepts - a `move`/`scroll`/
        // `down`/`up` carrying them is a mistake the model should hear about.
        _ => {
            if step.count.is_some() {
                return Err(format!(
                    "{tool}: `count` applies to click actions, not `{}`",
                    action_name(action)
                ));
            }
            if step.held.is_some() {
                return Err(format!(
                    "{tool}: `held` applies to click and drag actions, not `{}`",
                    action_name(action)
                ));
            }
        }
    }
    if step.count == Some(0) {
        return Err(format!(
            "{tool}: `count` is 1-based; use 1 for a single click"
        ));
    }
    if let Some(duration) = step.duration_ms {
        if action != PointerAction::Drag {
            return Err(format!("{tool}: `duration_ms` applies only to `drag`"));
        }
        if !(MIN_DRAG_MS..=MAX_DRAG_MS).contains(&duration) {
            return Err(format!(
                "{tool}: `duration_ms` must be {MIN_DRAG_MS}–{MAX_DRAG_MS}"
            ));
        }
    }
    // Drag endpoints are drag-only - a click carrying `x2`/`y2`/`to_selector`
    // is a mistake the model should hear about, not a silently ignored field.
    if action != PointerAction::Drag
        && (step.x2.is_some() || step.y2.is_some() || step.to_selector.is_some())
    {
        return Err(format!(
            "{tool}: `x2`/`y2`/`to_selector` are drag endpoints and apply \
             only to `drag`, not `{}`",
            action_name(action)
        ));
    }
    Ok(())
}

/// `drag` endpoint validation: both ends in the SAME form, no mixing.
fn validate_drag(step: &ComputerControl, tool: &str) -> Result<(), String> {
    let coord_end = step.x2.is_some() || step.y2.is_some();
    let start_is_coord = step.x.is_some() || step.y.is_some();
    let start_is_element = step.selector.is_some();

    if coord_end && (step.x2.is_none() || step.y2.is_none()) {
        return Err(format!(
            "{tool}: `drag` by coordinates requires both `x2` and `y2`"
        ));
    }
    if coord_end && step.to_selector.is_some() {
        return Err(format!(
            "{tool}: `drag` end is either `x2`/`y2` OR `to_selector`, not both"
        ));
    }
    if start_is_element && coord_end {
        return Err(format!(
            "{tool}: `drag` endpoints must share a form - an element start pairs \
             with `to_selector`, a coordinate start with `x2`/`y2`"
        ));
    }
    if !start_is_element && step.to_selector.is_some() {
        return Err(format!(
            "{tool}: `to_selector` requires an element start (`app`/`pid`/`surface` + \
             `selector`)"
        ));
    }
    if start_is_element && step.to_selector.is_none() {
        return Err(format!(
            "{tool}: `drag` from an element requires `to_selector` for the end \
             point (element-to-element); use `x2`/`y2` with a coordinate start"
        ));
    }
    if start_is_coord && !coord_end {
        return Err(format!(
            "{tool}: `drag` requires an end point - `x2`/`y2` or `to_selector`"
        ));
    }
    Ok(())
}

/// Execute ONE validated pointer step. The element form resolves the point
/// from the element's CURRENT bounds at dispatch time (never stale); the
/// coordinate form passes through. Returns the step's report fragment.
pub fn run_step(
    sim: &xa11y::InputSim,
    step: &ComputerControl,
    tool: &str,
) -> Result<String, String> {
    if step.observed.is_some() {
        return Err(format!(
            "{tool}: observed targets require a Computer session"
        ));
    }
    run_at(sim, step, tool, None, &AtomicBool::new(false))
}

pub(super) fn run_at(
    sim: &xa11y::InputSim,
    step: &ComputerControl,
    tool: &str,
    observed: Option<Point>,
    cancelled: &AtomicBool,
) -> Result<String, String> {
    let action = step.action.unwrap_or_default();
    let button = parse_button(step.button.as_deref(), tool)?;
    let held = keyboard::parse_keys(step.held.as_deref().unwrap_or_default(), tool)?;
    let count = step.count.unwrap_or(1);

    // Resolve the effective point for actions that need one. `up` and the
    // button-state half of `down` run at the current cursor position.
    let root = step
        .selector
        .as_ref()
        .map(|_| target_root(step, tool))
        .transpose()?;
    let point: Option<Point> = if let Some(point) = observed {
        Some(point)
    } else if let Some(selector) = &step.selector {
        let element = resolve_element(
            root.as_ref().expect("an element action resolved its root"),
            selector,
            step.nth,
            tool,
        )?;
        Some(
            xa11y::point_for(&element, anchor(step.anchor.unwrap_or_default())).map_err(|e| {
                super::errors::render(tool, &format!("resolve point for `{selector}`"), &e)
            })?,
        )
    } else {
        match (step.x, step.y) {
            (Some(x), Some(y)) => Some(Point::new(x, y)),
            _ => None,
        }
    };

    // The drag's end point is resolved ONCE, before dispatch, and reused
    // for the report below - re-resolving `to_selector` after the drag ran
    // would let a UI change (e.g. the drop reordering the tree) turn a
    // successful drag into a spurious failure.
    let mut drag_to: Option<Point> = None;
    let result = match action {
        PointerAction::Click => sim.mouse().click_with(
            point_target(point),
            ClickOptions::new().button(button).count(count).held(held),
        ),
        // `count` is honored on EVERY click action: double_click defaults to
        // 2, right_click defaults to 1 - passing an explicit `count` always
        // wins, so `right_click` + count 2 is a double right-click.
        PointerAction::DoubleClick => sim.mouse().click_with(
            point_target(point),
            ClickOptions::new()
                .button(button)
                .count(step.count.unwrap_or(2))
                .held(held),
        ),
        PointerAction::RightClick => sim.mouse().click_with(
            point_target(point),
            ClickOptions::new()
                .button(MouseButton::Right)
                .count(count)
                .held(held),
        ),
        PointerAction::Move => sim
            .mouse()
            .move_to(point.expect("validated: move requires a target")),
        // `down` presses at the CURRENT cursor position, so an explicit
        // target must be moved to FIRST - otherwise a drag would start at
        // wherever the cursor happens to be while the output still claims
        // the requested coordinates.
        PointerAction::Down => {
            if let Some(p) = point {
                sim.mouse()
                    .move_to(p)
                    .map_err(|e| super::errors::render(tool, "move pointer", &e))?;
            }
            remember_held_button(button);
            sim.mouse().down(button)
        }
        PointerAction::Up => release_button(sim, button),
        PointerAction::Scroll => sim.mouse().scroll(
            point.expect("validated: scroll requires a target"),
            ScrollDelta {
                dx: step.dx.unwrap_or(0),
                dy: step.dy.unwrap_or(0),
            },
        ),
        PointerAction::Drag => {
            let from = point.expect("validated: drag requires a start target");
            let to = drag_end_point(step, root.as_ref(), tool)?;
            drag_to = Some(to);
            drag(
                sim,
                from,
                to,
                button,
                &held,
                Duration::from_millis(step.duration_ms.unwrap_or(DEFAULT_DRAG_MS)),
                cancelled,
            )
            .map_err(|error| format!("{tool}: {error}"))?;
            Ok(())
        }
    };
    result.map_err(|e| super::errors::render(tool, &action_name(action).to_lowercase(), &e))?;

    // Human-facing report with the EFFECTIVE point - for the element form
    // this is what the bounds resolved to at dispatch time, which makes a
    // mis-aimed click debuggable.
    let report = match action {
        PointerAction::Click | PointerAction::DoubleClick | PointerAction::RightClick => {
            let verb = match action {
                PointerAction::Click => "clicked",
                PointerAction::DoubleClick => "double-clicked",
                _ => "right-clicked",
            };
            let extra = match action {
                PointerAction::Click if count > 1 => format!(" x{count}"),
                _ => String::new(),
            };
            format!("{verb} {}{extra}", where_at(step, point))
        }
        PointerAction::Move => format!("moved to {}", where_at(step, point)),
        PointerAction::Down => format!("button down {}", where_at(step, point)),
        PointerAction::Up => format!(
            "released {}",
            step.button
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("left")
        ),
        PointerAction::Scroll => format!(
            "scrolled ({},{}) {}",
            step.dx.unwrap_or(0),
            step.dy.unwrap_or(0),
            where_at(step, point)
        ),
        PointerAction::Drag => {
            // Reuse the end point resolved BEFORE dispatch (finding from
            // review): re-resolving `to_selector` here could fail after the
            // drag already ran and report a success as an error.
            let to = drag_to.expect("drag arm resolved its end point before dispatch");
            format!("dragged {} → ({},{})", where_at(step, point), to.x, to.y)
        }
    };
    Ok(report)
}

/// Human-facing location of a pointer step's effect: the selector with its
/// resolved point, the bare point, or the cursor for targetless steps.
fn drag(
    sim: &xa11y::InputSim,
    from: Point,
    to: Point,
    button: MouseButton,
    modifiers: &[Key],
    duration: Duration,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    use super::execution;
    if has_held_buttons() {
        return Err("release previous pointer holds before dragging".into());
    }
    let mut acquired = Vec::new();
    let mut button_attempted = false;
    let result = (|| {
        execution::ensure_running(cancelled)?;
        sim.mouse()
            .move_to(from)
            .map_err(|error| error.to_string())?;
        for key in modifiers {
            if !keyboard::is_held(key) {
                acquired.push(key.clone());
                keyboard::remember_held_key(key.clone());
                sim.keyboard()
                    .down(key.clone())
                    .map_err(|error| error.to_string())?;
            }
        }
        button_attempted = true;
        remember_held_button(button);
        sim.mouse()
            .down(button)
            .map_err(|error| error.to_string())?;

        #[cfg(target_os = "linux")]
        let pointer = X11Pointer::open();
        #[cfg(target_os = "linux")]
        let mut last_pointer = pointer.as_ref().and_then(X11Pointer::position);
        let started = std::time::Instant::now();
        let frames = (duration.as_millis() / 12).max(2) as u32;
        for frame in 1..=frames {
            let progress = f64::from(frame) / f64::from(frames);
            let due = duration.mul_f64(progress);
            execution::pause(cancelled, due.saturating_sub(started.elapsed()))?;
            #[cfg(target_os = "linux")]
            if let Some(pointer) = &pointer
                && let (Some(last), Some(current)) = (last_pointer, pointer.position())
                && current != last
            {
                return Err("the pointer moved outside the drag path".into());
            }
            let eased = progress * progress * (3.0 - 2.0 * progress);
            let lerp = |start: i32, end: i32| {
                (f64::from(start) + (f64::from(end) - f64::from(start)) * eased).round() as i32
            };
            sim.mouse()
                .move_to(Point::new(lerp(from.x, to.x), lerp(from.y, to.y)))
                .map_err(|error| error.to_string())?;
            #[cfg(target_os = "linux")]
            {
                last_pointer = pointer.as_ref().and_then(X11Pointer::position);
            }
        }
        Ok::<(), String>(())
    })();
    let mut errors = Vec::new();
    if let Err(error) = result {
        errors.push(error);
    }
    if button_attempted && let Err(error) = release_button(sim, button) {
        errors.push(format!("release drag button: {error}"));
    }
    for key in acquired.iter().rev() {
        if let Err(error) = keyboard::release_tracked_key(sim, key) {
            errors.push(format!("release drag modifier: {error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join(". "))
    }
}

#[cfg(target_os = "linux")]
struct X11Pointer(x11rb::rust_connection::RustConnection, u32);

#[cfg(target_os = "linux")]
impl X11Pointer {
    fn open() -> Option<Self> {
        use x11rb::connection::Connection;
        if keyboard::linux_text::uses_wayland() {
            return None;
        }
        let (conn, screen) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        Some(Self(conn, root))
    }

    fn position(&self) -> Option<(i16, i16)> {
        use x11rb::protocol::xproto::ConnectionExt;
        let position = self.0.query_pointer(self.1).ok()?.reply().ok()?;
        position
            .same_screen
            .then_some((position.root_x, position.root_y))
    }
}

fn where_at(step: &ComputerControl, point: Option<Point>) -> String {
    match (step.selector.as_deref(), point) {
        (Some(sel), Some(p)) => format!("`{sel}` @{},{}", p.x, p.y),
        (Some(sel), None) => format!("`{sel}`"),
        (None, Some(p)) => format!("@{},{}", p.x, p.y),
        (None, None) => "at the current position".into(),
    }
}

enum PointerRoot {
    App(xa11y::App),
    Surface(xa11y::ShellSurface),
}

impl PointerRoot {
    fn name(&self) -> &str {
        match self {
            Self::App(app) => &app.name,
            Self::Surface(surface) => &surface.name,
        }
    }

    fn locator(&self, selector: &str) -> xa11y::Locator {
        match self {
            Self::App(app) => app.locator(selector),
            Self::Surface(surface) => surface.locator(selector),
        }
    }
}

fn target_root(step: &ComputerControl, tool: &str) -> Result<PointerRoot, String> {
    let timeout = Duration::from_millis(DEFAULT_TIMEOUT_MS);
    if let Some(surface) = step.surface {
        super::surface::resolve(surface, timeout)
            .map(PointerRoot::Surface)
            .map_err(|error| format!("{tool}: {error}"))
    } else {
        super::resolve_app(step.app.as_deref(), step.pid, timeout, tool).map(PointerRoot::App)
    }
}

fn resolve_element(
    root: &PointerRoot,
    selector: &str,
    nth: Option<usize>,
    tool: &str,
) -> Result<xa11y::Element, String> {
    super::select_target(&root.locator(selector), nth, tool)?.ok_or_else(|| {
        format!(
            "{tool}: no element matches `{selector}` in {:?}",
            root.name()
        )
    })
}

fn drag_end_point(
    step: &ComputerControl,
    root: Option<&PointerRoot>,
    tool: &str,
) -> Result<Point, String> {
    if let Some(to_selector) = &step.to_selector {
        let element = resolve_element(
            root.expect("an element drag has a target root"),
            to_selector,
            None,
            tool,
        )?;
        xa11y::point_for(&element, anchor(step.anchor.unwrap_or_default()))
            .map_err(|error| super::errors::render(tool, "resolve drag end point", &error))
    } else {
        Ok(Point::new(
            step.x2.expect("validated: drag end coordinates"),
            step.y2.expect("validated: drag end coordinates"),
        ))
    }
}

/// Wrap the resolved point into a [`ClickTarget`] (both forms land as a
/// point by the time the click runs - the element's bounds were just read).
fn point_target(point: Option<Point>) -> ClickTarget<'static> {
    ClickTarget::Point(point.unwrap_or(Point::new(0, 0)))
}

/// Parse a button name (`left`/`right`/`middle`).
pub fn parse_button(name: Option<&str>, tool: &str) -> Result<MouseButton, String> {
    match name.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        None | Some("left") | Some("") => Ok(MouseButton::Left),
        Some("right") => Ok(MouseButton::Right),
        Some("middle") => Ok(MouseButton::Middle),
        Some(other) => Err(format!(
            "{tool}: unknown button `{other}` (expected left, right or middle)"
        )),
    }
}

/// Map the wire anchor to xa11y's [`Anchor`].
pub fn anchor(value: PointerAnchor) -> Anchor {
    match value {
        PointerAnchor::Center => Anchor::Center,
        PointerAnchor::TopLeft => Anchor::TopLeft,
        PointerAnchor::TopRight => Anchor::TopRight,
        PointerAnchor::BottomLeft => Anchor::BottomLeft,
        PointerAnchor::BottomRight => Anchor::BottomRight,
    }
}

/// Wire-facing name of a pointer action.
pub fn action_name(action: PointerAction) -> &'static str {
    match action {
        PointerAction::Click => "click",
        PointerAction::DoubleClick => "double_click",
        PointerAction::RightClick => "right_click",
        PointerAction::Move => "move",
        PointerAction::Down => "down",
        PointerAction::Up => "up",
        PointerAction::Scroll => "scroll",
        PointerAction::Drag => "drag",
    }
}
