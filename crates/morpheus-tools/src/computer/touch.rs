//! Semantic (accessibility-action) component - validation and dispatch of
//! element-action steps.
//!
//! This is a COMPONENT, not a tool: it knows how to validate and execute
//! ONE semantic action (`press`, `toggle`, `set_value`, …) on the element
//! matched by `selector` in a target app, auto-waiting for the element to
//! become visible and enabled, and nothing else. The pipeline tools
//! (`computer_act`) compose it with the keyboard ([`super::keyboard`]) and
//! wait engines; a future tool that needs semantic element actions can
//! reuse it without carrying the pipelines along.
//!
//! Exception kept from the former `computer_touch`: `scroll_into_view`
//! waits only for the element to EXIST - its purpose is to bring a
//! not-yet-visible element into view, so visibility would deadlock it.
use std::{sync::atomic::AtomicBool, time::Duration};

use super::snapshot::DEFAULT_TIMEOUT_MS;
use super::types::{ActAction, ComputerAct};

/// Semantic-step validation: an element target (`selector` + exactly one
/// app scope) and the action's payload.
///
/// `tool` names the calling pipeline in the error messages, so a future
/// consumer reports its own name instead of a hardcoded one.
///
/// # Errors
///
/// Returns `Err` for a missing/blank `selector`, `name` and `pid`
/// together, no app scope at all, a 0-based `nth`, or a missing payload -
/// `set_value`/`type_text`/`perform_action` need `value`,
/// `set_numeric_value` needs `numeric_value`, `select_text` needs a
/// well-formed `range` (exactly two numbers, start <= end).
pub fn validate(step: &ComputerAct, tool: &str) -> Result<(), String> {
    if let Some(target) = &step.observed {
        if target.observation_id.trim().is_empty() || target.element_id == 0 {
            return Err(format!(
                "{tool}: observed requires an observation ID and a positive element ID"
            ));
        }
        if step.selector.is_some()
            || step.name.is_some()
            || step.pid.is_some()
            || step.surface.is_some()
            || step.nth.is_some()
        {
            return Err(format!(
                "{tool}: observed cannot be combined with an app, surface, selector, or nth"
            ));
        }
    } else {
        if step
            .selector
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            return Err(format!(
                "{tool}: a semantic action requires `selector` (the element to act on); \
             use `key`/`text` for typing, or `wait` to pause"
            ));
        }
        super::surface::validate_act(step)?;
    }
    if step.nth == Some(0) {
        return Err(format!(
            "{tool}: `nth` is 1-based; use 1 for the first match"
        ));
    }
    if step.held.is_some() {
        return Err(format!(
            "{tool}: `held` applies to keyboard and pointer steps - a semantic action \
             carries no chord; chain a keyboard step via `then` if you need one"
        ));
    }

    validate_payload(step, tool)
}

pub(super) fn validate_payload(step: &ComputerAct, tool: &str) -> Result<(), String> {
    // Payload validation BEFORE dispatching, so a malformed call fails fast
    // instead of auto-waiting for an element that was never the problem.
    match step.action.unwrap_or_default() {
        ActAction::SetValue | ActAction::TypeText | ActAction::PerformAction
            if step.value.is_none() =>
        {
            return Err(format!(
                "{tool}: action `{}` requires `value`",
                action_name(step.action.unwrap_or_default())
            ));
        }
        ActAction::SetNumericValue if step.numeric_value.is_none() => {
            return Err(format!(
                "{tool}: action `set_numeric_value` requires `numeric_value`"
            ));
        }
        ActAction::SelectText => {
            let Some(range) = &step.range else {
                return Err(format!(
                    "{tool}: action `select_text` requires `range` [start, end]"
                ));
            };
            if range.len() != 2 {
                return Err(format!(
                    "{tool}: `range` takes exactly 2 numbers [start, end], got {}",
                    range.len()
                ));
            }
            if range[0] > range[1] {
                return Err(format!(
                    "{tool}: `range` start ({}) must be <= end ({})",
                    range[0], range[1]
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Execute ONE validated semantic action: resolve the target (app or shell
/// surface), match the selector (auto-waiting for visible + enabled),
/// invoke the action. Returns the step's report fragment.
pub fn run_step(step: &ComputerAct, tool: &str) -> Result<String, String> {
    run_cancellable(step, tool, None)
}

pub(super) fn run_cancellable(
    step: &ComputerAct,
    tool: &str,
    cancelled: Option<&AtomicBool>,
) -> Result<String, String> {
    if step.observed.is_some() {
        return Err(format!(
            "{tool}: observed targets require a Computer session"
        ));
    }
    let timeout = Duration::from_millis(step.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS));
    let selector = step
        .selector
        .as_deref()
        .expect("validated: semantic step carries a selector");
    let action = step.action.unwrap_or_default();

    // Shell-surface targeting: same selector flow, rooted at the surface
    // (validated: exactly one of name/pid/surface).
    if let Some(surface_kind) = step.surface {
        let surface =
            super::surface::resolve(surface_kind, timeout).map_err(|e| format!("{tool}: {e}"))?;
        return run_step_on_surface(step, surface, timeout, tool, cancelled);
    }
    let app = super::resolve_app(step.name.as_deref(), step.pid, timeout, tool)?;
    let locator = app.locator(selector.trim());
    dispatch_action(&locator, action, step, app.name, timeout, tool, cancelled)
}

/// Run a validated semantic step against an ALREADY-RESOLVED surface -
/// shared by the production path (singleton provider) and the tests (mock
/// provider handle built via `ShellSurface::by_kind_with`).
pub(crate) fn run_step_on_surface(
    step: &ComputerAct,
    surface: xa11y::ShellSurface,
    timeout: Duration,
    tool: &str,
    cancelled: Option<&AtomicBool>,
) -> Result<String, String> {
    let selector = step
        .selector
        .as_deref()
        .expect("validated: semantic step carries a selector");
    let action = step.action.unwrap_or_default();
    let locator = surface.locator(selector.trim());
    dispatch_action(
        &locator,
        action,
        step,
        surface.name,
        timeout,
        tool,
        cancelled,
    )
}

/// Invoke the action on an already-built locator and format the report
/// fragment - shared by the app and surface paths.
fn dispatch_action(
    locator: &xa11y::Locator,
    action: ActAction,
    step: &ComputerAct,
    target_name: String,
    timeout: Duration,
    tool: &str,
    cancelled: Option<&AtomicBool>,
) -> Result<String, String> {
    let selector = step
        .selector
        .as_deref()
        .expect("validated: semantic step carries a selector");
    let deadline = std::time::Instant::now();
    let check_cancelled = || cancelled.map_or(Ok(()), super::execution::ensure_running);
    let element = loop {
        check_cancelled()?;
        if let Some(element) = super::select_target(locator, step.nth, tool)?
            && usable(&element, action, step.value.as_deref())
        {
            break element;
        }
        let remaining = timeout.saturating_sub(deadline.elapsed());
        if remaining.is_zero() {
            return Err(format!(
                "{tool}: selector `{selector}` did not resolve to an actionable element"
            ));
        }
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    };
    check_cancelled()?;
    dispatch(&element, action, step, tool, false)?;
    Ok(format!(
        "{} `{}` ({})",
        action_name(action),
        selector,
        target_name
    ))
}

pub(super) fn usable(element: &xa11y::Element, action: ActAction, value: Option<&str>) -> bool {
    let can_reach_hidden = action == ActAction::ScrollIntoView
        || (action == ActAction::PerformAction
            && matches!(
                value,
                Some(
                    "activate" | "minimize" | "maximize" | "enter_fullscreen" | "restore" | "close"
                )
            ));
    element.states.enabled && (element.states.visible || can_reach_hidden)
}

pub(super) fn run_observed(
    step: &ComputerAct,
    element: &xa11y::Element,
    tool: &str,
) -> Result<String, String> {
    let action = step.action.unwrap_or_default();
    if !usable(element, action, step.value.as_deref()) {
        return Err("the observed element is hidden or disabled. Take a fresh snapshot.".into());
    }
    dispatch(element, action, step, tool, true)?;
    Ok(format!(
        "{} {} {:?}",
        action_name(action),
        element.role,
        element.name.as_deref().unwrap_or("")
    ))
}

fn dispatch(
    element: &xa11y::Element,
    action: ActAction,
    step: &ComputerAct,
    tool: &str,
    require_focus: bool,
) -> Result<(), String> {
    let result = match action {
        ActAction::Press => element.press(),
        ActAction::Focus => element.focus(),
        ActAction::Blur => element.blur(),
        ActAction::Toggle => element.toggle(),
        ActAction::Select => element.select(),
        ActAction::Expand => element.expand(),
        ActAction::Collapse => element.collapse(),
        ActAction::ShowMenu => element.show_menu(),
        ActAction::Increment => element.increment(),
        ActAction::Decrement => element.decrement(),
        ActAction::ScrollIntoView => element.scroll_into_view(),
        ActAction::SetValue => {
            let value = step.value.as_deref().unwrap_or_default();
            // A slider/spinner rejects text input (no ValuePattern), but the
            // model's value may still be numeric - retry through the
            // RangeValue path `set_numeric_value` uses before giving up.
            match element.set_value(value) {
                Err(xa11y::Error::TextValueNotSupported) => match value.trim().parse::<f64>() {
                    Ok(numeric) => element.set_numeric_value(numeric),
                    // Not numeric: keep the original text-input rejection.
                    Err(_) => Err(xa11y::Error::TextValueNotSupported),
                },
                result => result,
            }
        }
        ActAction::SetNumericValue => {
            element.set_numeric_value(step.numeric_value.unwrap_or_default())
        }
        ActAction::SelectText => {
            let range = step.range.as_deref().unwrap_or_default();
            element.select_text(
                range.first().copied().unwrap_or(0),
                range.get(1).copied().unwrap_or(0),
            )
        }
        ActAction::TypeText => {
            let value = step.value.as_deref().unwrap_or_default();
            // Insertion happens at the caret of the FOCUSED element: focusing
            // the target first keeps a successful call from typing into
            // whatever happened to hold focus. A platform that cannot focus
            // still gets its chance - the insertion error says what to do.
            let focus = if element.states.focused {
                Ok(())
            } else {
                element.focus()
            };
            if require_focus {
                focus.and_then(|()| element.type_text(value))
            } else {
                element.type_text(value)
            }
        }
        ActAction::PerformAction => {
            element.perform_action(step.value.as_deref().unwrap_or_default())
        }
    };
    result.map_err(|e| {
        let mut message = super::errors::render(tool, &action_name(action).to_lowercase(), &e);
        // The element usually knows which actions it does accept; say so
        // instead of only suggesting verbs from its role.
        if matches!(e, xa11y::Error::ActionNotSupported { .. }) {
            let data = element.data();
            if !data.actions.is_empty() {
                message.push_str(&format!(
                    " - declared actions: [{}]",
                    data.actions.join(", ")
                ));
            }
            if let Some(description) = data.description.as_deref() {
                message.push_str(&format!(" - description: {description:?}"));
            }
        }
        message
    })?;

    Ok(())
}

/// Wire-facing name of an action (matches the `snake_case` serde renaming).
pub fn action_name(action: ActAction) -> &'static str {
    match action {
        ActAction::Press => "press",
        ActAction::Focus => "focus",
        ActAction::Blur => "blur",
        ActAction::Toggle => "toggle",
        ActAction::Select => "select",
        ActAction::Expand => "expand",
        ActAction::Collapse => "collapse",
        ActAction::ShowMenu => "show_menu",
        ActAction::Increment => "increment",
        ActAction::Decrement => "decrement",
        ActAction::ScrollIntoView => "scroll_into_view",
        ActAction::SetValue => "set_value",
        ActAction::SetNumericValue => "set_numeric_value",
        ActAction::SelectText => "select_text",
        ActAction::TypeText => "type_text",
        ActAction::PerformAction => "perform_action",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xa11y::App;

    #[test]
    fn semantic_restore_can_reach_a_minimized_window() {
        let app = App::by_name_with(xa11y::mock::build_provider(), "TestApp", Duration::ZERO)
            .expect("mock application");
        let locator = app.locator("window");
        locator.minimize().expect("minimize mock window");
        assert!(!locator.element().unwrap().states.visible);

        let step = ComputerAct {
            selector: Some("window".into()),
            action: Some(ActAction::PerformAction),
            value: Some("restore".into()),
            ..Default::default()
        };
        dispatch_action(
            &locator,
            ActAction::PerformAction,
            &step,
            app.name,
            Duration::ZERO,
            "computer_act",
            None,
        )
        .expect("restore must reach the hidden window");
        assert!(locator.element().unwrap().states.visible);
    }
}
