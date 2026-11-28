//! Desktop computer-control tools: observe native application UIs and
//! interact with them through the OS accessibility tree (xa11y), screen
//! captures, and synthetic pointer/keyboard input.
//!
//! The layout separates COMPONENTS from PIPELINES:
//!
//! - Components own one input KIND - validation and dispatch of a single
//!   step, reusable by any tool without carrying pipelines along:
//!   [`mouse`] (click/scroll/drag at coordinates or elements),
//!   [`keyboard`] (keys/text/wait + the shared input simulator) and
//!   [`touch`] (semantic accessibility actions on elements).
//! - Pipelines own one TOOL - chain walking (`then` with `&&` semantics),
//!   step classification and the wire schema, composing the components:
//!   [`control`] (pointer + keyboard at raw coordinates or elements),
//!   [`act`] (semantic + keyboard on accessibility-tree elements) and
//!   [`windows`] (list or one window-manager verb on an app's windows).
//! - Observation tools are standalone: [`apps`], [`snapshot`],
//!   [`screenshot`] (with optional disk save). [`wait`] is the blocking
//!   observation twin of `computer_screenshot`: `state`, `value` or
//!   `event` modes decide whether the deliverable is a live tree, an
//!   element snapshot or a platform event.
//!
//! The two pipelines share the same schema skeleton on purpose (`then` →
//! `then` → `wait`): the model learns the shape once and only the step
//! kinds differ per tool.
//!
//! All xa11y calls are blocking, so every operation runs on tokio's
//! blocking pool and returns an owned result.

pub mod act;
pub mod apps;
pub mod control;
pub mod errors;
mod execution;
pub mod keyboard;
pub mod mouse;
mod observation;
mod pointer_target;
mod recovery;
pub mod routine;
pub mod screenshot;
pub mod sequence;
pub mod snapshot;
pub mod surface;
pub mod touch;
pub mod types;
mod verify;
pub mod wait;
pub mod windows;

#[cfg(test)]
mod test;

pub use act::act;
pub use apps::AppsResult;
pub use apps::apps;
pub use control::control;
pub use routine::{
    ComputerRoutine, ComputerRoutineList, PreparedRoutine, RoutineOutput, RoutineSummary,
};
pub use screenshot::screenshot;
pub use sequence::{ComputerSequence, SequenceOutput, SequenceStep};
pub use snapshot::snapshot;
pub use types::{
    ActAction, ActGuard, ActOutput, AppInfo, AppsOutput, AppsTarget, ComputerAct, ComputerApps,
    ComputerControl, ComputerScreenshot, ComputerSnapshot, ComputerWait, ComputerWindows,
    ControlOutput, ElementStates, FocusedElement, FocusedOutput, GuardedStatus, GuardedStep,
    ObservedElement, ObservedPoint, ObservedPointer, PointerAction, PointerAnchor, ReopenAction,
    ReopenTarget, ScreenshotOutput, SnapshotFormat, SnapshotOutput, StateNode, ToggleState,
    UiCondition, WaitEvent, WaitObservation, WaitOutput, WaitResult, WaitState, WaitedEvent,
    WaitedEventTarget, WindowAction, WindowBounds, WindowInfo, WindowManageOutput, WindowsOutput,
    WindowsResult,
};
pub use wait::wait;
pub use windows::windows;

use xa11y::AppExt;

use crate::ToolDescription;

/// Resolve a unique application in one lookup budget.
pub(crate) fn resolve_app(
    name: Option<&str>,
    pid: Option<u32>,
    timeout: std::time::Duration,
    tool: &str,
) -> Result<xa11y::App, String> {
    use std::time::{Duration, Instant};

    let field = match tool {
        "computer_control" | "computer_screenshot" => "app",
        _ => "name",
    };
    let name = name.map(str::trim).filter(|name| !name.is_empty());
    let name = match (name, pid) {
        (Some(name), None) => name,
        (None, Some(pid)) => {
            return xa11y::App::by_pid(pid, timeout)
                .map_err(|error| errors::render_app_miss(tool, &error));
        }
        (None, None) => return Err(format!("{tool}: provide `{field}` or `pid`")),
        (Some(_), Some(_)) => return Err(format!("{tool}: provide `{field}` or `pid`, only one")),
    };
    let started = Instant::now();
    loop {
        let mut apps = xa11y::App::list().map_err(|error| errors::render_app_miss(tool, &error))?;
        let mut applications = std::collections::HashSet::new();
        apps.retain(|app| {
            app.pid
                .is_none_or(|pid| applications.insert((pid, app.name.clone())))
        });
        let names: Vec<_> = apps.iter().map(|app| app.name.as_str()).collect();
        match app_match(name, &names) {
            Ok(Some(index)) => return Ok(apps.swap_remove(index)),
            Ok(None) => {}
            Err(indices) => {
                let matches: Vec<_> = indices
                    .iter()
                    .map(|index| {
                        let app = &apps[*index];
                        format!("{:?} (PID {:?})", app.name, app.pid)
                    })
                    .collect();
                return Err(format!(
                    "{tool}: `{field}` {name:?} is ambiguous. Use a PID from {}.",
                    matches.join(", ")
                ));
            }
        }
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(format!(
                "{tool}: no app matches `{field}` {name:?}. Check computer_apps for running names or target transient UI with `surface`."
            ));
        }
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

fn app_match(needle: &str, names: &[&str]) -> Result<Option<usize>, Vec<usize>> {
    let needle = needle.trim();
    if needle.is_empty() {
        return Ok(None);
    }
    let normalized = needle.to_lowercase();
    let mut matches = [Vec::new(), Vec::new(), Vec::new()];
    for (i, candidate) in names.iter().enumerate() {
        let candidate = candidate.trim();
        let folded = candidate.to_lowercase();
        if candidate == needle {
            matches[0].push(i);
        } else if folded == normalized {
            matches[1].push(i);
        } else if !folded.is_empty()
            && (folded.contains(&normalized) || normalized.contains(&folded))
        {
            matches[2].push(i);
        }
    }
    for tier in matches {
        match tier.as_slice() {
            [] => {}
            [index] => return Ok(Some(*index)),
            _ => return Err(tier),
        }
    }
    Ok(None)
}

/// Select a single target before dispatch. Explicit ordinals keep their
/// existing meaning, while a broad selector must identify one element.
pub(crate) fn select_target(
    locator: &xa11y::Locator,
    nth: Option<usize>,
    tool: &str,
) -> Result<Option<xa11y::Element>, String> {
    let elements = locator
        .elements()
        .map_err(|error| errors::render(tool, "resolve selector", &error))?;
    if let Some(nth) = nth {
        let index = nth
            .checked_sub(1)
            .ok_or_else(|| format!("{tool}: nth is 1-based"))?;
        return Ok(elements.into_iter().nth(index));
    }
    if elements.len() > 1 {
        let names = elements
            .iter()
            .take(5)
            .map(|element| {
                format!(
                    "{} {:?}",
                    element.role,
                    element.name.as_deref().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "{tool}: selector matched {} elements ({names}). Narrow the selector or specify nth.",
            elements.len()
        ));
    }
    Ok(elements.into_iter().next())
}

/// Process-wide input simulator shared by every computer-control step.
///
/// The Wayland backend owns a `uinput` device created per `InputSim`;
/// rebuilding it per call would split a `down`/`up` (or drag) sequence
/// across devices and lose the held button. Sharing one instance keeps
/// button state continuous across tool calls.
pub(crate) fn shared_input_sim() -> Result<xa11y::InputSim, String> {
    static SIM: std::sync::OnceLock<Result<xa11y::InputSim, String>> = std::sync::OnceLock::new();
    SIM.get_or_init(|| {
        xa11y::input_sim().map_err(|e| errors::render("computer", "initialize input backend", &e))
    })
    .clone()
}

/// Shared-state wrapper for computer-control tool operations.
///
/// Carries the MCP tool descriptions so the harness can register the
/// tools and the current session’s observation references.
pub struct Computer {
    observations: observation::Observations,
    routines: routine::Routines,
    /// MCP Tool description for `computer_apps`.
    pub description_apps: ToolDescription,
    /// MCP Tool description for `computer_snapshot`.
    pub description_snapshot: ToolDescription,
    /// MCP Tool description for `computer_wait` (blocking state wait).
    pub description_wait: ToolDescription,
    /// MCP Tool description for `computer_screenshot`.
    pub description_screenshot: ToolDescription,
    /// MCP Tool description for `computer_act` (semantic pipeline on a11y
    /// elements).
    pub description_act: ToolDescription,
    /// MCP Tool description for `computer_control` (pointer + keyboard
    /// pipeline).
    pub description_control: ToolDescription,
    /// MCP Tool description for a mixed, window-scoped sequence.
    pub description_sequence: ToolDescription,
    pub description_routine: ToolDescription,
    pub description_routine_list: ToolDescription,
    /// MCP Tool description for `computer_windows` (window list +
    /// management).
    pub description_windows: ToolDescription,
}

impl Default for Computer {
    fn default() -> Self {
        Self::new()
    }
}

impl Computer {
    /// Create a new `Computer` with tool descriptions pre-configured.
    #[must_use]
    pub fn new() -> Self {
        Self {
            observations: observation::Observations::default(),
            routines: routine::Routines::default(),
            description_routine: routine::description(),
            description_routine_list: routine::list_description(),
            description_sequence: sequence::description(),
            description_apps: serde_json::json!({
                "name": "computer_apps",
                "description": concat!(
                    "List running desktop applications visible to the OS accessibility ",
                    "tree, with their PIDs and which one is in the foreground. Call ",
                    "this first to find the `name` or `pid` to pass to computer_snapshot ",
                    "and computer_act.",
                    "\n\nWith target \"focused\" (default \"all\") it instead reports the ",
                    "FOREGROUND application and the element inside it that currently ",
                    "holds keyboard focus (role, name, current value, role path) - the ",
                    "cheap focus check before keyboard input. Prefer computer_sequence ",
                    "to scope keyboard input to an expected focused element."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "target": {
                            "type": "string",
                            "enum": ["all", "focused"],
                            "description": "\"all\" (default) = every running app with PIDs and the foreground flag; \"focused\" = the foreground app plus the element holding keyboard focus inside it."
                        },
                        "timeout_ms": {
                            "type": "integer",
                            "minimum": 0,
                            "description": "How long to wait for a foreground application to exist, in milliseconds (default 3000). Applies only to target \"focused\"."
                        }
                    },
                    "required": []
                }
            }),
            description_snapshot: serde_json::json!({
                "name": "computer_snapshot",
                "description": concat!(
                    "Capture the accessibility tree of a desktop application as a ",
                    "compact outline (role, name, value and state flags of every ",
                    "element). Prefer ",
                    "this over a screenshot when you need structure: names and roles ",
                    "are exact. Prefer an observed target using the result's observation_id ",
                    "and the element_id printed on the target line. ",
                    "Each line carries the element's current state as plain tokens - ",
                    "disabled, hidden, focused, checked/unchecked/mixed, selected, ",
                    "expanded/collapsed, editable, busy, modal, required, active - so a ",
                    "disabled or hidden control, an open modal dialog (clicks outside it ",
                    "are ignored) or a required-but-empty field is visible BEFORE you ",
                    "try to act on it. Lines also carry `description=` (tooltip/help, ",
                    "often the only way to tell two same-named controls apart), ",
                    "`stable_id=` (a selector attribute that survives UI changes) and ",
                    "`actions=[…]` (the exact verbs the element accepts). A line reading ",
                    "`… children not read (depth limit)` means the subtree was CUT, not ",
                    "empty: raise max_depth. Optionally snapshot only the subtree ",
                    "matching a CSS-like selector; that match auto-waits up to ",
                    "`timeout_ms` instead of failing on the first try.",
                    "\n\nSelector patterns: `button`, `button[name='OK']`, ",
                    "`text_field[name^='Search']`, `text_field[name*='email']`, ",
                    "`group > button` (direct child), `window button` (descendant), ",
                    "`button:nth(2)`."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string",
                            "minLength": 1,
                            "description": "Application name (exact match, e.g. 'Safari'). Provide `name` or `pid` - exactly one."
                        },
                        "pid": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "Application process ID. Provide `name` or `pid` - exactly one."
                        },
                        "selector": {
                            "type": "string",
                            "description": "Optional CSS-like selector to snapshot only the matching subtree, e.g. \"window[name='Main'] > group\". The match auto-waits up to `timeout_ms`, so a snapshot taken right after a UI change reports the element instead of a miss."
                        },
                        "nth": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "1-based match index when `selector` matches multiple elements (default 1). Requires `selector`."
                        },
                        "max_depth": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 40,
                            "description": "Maximum snapshot depth (default 12, max 40). A branch cut here is marked `children not read` - it is unknown, not empty."
                        },
                        "format": {
                            "type": "string",
                            "enum": ["tree", "json"],
                            "description": "'tree' = compact indented outline (default); 'json' = structured JSON"
                        },
                        "timeout_ms": {
                            "type": "integer",
                            "minimum": 0,
                            "description": "How long to wait for the app (and, with `selector`, for the element to exist) to appear, in milliseconds (default 3000)."
                        },
                        "surface": {
                            "type": "string",
                            "enum": ["menu_bar", "status_items", "taskbar", "panel", "dock", "desktop", "flyout", "unknown"],
                            "description": "Target an OS SHELL SURFACE instead of an application - exactly one of `name`/`pid`/`surface`: menu_bar (macOS: File, Apple menu), status_items (tray/menu-bar extras), taskbar (Windows), panel (Linux), dock (macOS), desktop, flyout (Notification Center / Quick Settings / shell menus open RIGHT NOW - they exist only while open). Read-only: enumeration never opens, closes or focuses anything."
                        }
                    },
                    "anyOf": [
                        { "required": ["name"] },
                        { "required": ["pid"] },
                        { "required": ["surface"] }
                    ],
                    "allOf": [
                        {
                            "if": { "required": ["name"] },
                            "then": { "not": { "anyOf": [{ "required": ["pid"] }, { "required": ["surface"] }] } }
                        },
                        {
                            "if": { "required": ["pid"] },
                            "then": { "not": { "required": ["surface"] } }
                        },
                        {
                            "if": { "required": ["nth"] },
                            "then": { "required": ["selector"] }
                        }
                    ]
                }
            }),
            description_wait: serde_json::json!({
                "name": "computer_wait",
                "description": concat!(
                    "Block until an element of a desktop application reaches a state, ",
                    "until its VALUE matches, or until the app RAISES AN EVENT - or ",
                    "time out with a diagnosis of the LAST OBSERVED state. Replaces ",
                    "poll-loops (computer_snapshot → check → computer_snapshot …, each a ",
                    "full round trip): 'wait for the export to finish, then snapshot' is ",
                    "ONE call before the snapshot instead of N.",
                    "\n\ncomputer_act already auto-waits an element to be visible+enabled ",
                    "before acting - use computer_wait for the OTHER directions: waiting ",
                    "for things to DISAPPEAR (state \"detached\" - a dialog closed, a ",
                    "spinner went away; tolerates the element never having existed), to ",
                    "ENABLE later (\"enabled\"), to CLOSE (\"hidden\"), or to gain/lose ",
                    "keyboard focus (\"focused\"/\"unfocused\").",
                    "\n\nThree element conditions need no state flag: `value`/`value_contains` ",
                    "block until the element's value equals or contains a string - ",
                    "value='100%' for a progress bar, value_contains='Done' for a status ",
                    "label that may word differently across runs - and ",
                    "`numeric_value_gte` blocks until a slider/spinner/progress bar ",
                    "reaches a number (numeric_value_gte=100 for a 0..100 bar). The ",
                    "target may also be a SHELL SURFACE (`surface`) instead of an ",
                    "application, which is how you wait for a menu bar item, a flyout ",
                    "or a tray item to appear.",
                    "\n\nWith `event` instead of `selector` the wait is app-scoped and ",
                    "blocks until the platform accessibility stream raises the event: ",
                    "window_opened/window_closed/window_activated/window_deactivated, ",
                    "focus_changed, value_changed, text_changed, name_changed, ",
                    "state_changed (any flag), structure_changed, selection_changed, ",
                    "menu_opened, menu_closed, announcement (a live-region alert; no ",
                    "text payload - re-query the nearby alert element). The output names the kind and ",
                    "reports the event's target element (role, name, value) so you can ",
                    "act on it immediately. Platform support varies - e.g. window ",
                    "activate/deactivate events are NOT emitted on Windows.",
                    "\n\nRead-only: no input is sent and nothing moves, so this tool is ",
                    "allowed in every mode. On timeout the error names the condition and ",
                    "the last observed state - decide the next move from that instead of ",
                    "probing again."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string",
                            "minLength": 1,
                            "description": "Application name (exact match, e.g. 'Safari'). Provide `name` or `pid` - exactly one."
                        },
                        "pid": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "Application process ID. Provide `name` or `pid` - exactly one."
                        },
                        "selector": {
                            "type": "string",
                            "description": "CSS-like selector for the element to watch, e.g. \"progress_bar[name='Exporting…']\". Required unless `event` is used (event waits are app-scoped, no selector)."
                        },
                        "nth": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "1-based match index when `selector` matches multiple elements (default 1)."
                        },
                        "state": {
                            "type": "string",
                            "enum": ["attached", "detached", "visible", "hidden", "enabled", "disabled", "focused", "unfocused"],
                            "description": "The condition to wait for (default \"visible\"): \"attached\" = exists; \"detached\" = gone (or never existed); \"visible\" = exists and is visible; \"hidden\" = hidden or gone; \"enabled\"/\"disabled\"; \"focused\"/\"unfocused\". Mutually exclusive with `value`/`value_contains`/`numeric_value_gte`."
                        },
                        "numeric_value_gte": {
                            "type": "number",
                            "description": "Block until the element's NUMERIC value reaches at least this number (slider, spinner, progress bar). Requires `selector`; mutually exclusive with `state`/`value`/`value_contains`."
                        },
                        "surface": {
                            "type": "string",
                            "enum": ["menu_bar", "status_items", "taskbar", "panel", "dock", "desktop", "flyout", "unknown"],
                            "description": "Target an OS SHELL SURFACE instead of an application (element modes only; exactly one of `name`/`pid`/`surface`)."
                        },
                        "value": {
                            "type": "string",
                            "description": "Block until the element's value EQUALS this string (e.g. \"100%\"). Requires `selector`."
                        },
                        "value_contains": {
                            "type": "string",
                            "description": "Block until the element's value CONTAINS this substring (e.g. a status label that may word differently across runs). Requires `selector`."
                        },
                        "event": {
                            "type": "string",
                            "enum": ["window_opened", "window_closed", "window_activated", "window_deactivated", "focus_changed", "value_changed", "text_changed", "name_changed", "state_changed", "structure_changed", "selection_changed", "menu_opened", "menu_closed", "announcement"],
                            "description": "App-scoped EVENT wait instead of an element wait: block until the app raises this event. Takes NO `selector`/`nth`/`state`/`value`/`value_contains`."
                        },
                        "timeout_ms": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 60000,
                            "description": "How long to wait for the condition, in milliseconds (default 10000, max 60000). A timeout is an ERROR carrying the last observed state - not a quiet false."
                        }
                    },
                    "anyOf": [
                        { "required": ["name"] },
                        { "required": ["pid"] },
                        { "required": ["surface"] }
                    ],
                    "allOf": [
                        {
                            "if": { "required": ["name"] },
                            "then": { "not": { "anyOf": [{ "required": ["pid"] }, { "required": ["surface"] }] } }
                        },
                        {
                            "if": { "required": ["pid"] },
                            "then": { "not": { "required": ["surface"] } }
                        },
                        {
                            "if": {
                                "not": { "required": ["event"] }
                            },
                            "then": { "required": ["selector"] }
                        },
                        {
                            "if": { "required": ["event"] },
                            "then": { "not": { "anyOf": [{ "required": ["selector"] }, { "required": ["nth"] }, { "required": ["state"] }, { "required": ["value"] }, { "required": ["value_contains"] }, { "required": ["numeric_value_gte"] }, { "required": ["surface"] }] } }
                        },
                        {
                            "if": { "anyOf": [{ "required": ["value"] }, { "required": ["value_contains"] }, { "required": ["numeric_value_gte"] }] },
                            "then": { "allOf": [
                                { "required": ["selector"] },
                                { "not": { "required": ["state"] } }
                            ] }
                        },
                        {
                            "if": { "required": ["value"] },
                            "then": { "not": { "anyOf": [{ "required": ["value_contains"] }, { "required": ["numeric_value_gte"] }] } }
                        },
                        {
                            "if": { "required": ["value_contains"] },
                            "then": { "not": { "required": ["numeric_value_gte"] } }
                        }
                    ]
                }
            }),
            description_screenshot: serde_json::json!({
                "name": "computer_screenshot",
                "description": concat!(
                    "If observation_id is returned, use it with the legend's element_id ",
                    "for annotated screenshots, or with image_x and image_y from the ",
                    "delivered image for plain screenshots. Plain image points are scoped ",
                    "to the window or surface seen during capture.\n\n",
                    "Capture the screen and return it as an image you can see. Use when visual ",
                    "layout matters; use computer_snapshot when you need exact element ",
                    "structure.",
                    "\n\nThree capture forms (exactly one): full display (omit every ",
                    "argument); `region` = [x, y, width, height] in desktop pixels; ",
                    "element capture = a ROOT together with a CSS-like `selector` ",
                    "(pixels under the element's current bounds; occluded elements ",
                    "are NOT raised first) - the root is `app`, `pid` or `surface` ",
                    "(an OS shell surface: menu_bar, status_items, taskbar, panel, ",
                    "dock, desktop, or a flyout open right now). Oversized captures ",
                    "are downscaled ",
                    "to `max_width` (default 1568); the output reports the DELIVERED ",
                    "image's dimensions, its desktop-space origin, and the desktop scale ",
                    "- map an image coordinate back to the screen as ",
                    "desktop = desktop_origin + image_coord * desktop_scale.",
                    "\n\nWith `annotate: true` the capture becomes SELECTOR-GROUNDED: every ",
                    "element of the app matching `selector` (default \"*\" = all) gets a ",
                    "labeled box drawn on the image, and the result carries a legend ",
                    "mapping each tag (`B7`) back to a round-trippable selector ",
                    "(`*:nth(7)`) you pass straight to computer_act - visual grounding ",
                    "without pixel coordinates. Requires `app` or `pid` (annotation groups ",
                    "must be application-scoped) and captures the full display; omissions ",
                    "and truncation (>100 matches) are reported - narrow the selector when ",
                    "truncated. Selectors must be single clauses: comma alternations ",
                    "(`\"button, link\"`) are rejected - pass one selector per intent.",
                    "\n\nWith `save_path` (absolute path) the PNG bytes are ALSO written ",
                    "to disk - parent directories are created as needed and the output ",
                    "echoes `saved_to` - while the image still travels inline as usual."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "window": {
                            "type": "string",
                            "description": "Bound an annotated capture to one visible window matching this selector. Requires annotate and app or pid."
                        },
                        "annotate": {
                            "type": "boolean",
                            "description": "Draw a labeled box on every matching element and return a legend mapping each tag to a selector computer_act accepts. Requires `app` or `pid`; mutually exclusive with `region`. Default false."
                        },
                        "region": {
                            "type": "array",
                            "items": { "type": "integer" },
                            "minItems": 4,
                            "maxItems": 4,
                            "description": "Capture only this region: [x, y, width, height] in desktop pixels. Mutually exclusive with element capture and with `annotate`."
                        },
                        "app": {
                            "type": "string",
                            "description": "Application name (exact match). Element capture: requires `selector` (or pair with `annotate` to box all elements). Annotated capture: the annotation scope."
                        },
                        "pid": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "Application process ID. Element capture: requires `selector` (or pair with `annotate` to box all elements). Annotated capture: the annotation scope."
                        },
                        "selector": {
                            "type": "string",
                            "description": "CSS-like selector, e.g. \"window[name='Main'] > group\". Element capture: which element to shoot. Annotated capture: which elements get boxes (default \"*\" = every element of the app). Single clause only - comma alternations are rejected."
                        },
                        "nth": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "1-based match index when `selector` matches multiple elements (default 1). Element capture only - annotated captures cover every match."
                        },
                        "max_width": {
                            "type": "integer",
                            "minimum": 256,
                            "description": "Maximum delivered image width in pixels (default 1568). Coordinates refer to the delivered image; use desktop_origin/desktop_scale from the output to map back."
                        },
                        "timeout_ms": {
                            "type": "integer",
                            "minimum": 0,
                            "description": "How long to wait for the app to appear (element/annotated capture), in milliseconds (default 3000)."
                        },
                        "surface": {
                            "type": "string",
                            "enum": ["menu_bar", "status_items", "taskbar", "panel", "dock", "desktop", "flyout", "unknown"],
                            "description": "Target an OS SHELL SURFACE instead of an application (element capture: requires `selector`; with `annotate: true` the legend covers the surface's elements the same way it covers an app's). Exactly one of `app`/`pid`/`surface`: menu_bar (macOS: File, Apple menu), status_items (tray/menu-bar extras), taskbar (Windows), panel (Linux), dock (macOS), desktop, flyout (open RIGHT NOW)."
                        },
                        "save_path": {
                            "type": "string",
                            "minLength": 1,
                            "description": "File path to ALSO write the PNG bytes to (workpapers, a before/after diff, an artifact to hand a user). Relative paths resolve against morpheus's working directory. Parent directories are created; the output echoes `saved_to`. The image still travels inline."
                        }
                    },
                    "allOf": [
                        {
                            "if": { "required": ["region"] },
                            "then": {
                                "not": { "anyOf": [{ "required": ["app"] }, { "required": ["pid"] }, { "required": ["surface"] }, { "required": ["selector"] }] }
                            }
                        },
                        {
                            "if": { "properties": { "annotate": { "const": true } }, "required": ["annotate"] },
                            "then": {
                                "allOf": [
                                    { "anyOf": [{ "required": ["app"] }, { "required": ["pid"] }, { "required": ["surface"] }] },
                                    { "not": { "required": ["region"] } },
                                    { "not": { "required": ["nth"] } }
                                ]
                            }
                        },
                        {
                            "if": { "anyOf": [{ "required": ["app"] }, { "required": ["pid"] }, { "required": ["surface"] }] },
                            "then": {
                                "anyOf": [
                                    { "required": ["selector"] },
                                    { "properties": { "annotate": { "const": true } }, "required": ["annotate"] }
                                ]
                            }
                        },
                        {
                            "if": { "required": ["app"] },
                            "then": { "not": { "anyOf": [{ "required": ["pid"] }, { "required": ["surface"] }] } }
                        },
                        {
                            "if": { "required": ["pid"] },
                            "then": { "not": { "required": ["surface"] } }
                        },
                        {
                            "if": { "required": ["selector"] },
                            "then": { "anyOf": [{ "required": ["app"] }, { "required": ["pid"] }, { "required": ["surface"] }] }
                        },
                        {
                            "if": { "required": ["nth"] },
                            "then": { "required": ["selector"] }
                        }
                    ],
                    "required": []
                }
            }),
            description_act: serde_json::json!({
                "name": "computer_act",
                "description": concat!(
                    "Prefer observed from computer_snapshot or an annotated screenshot ",
                    "using the observation_id and target element_id returned together. ",
                    "The live context must still identify the same target. Refresh the observation ",
                    "if the tool reports a stale or ambiguous target.\n\n",
                    "Add guard to an observed step for local recovery or effect checks. ",
                    "precondition is a required window-scoped selector state or exact value. ",
                    "expect is a list of alternative outcomes. For Save, include a unique ",
                    "durable record and set scope to an observed element in the document ",
                    "window when Save is in a modal. An already met outcome skips dispatch. ",
                    "reopen names a separate element_id from the same observation and ",
                    "window plus a known reversible press, expand or show_menu. It is ",
                    "attempted once if the primary target disappears. timeout_ms budgets ",
                    "the whole guarded step. Keyboard input after a guarded action requires ",
                    "the observed target to hold focus. A stopped_at result includes the step status ",
                    "and can include a fresh subtree. Inspect an uncertain effect before ",
                    "trying the action again.\n\n",
                    "Act on a desktop element AND type as ONE pipeline. A call is a ",
                    "STEP - either a SEMANTIC action on the element matched by ",
                    "`selector` (press/toggle/select/set_value/..., auto-waiting for ",
                    "the element to become visible and enabled), a keyboard action ",
                    "(`key` or `text`), or a `wait` pause - and a step may chain the ",
                    "NEXT step via `then`: all steps run sequentially in this ONE call ",
                    "with shell `&&` semantics, each only if the previous succeeded, ",
                    "and the first failure aborts reporting the exact failing step ",
                    "plus everything that completed (max 8 steps).",
                    "\n\nThe pipeline skeleton (`then` → `then` → `wait`) is IDENTICAL ",
                    "to computer_control's - the model learns the shape once; only the ",
                    "step kinds differ (semantic actions here, pointer actions there). ",
                    "Typical flow: computer_apps → computer_snapshot (find role+name) → ",
                    "computer_act. Value actions need payloads: `set_value`/",
                    "`type_text`/`perform_action` need `value`, `set_numeric_value` ",
                    "needs `numeric_value`, `select_text` needs `range: [start, end]` ",
                    "(0-based). A `wait` step (standalone, millisecond cap 10 s) lets ",
                    "the app settle between steps. A `hold` step presses keys down and ",
                    "LEAVES them down (persistent key state across steps and calls), ",
                    "and a `release` step puts them back up - for apps that behave ",
                    "differently while a modifier or key is held. A semantic `press` ",
                    "focuses the ",
                    "target on many toolkits but NOT reliably on every one - the one ",
                    "mechanism that always moves OS keyboard focus is a real click, ",
                    "which is computer_control's job: if chained typing keeps missing ",
                    "the field, click the field element there instead. `type_text` ",
                    "inserts at the caret of the target (it focuses the target first) ",
                    "while `set_value` REPLACES the whole value - use `set_value` to ",
                    "overwrite a field, `type_text` to append. In Build mode ",
                    "chains containing an element step ask for approval; keyboard ",
                    "steps with no element step in the chain are denied (the approval ",
                    "dialog hands focus to the TUI).",
                    "\n\nLegacy selector actions report the target's state and keyboard ",
                    "focus after dispatch. A selector with several matches requires nth ",
                    "or a narrower selector."
                ),
                "inputSchema": {
                    "type": "object",
                    "$defs": {
                        "observedElement": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {
                                "observation_id": { "type": "string", "minLength": 1 },
                                "element_id": { "type": "integer", "minimum": 1 }
                            },
                            "required": ["observation_id", "element_id"]
                        },
                        "uiCondition": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {
                                "selector": { "type": "string", "minLength": 1, "description": "Unique selector within the observed window. Omit nth and alternatives." },
                                "scope": { "$ref": "#/$defs/observedElement", "description": "An element in another observed window of the same app, when the condition refers to that window." },
                                "state": { "enum": ["attached", "detached", "visible", "hidden", "enabled", "disabled", "focused", "unfocused"] },
                                "value": { "type": "string", "description": "Exact value. With neither value nor state, checks visibility." }
                            },
                            "required": ["selector"],
                            "not": { "required": ["state", "value"] }
                        },
                        "actGuard": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {
                                "precondition": { "$ref": "#/$defs/uiCondition" },
                                "expect": { "type": "array", "maxItems": 4, "items": { "$ref": "#/$defs/uiCondition" } },
                                "reopen": {
                                    "type": "object",
                                    "additionalProperties": false,
                                    "properties": {
                                        "element_id": { "type": "integer", "minimum": 1 },
                                        "action": { "enum": ["press", "expand", "show_menu"] }
                                    },
                                    "required": ["element_id", "action"]
                                }
                            }
                        },
                        "step": {
                            "type": "object",
                            "properties": {
                                "name": {
                                    "type": "string",
                                    "minLength": 1,
                                    "description": "Application name (exact match, e.g. 'Safari'). Provide `name` or `pid` - exactly one. Semantic-action steps only."
                                },
                                "pid": {
                                    "type": "integer",
                                    "minimum": 1,
                                    "description": "Application process ID. Provide `name` or `pid` - exactly one. Semantic-action steps only."
                                },
                                "guard": {
                                    "$ref": "#/$defs/actGuard",
                                    "description": "Preconditions, reversible recovery, and outcome verification for an observed step."
                                },
                                "observed": {
                                    "$ref": "#/$defs/observedElement",
                                    "description": "Element reference from a recent snapshot or annotated screenshot. Use by itself as the target."
                                },
                                "selector": {
                                    "type": "string",
                                    "minLength": 1,
                                    "description": "CSS-like selector for the target element, e.g. \"button[name='OK']\". Alternative to an observed target on semantic steps."
                                },
                                "nth": {
                                    "type": "integer",
                                    "minimum": 1,
                                    "description": "1-based match index. Use it to explicitly select among multiple matches."
                                },
                                "action": {
                                    "type": "string",
                                    "enum": [
                                        "press", "focus", "blur", "toggle", "select", "expand",
                                        "collapse", "show_menu", "increment", "decrement",
                                        "scroll_into_view", "set_value", "set_numeric_value",
                                        "select_text", "type_text", "perform_action"
                                    ],
                                    "description": "Semantic action to perform (default `press`). Semantic-action steps only."
                                },
                                "value": {
                                    "type": "string",
                                    "description": "Text for `set_value`, `type_text` or `perform_action` (action name for the latter, e.g. \"raise\")."
                                },
                                "numeric_value": {
                                    "type": "number",
                                    "description": "Number for `set_numeric_value` (slider, spinner)."
                                },
                                "range": {
                                    "type": "array",
                                    "items": { "type": "integer", "minimum": 0 },
                                    "minItems": 2,
                                    "maxItems": 2,
                                    "description": "[start, end] (0-based; `end` EXCLUSIVE - [0, 3] selects three characters) for `select_text`."
                                },
                                "timeout_ms": {
                                    "type": "integer",
                                    "minimum": 0,
                                    "description": "How long to wait for the app AND a visible+enabled element match, in milliseconds (default 3000). Semantic-action steps only."
                                },
                                "surface": {
                                    "type": "string",
                                    "enum": ["menu_bar", "status_items", "taskbar", "panel", "dock", "desktop", "flyout", "unknown"],
                                    "description": "Target an OS SHELL SURFACE instead of an application (semantic-action steps only, with `selector`): the menu bar, Dock/taskbar/panel, tray status items, the desktop, or a flyout open right now. Exactly one of `name`/`pid`/`surface` per step."
                                },
                                "key": {
                                    "type": "string",
                                    "description": "Key to tap: single lowercase character (`a`, `5`, `.`), `enter`, `escape`, `tab`, `space`, `backspace`, `delete`, `insert`, `up`, `down`, `left`, `right`, `home`, `end`, `pageup`, `pagedown`, `f1`..`f12`. Types into whatever holds keyboard focus NOW."
                                },
                                "text": {
                                    "type": "string",
                                    "description": "Literal text to type into the focused element (any characters, including uppercase). Mutually exclusive with `key`."
                                },
                                "held": {
                                    "type": "array",
                                    "items": { "type": "string", "enum": ["shift", "ctrl", "alt", "meta"] },
                                    "description": "Modifier keys held while tapping `key` (chord). Rejected with `text`."
                                },
                                "wait": {
                                    "type": "integer",
                                    "minimum": 1,
                                    "maximum": 10000,
                                    "description": "Milliseconds to WAIT as a STANDALONE step (no other fields): gives the app time to settle before the next step acts."
                                },
                                "hold": {
                                    "type": "array",
                                    "items": { "type": "string" },
                                    "minItems": 1,
                                    "description": "Keys to press DOWN and KEEP DOWN as a STANDALONE step (no other fields) - transient apps keyed on a modifier or a plain key (e.g. an overlay summoned while `space` is held). The keys stay down across steps AND calls until a later `release` step with the same names. Ordered: first listed is pressed first. Names: modifiers `shift`/`ctrl`/`alt`/`meta` or any key accepted by `key`."
                                },
                                "release": {
                                    "type": "array",
                                    "items": { "type": "string" },
                                    "minItems": 1,
                                    "description": "Keys to put back UP as a STANDALONE step (no other fields), undoing a previous `hold` (releasing a key that is not held is harmless). Same name vocabulary as `hold`; order does not matter. Pass [\"all\"] to release every key a previous `hold` left down."
                                },
                                "then": {
                                    "$ref": "#/$defs/step",
                                    "description": "Optional NEXT step of the pipeline, executed only if this step succeeded. Same shape as this step, recursively (max 8 steps)."
                                }
                            },
                            "allOf": [
                                {
                                    "if": { "required": ["guard"] },
                                    "then": { "required": ["observed"], "properties": { "timeout_ms": { "minimum": 1, "maximum": 10000 } } }
                                },
                                {
                                    "anyOf": [
                                        { "required": ["observed"] },
                                        { "required": ["selector"] },
                                        { "required": ["key"] },
                                        { "required": ["text"] },
                                        { "required": ["wait"] },
                                        { "required": ["hold"] },
                                        { "required": ["release"] }
                                    ]
                                },
                                {
                                    "if": { "anyOf": [{ "required": ["key"] }, { "required": ["text"] }] },
                                    "then": {
                                        "not": { "anyOf": [{ "required": ["name"] }, { "required": ["pid"] }, { "required": ["surface"] }, { "required": ["observed"] }, { "required": ["selector"] }, { "required": ["nth"] }, { "required": ["action"] }, { "required": ["value"] }, { "required": ["numeric_value"] }, { "required": ["range"] }, { "required": ["timeout_ms"] }] }
                                    }
                                },
                                {
                                    "if": { "required": ["held"] },
                                    "then": { "required": ["key"] }
                                },
                                {
                                    "if": { "required": ["text"] },
                                    "then": { "properties": { "key": { "not": {} }, "held": { "not": {} } } }
                                },
                                {
                                    "if": { "required": ["key"] },
                                    "then": { "properties": { "text": { "not": {} } } }
                                },
                                {
                                    "if": { "required": ["wait"] },
                                    "then": { "not": { "anyOf": [{ "required": ["name"] }, { "required": ["pid"] }, { "required": ["surface"] }, { "required": ["observed"] }, { "required": ["selector"] }, { "required": ["nth"] }, { "required": ["action"] }, { "required": ["value"] }, { "required": ["numeric_value"] }, { "required": ["range"] }, { "required": ["timeout_ms"] }, { "required": ["key"] }, { "required": ["text"] }, { "required": ["held"] }, { "required": ["hold"] }, { "required": ["release"] }] } }
                                },
                                {
                                    "if": { "required": ["hold"] },
                                    "then": { "not": { "anyOf": [{ "required": ["name"] }, { "required": ["pid"] }, { "required": ["surface"] }, { "required": ["observed"] }, { "required": ["selector"] }, { "required": ["nth"] }, { "required": ["action"] }, { "required": ["value"] }, { "required": ["numeric_value"] }, { "required": ["range"] }, { "required": ["timeout_ms"] }, { "required": ["key"] }, { "required": ["text"] }, { "required": ["held"] }, { "required": ["wait"] }, { "required": ["release"] }] } }
                                },
                                {
                                    "if": { "required": ["release"] },
                                    "then": { "not": { "anyOf": [{ "required": ["name"] }, { "required": ["pid"] }, { "required": ["surface"] }, { "required": ["observed"] }, { "required": ["selector"] }, { "required": ["nth"] }, { "required": ["action"] }, { "required": ["value"] }, { "required": ["numeric_value"] }, { "required": ["range"] }, { "required": ["timeout_ms"] }, { "required": ["key"] }, { "required": ["text"] }, { "required": ["held"] }, { "required": ["wait"] }, { "required": ["hold"] }] } }
                                },
                                {
                                    "if": { "anyOf": [{ "required": ["action"] }, { "required": ["value"] }, { "required": ["numeric_value"] }, { "required": ["range"] }, { "required": ["timeout_ms"] }] },
                                    "then": { "anyOf": [{ "required": ["selector"] }, { "required": ["observed"] }] }
                                },
                                {
                                    "if": { "required": ["observed"] },
                                    "then": { "not": { "anyOf": [{ "required": ["selector"] }, { "required": ["nth"] }, { "required": ["name"] }, { "required": ["pid"] }, { "required": ["surface"] }] } }
                                },
                                {
                                    "if": { "required": ["selector"] },
                                    "then": { "anyOf": [{ "required": ["name"] }, { "required": ["pid"] }, { "required": ["surface"] }] }
                                },
                                {
                                    "if": { "required": ["name"] },
                                    "then": { "not": { "anyOf": [{ "required": ["pid"] }, { "required": ["surface"] }] } }
                                },
                                {
                                    "if": { "required": ["pid"] },
                                    "then": { "not": { "required": ["surface"] } }
                                },
                                {
                                    "if": { "required": ["nth"] },
                                    "then": { "required": ["selector"] }
                                },
                                {
                                    "if": { "properties": { "action": { "enum": ["set_value", "type_text", "perform_action"] } }, "required": ["action"] },
                                    "then": { "required": ["value"] }
                                },
                                {
                                    "if": { "properties": { "action": { "const": "set_numeric_value" } }, "required": ["action"] },
                                    "then": { "required": ["numeric_value"] }
                                },
                                {
                                    "if": { "properties": { "action": { "const": "select_text" } }, "required": ["action"] },
                                    "then": { "required": ["range"] }
                                }
                            ]
                        }
                    },
                    "allOf": [ { "$ref": "#/$defs/step" } ]
                }
            }),
            description_control: serde_json::json!({
                "name": "computer_control",
                "description": concat!(
                    "Prefer observed with observation_id and element_id from a snapshot ",
                    "or annotated screenshot. For a plain screenshot, pass its ",
                    "observation_id with image_x and image_y from the delivered image. ",
                    "Observed pointer input requires a verified native window at the point. ",
                    "If that region changed, the step stops before input and may return ",
                    "a fresh crop. Observed targets support click, double_click, ",
                    "right_click, move, scroll and down.\n\n",
                    "Control the desktop: pointer AND keyboard as ONE pipeline. A call ",
                    "is a STEP - either a pointer action (`action`, default `click`, with ",
                    "a target) or a keyboard action (`key` or `text`) - and a step may ",
                    "chain the NEXT step via `then`: all steps run sequentially in this ",
                    "ONE call with shell `&&` semantics, each only if the previous ",
                    "succeeded, and the first failure aborts reporting the exact failing ",
                    "step plus everything that completed (max 8 steps).",
                    "\n\nTargeting is PER STEP (every step may carry `app`/`pid`/`surface` + ",
                    "`selector`). Two pointer target forms: ELEMENT form (preferred) - ",
                    "the point resolves from the element's CURRENT bounds at dispatch ",
                    "time, never stale; COORDINATE form - x/y from a computer_screenshot ",
                    "mapped as desktop = desktop_origin + image_coord * desktop_scale, ",
                    "ONLY when the target has no accessibility node. A real click on an ",
                    "element MOVES OS KEYBOARD FOCUS to it - the one mechanism that ",
                    "works on every toolkit - so the canonical pattern for typing into a ",
                    "field is: click the field element, `then` `text`, `then` `key` ",
                    "enter. Keyboard steps (`key`/`text`) always type into whatever ",
                    "holds focus NOW and reject pointer fields.",
                    "\n\nClick actions accept `count` (2 = double-click) and `held` ",
                    "modifiers (ctrl+click = held [\"ctrl\"] + click); key + held = ",
                    "chord (key `a` + held [\"ctrl\"] = select all; keys are lowercase - ",
                    "for uppercase hold `shift`); `text` types literal text supported by the ",
                    "keyboard layout and rejects `held`. Use computer_sequence with a ",
                    "focused target and conditions for workflows that depend on UI transitions. ",
                    "A standalone `wait` pauses for up to 10 seconds. `action: drag` moves the pressed button from the ",
                    "start to the end point over `duration_ms` (default 150, range 50–10000) - ",
                    "endpoints must share the form: x/y + x2/y2, or selector + ",
                    "to_selector. `action: up` needs no target. A `hold` step presses ",
                    "keys down across steps for gestures such as ctrl+click. Release ",
                    "the keys with a standalone `release` step or `release: [\"all\"]`. ",
                    "Prefer computer_act for accessible targets and computer_sequence ",
                    "when the result depends on focus or other conditions. The `after:` ",
                    "line reports the affected target and foreground app when available. A selector ",
                    "that matches several elements requires `nth` or a narrower selector. In Build ",
                    "mode the element form asks for approval; the ",
                    "coordinate form is denied (coordinates go stale when the approval ",
                    "dialog moves the pointer)."
                ),
                "inputSchema": {
                    "type": "object",
                    "$defs": {
                        "observedElement": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {
                                "observation_id": { "type": "string", "minLength": 1 },
                                "element_id": { "type": "integer", "minimum": 1 }
                            },
                            "required": ["observation_id", "element_id"]
                        },
                        "observedImagePoint": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {
                                "observation_id": { "type": "string", "minLength": 1 },
                                "image_x": { "type": "integer", "minimum": 0 },
                                "image_y": { "type": "integer", "minimum": 0 }
                            },
                            "required": ["observation_id", "image_x", "image_y"]
                        },
                        "step": {
                            "type": "object",
                            "properties": {
                                "x": {
                                    "type": "integer",
                                    "description": "X coordinate in desktop pixels (coordinate form; also the drag START)."
                                },
                                "y": {
                                    "type": "integer",
                                    "description": "Y coordinate in desktop pixels (coordinate form; also the drag START)."
                                },
                                "action": {
                                    "type": "string",
                                    "enum": ["click", "double_click", "right_click", "move", "down", "up", "scroll", "drag"],
                                    "description": "Pointer action (default `click`). `down`/`up` allow custom drags; `drag` is the native interpolated drag. Ignored - and rejected with any other pointer field - on a keyboard step (`key`/`text`)."
                                },
                                "button": {
                                    "type": "string",
                                    "enum": ["left", "right", "middle"],
                                    "description": "Button for `down`/`up` and the button held during `drag` (default `left`)."
                                },
                                "dx": {
                                    "type": "integer",
                                    "description": "Horizontal wheel steps for `scroll`."
                                },
                                "dy": {
                                    "type": "integer",
                                    "description": "Vertical wheel steps for `scroll`; positive scrolls down."
                                },
                                "app": {
                                    "type": "string",
                                    "description": "Application name (exact match) for the element form. Exactly one of `app`/`pid`, only together with `selector`. Per step."
                                },
                                "pid": {
                                    "type": "integer",
                                    "description": "Application process ID for the element form. Per step."
                                },
                                "surface": {
                                    "type": "string",
                                    "enum": ["menu_bar", "status_items", "taskbar", "panel", "dock", "desktop", "flyout", "unknown"],
                                    "description": "Target an OS SHELL SURFACE instead of an application (element form: requires `selector`): the menu bar, Dock/taskbar/panel, tray status items, the desktop, or a flyout open right now. Exactly one of `app`/`pid`/`surface` per step."
                                },
                                "observed": {
                                    "oneOf": [{ "$ref": "#/$defs/observedElement" }, { "$ref": "#/$defs/observedImagePoint" }],
                                    "description": "Element or image point from a recent observation. Use by itself as the target."
                                },
                                "selector": {
                                    "type": "string",
                                    "description": "CSS-like selector for the element form, e.g. \"button[name='OK']\". A click on it moves OS keyboard focus to the element - how the next step's typing finds the field. For `drag`, the START element (end is `to_selector`)."
                                },
                                "nth": {
                                    "type": "integer",
                                    "minimum": 1,
                                    "description": "1-based match index. Use it to explicitly select among multiple matches."
                                },
                                "anchor": {
                                    "type": "string",
                                    "enum": ["center", "top_left", "top_right", "bottom_left", "bottom_right"],
                                    "description": "Where inside the element's bounds the point lands (default `center`)."
                                },
                                "count": {
                                    "type": "integer",
                                    "minimum": 1,
                                    "description": "Consecutive clicks for click actions (default 1; 2 = double-click)."
                                },
                                "held": {
                                    "type": "array",
                                    "items": { "type": "string", "enum": ["shift", "ctrl", "alt", "meta"] },
                                    "description": "Modifier keys for THIS step: held during a click or drag, or held while tapping `key` (chord). Rejected with `text`."
                                },
                                "x2": {
                                    "type": "integer",
                                    "description": "End X for `drag` (with `y2`); mutually exclusive with `to_selector`."
                                },
                                "y2": {
                                    "type": "integer",
                                    "description": "End Y for `drag`."
                                },
                                "to_selector": {
                                    "type": "string",
                                    "description": "End element selector for `drag` (element form; same root as the start - app or surface)."
                                },
                                "duration_ms": {
                                    "type": "integer",
                                    "minimum": 50,
                                    "maximum": 10000,
                                    "description": "Total duration of a `drag` movement in milliseconds (default 150)."
                                },
                                "key": {
                                    "type": "string",
                                    "description": "Key to tap: single lowercase character (`a`, `5`, `.`), `enter`, `escape`, `tab`, `space`, `backspace`, `delete`, `insert`, `up`, `down`, `left`, `right`, `home`, `end`, `pageup`, `pagedown`, `f1`..`f12`. Types into the element an earlier step's click focused."
                                },
                                "text": {
                                    "type": "string",
                                    "description": "Literal text to type into the focused element (any characters, including uppercase). Mutually exclusive with `key`."
                                },
                                "wait": {
                                    "type": "integer",
                                    "minimum": 1,
                                    "maximum": 10000,
                                    "description": "Standalone pause capped at 10 seconds. Prefer a condition in computer_sequence when the next step depends on a transition."
                                },
                                "hold": {
                                    "type": "array",
                                    "items": { "type": "string" },
                                    "minItems": 1,
                                    "description": "Keys to press DOWN and KEEP DOWN as a STANDALONE step (no other fields); a later `release` step with the same names puts them back up. Ordered: first listed is pressed first. Names: modifiers `shift`/`ctrl`/`alt`/`meta` or any key accepted by `key` (e.g. hold `space` for an app that only listens while it is down)."
                                },
                                "release": {
                                    "type": "array",
                                    "items": { "type": "string" },
                                    "minItems": 1,
                                    "description": "Keys to put back UP as a STANDALONE step (no other fields), undoing a previous `hold` (releasing a key that is not held is harmless). Same name vocabulary as `hold`; order does not matter. Pass [\"all\"] to release every key a previous `hold` left down."
                                },
                                "then": {
                                    "$ref": "#/$defs/step",
                                    "description": "Optional NEXT step of the pipeline, executed only if this step succeeded. Same shape as this step, recursively (max 8 steps)."
                                }
                            },
                            "allOf": [
                                {
                                    "if": { "anyOf": [{ "required": ["key"] }, { "required": ["text"] }] },
                                    "then": {
                                        "not": { "anyOf": [{ "required": ["action"] }, { "required": ["x"] }, { "required": ["y"] }, { "required": ["button"] }, { "required": ["dx"] }, { "required": ["dy"] }, { "required": ["app"] }, { "required": ["pid"] }, { "required": ["surface"] }, { "required": ["observed"] }, { "required": ["selector"] }, { "required": ["nth"] }, { "required": ["anchor"] }, { "required": ["count"] }, { "required": ["x2"] }, { "required": ["y2"] }, { "required": ["to_selector"] }, { "required": ["duration_ms"] }] }
                                    }
                                },
                                {
                                    "if": { "required": ["text"] },
                                    "then": { "properties": { "key": { "not": {} }, "held": { "not": {} } } }
                                },
                                {
                                    "if": { "required": ["key"] },
                                    "then": { "properties": { "text": { "not": {} } } }
                                },
                                {
                                    "if": { "properties": { "action": { "const": "scroll" } }, "required": ["action"] },
                                    "then": { "anyOf": [{ "required": ["dx"] }, { "required": ["dy"] }] }
                                },
                                {
                                    "if": { "not": { "properties": { "action": { "const": "up" } }, "required": ["action"] } },
                                    "then": { "anyOf": [{ "allOf": [{ "required": ["key"] }, { "not": { "required": ["text"] } }] }, { "required": ["text"] }, { "allOf": [{ "required": ["x"] }, { "required": ["y"] }] }, { "required": ["observed"] }, { "required": ["selector"] }, { "required": ["wait"] }, { "required": ["hold"] }, { "required": ["release"] }] }
                                },
                                {
                                    "if": { "required": ["wait"] },
                                    "then": { "not": { "anyOf": [{ "required": ["action"] }, { "required": ["x"] }, { "required": ["y"] }, { "required": ["app"] }, { "required": ["pid"] }, { "required": ["surface"] }, { "required": ["observed"] }, { "required": ["selector"] }, { "required": ["nth"] }, { "required": ["anchor"] }, { "required": ["count"] }, { "required": ["held"] }, { "required": ["x2"] }, { "required": ["y2"] }, { "required": ["to_selector"] }, { "required": ["duration_ms"] }, { "required": ["key"] }, { "required": ["text"] }, { "required": ["dx"] }, { "required": ["dy"] }, { "required": ["button"] }, { "required": ["hold"] }, { "required": ["release"] }] } }
                                },
                                {
                                    "if": { "required": ["hold"] },
                                    "then": { "not": { "anyOf": [{ "required": ["action"] }, { "required": ["x"] }, { "required": ["y"] }, { "required": ["button"] }, { "required": ["dx"] }, { "required": ["dy"] }, { "required": ["app"] }, { "required": ["pid"] }, { "required": ["surface"] }, { "required": ["observed"] }, { "required": ["selector"] }, { "required": ["nth"] }, { "required": ["anchor"] }, { "required": ["count"] }, { "required": ["held"] }, { "required": ["x2"] }, { "required": ["y2"] }, { "required": ["to_selector"] }, { "required": ["duration_ms"] }, { "required": ["key"] }, { "required": ["text"] }, { "required": ["wait"] }, { "required": ["release"] }] } }
                                },
                                {
                                    "if": { "required": ["release"] },
                                    "then": { "not": { "anyOf": [{ "required": ["action"] }, { "required": ["x"] }, { "required": ["y"] }, { "required": ["button"] }, { "required": ["dx"] }, { "required": ["dy"] }, { "required": ["app"] }, { "required": ["pid"] }, { "required": ["surface"] }, { "required": ["observed"] }, { "required": ["selector"] }, { "required": ["nth"] }, { "required": ["anchor"] }, { "required": ["count"] }, { "required": ["held"] }, { "required": ["x2"] }, { "required": ["y2"] }, { "required": ["to_selector"] }, { "required": ["duration_ms"] }, { "required": ["key"] }, { "required": ["text"] }, { "required": ["wait"] }, { "required": ["hold"] }] } }
                                },
                                {
                                    "if": { "anyOf": [{ "required": ["x"] }, { "required": ["y"] }] },
                                    "then": { "allOf": [
                                        { "required": ["y"] },
                                        { "required": ["x"] },
                                        { "not": { "anyOf": [{ "required": ["selector"] }, { "required": ["app"] }, { "required": ["pid"] }, { "required": ["surface"] }] } }
                                    ] }
                                },
                                {
                                    "if": { "required": ["observed"] },
                                    "then": {
                                        "not": { "anyOf": [{ "required": ["x"] }, { "required": ["y"] }, { "required": ["selector"] }, { "required": ["nth"] }, { "required": ["app"] }, { "required": ["pid"] }, { "required": ["surface"] }] },
                                        "properties": { "action": { "enum": ["click", "double_click", "right_click", "move", "scroll", "down"] } }
                                    }
                                },
                                {
                                    "if": { "required": ["selector"] },
                                    "then": { "anyOf": [{ "required": ["app"] }, { "required": ["pid"] }, { "required": ["surface"] }] }
                                },
                                {
                                    "if": { "anyOf": [{ "required": ["app"] }, { "required": ["pid"] }, { "required": ["surface"] }] },
                                    "then": { "required": ["selector"] }
                                },
                                {
                                    "if": { "required": ["app"] },
                                    "then": { "not": { "anyOf": [{ "required": ["pid"] }, { "required": ["surface"] }] } }
                                },
                                {
                                    "if": { "required": ["pid"] },
                                    "then": { "not": { "required": ["surface"] } }
                                },
                                {
                                    "if": { "required": ["nth"] },
                                    "then": { "required": ["selector"] }
                                },
                                {
                                    "if": { "required": ["anchor"] },
                                    "then": {
                                        "anyOf": [{ "required": ["selector"] }, { "required": ["observed"], "properties": { "observed": { "$ref": "#/$defs/observedElement" } } }]
                                    }
                                },
                                {
                                    "if": { "properties": { "action": { "const": "drag" } }, "required": ["action"] },
                                    "then": {
                                        "anyOf": [
                                            { "allOf": [{ "required": ["x2", "y2"] }, { "not": { "required": ["to_selector"] } }] },
                                            { "allOf": [{ "required": ["to_selector"] }, { "not": { "anyOf": [{ "required": ["x2"] }, { "required": ["y2"] }] } }] }
                                        ]
                                    }
                                },
                                {
                                    "if": { "required": ["duration_ms"] },
                                    "then": { "properties": { "action": { "const": "drag" } }, "required": ["action"] }
                                },
                                {
                                    "if": {
                                        "anyOf": [
                                            { "required": ["x2"] },
                                            { "required": ["y2"] },
                                            { "required": ["to_selector"] }
                                        ]
                                    },
                                    "then": { "properties": { "action": { "const": "drag" } }, "required": ["action"] }
                                },
                                {
                                    "if": {
                                        "properties": { "action": { "enum": ["move", "down", "up", "scroll"] } },
                                        "required": ["action"]
                                    },
                                    "then": {
                                        "not": { "anyOf": [{ "required": ["count"] }, { "required": ["held"] }] }
                                    }
                                }
                            ]
                        }
                    },
                    "allOf": [ { "$ref": "#/$defs/step" } ]
                }
            }),
            description_windows: serde_json::json!({
                "name": "computer_windows",
                "description": concat!(
                    "List the WINDOWS of one desktop application - role, title, bounds ",
                    "(x, y, width, height), active/minimized/maximized/fullscreen - or ",
                    "MANAGE one of them. computer_apps tells you WHICH apps exist; this ",
                    "tells you which of their windows are open and where they sit. With ",
                    "no `action` the output lists every window of the app (useful when ",
                    "a dialog hides behind the main window, or before `close`, which ",
                    "needs a specific target).",
                    "\n\nWith `action` the target window changes state: minimize, ",
                    "maximize, enter_fullscreen, restore, close, move (needs `x`+`y` - ",
                    "the new top-left corner in desktop pixels) or resize (needs ",
                    "`width`+`height`). The target is the window matched by ",
                    "`selector` (e.g. \"window[name='Settings']\"); without `selector` ",
                    "the FIRST listed window is acted on - pass `selector` when the ",
                    "app has more than one window. The output shows the window's ",
                    "geometry AFTER the move/resize.",
                    "\n\nWindow management support varies by platform - e.g. Linux ",
                    "AT-SPI cannot move or resize windows; the action then errors and ",
                    "the fallback is driving the app's own window controls (maximize ",
                    "button via computer_act, close via its close button or the ",
                    "window's `close` action)."
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string",
                            "minLength": 1,
                            "description": "Application name (exact match, e.g. 'Safari'). Provide `name` or `pid` - exactly one."
                        },
                        "pid": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "Application process ID. Provide `name` or `pid` - exactly one."
                        },
                        "selector": {
                            "type": "string",
                            "description": "CSS-like selector matching the window to act on or to filter by, e.g. \"window[name='Settings']\". With `action`: the window to act on (default: the app's first listed window). Without `action`: list only the matching window instead of all of them."
                        },
                        "nth": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "1-based match index when `selector` matches multiple windows (default 1)."
                        },
                        "action": {
                            "type": "string",
                            "enum": ["activate", "minimize", "maximize", "enter_fullscreen", "restore", "close", "move", "resize"],
                            "description": "The window operation (omit to just LIST the windows): activate = bring to front; minimize/maximize/enter_fullscreen/restore = window state; close = destroy the window (its output has no post-state); move = reposition (needs `x`/`y`); resize (needs `width`/`height`)."
                        },
                        "x": {
                            "type": "integer",
                            "description": "New top-left corner X for `action: move` (desktop pixels)."
                        },
                        "y": {
                            "type": "integer",
                            "description": "New top-left corner Y for `action: move` (desktop pixels)."
                        },
                        "width": {
                            "type": "integer",
                            "minimum": 0,
                            "description": "New width for `action: resize` (desktop pixels)."
                        },
                        "height": {
                            "type": "integer",
                            "minimum": 0,
                            "description": "New height for `action: resize` (desktop pixels)."
                        },
                        "timeout_ms": {
                            "type": "integer",
                            "minimum": 0,
                            "description": "How long to wait for the app to appear, in milliseconds (default 3000). Applies only to the app lookup."
                        }
                    },
                    "anyOf": [
                        { "required": ["name"] },
                        { "required": ["pid"] }
                    ],
                    "allOf": [
                        {
                            "if": { "required": ["name"] },
                            "then": { "not": { "required": ["pid"] } }
                        },
                        {
                            "if": { "required": ["nth"] },
                            "then": { "required": ["selector"] }
                        },
                        {
                            "if": { "required": ["x"] },
                            "then": { "allOf": [{ "required": ["y"] }, { "properties": { "action": { "const": "move" } }, "required": ["action"] }] }
                        },
                        {
                            "if": { "required": ["y"] },
                            "then": { "allOf": [{ "required": ["x"] }, { "properties": { "action": { "const": "move" } }, "required": ["action"] }] }
                        },
                        {
                            "if": { "required": ["width"] },
                            "then": { "allOf": [{ "required": ["height"] }, { "properties": { "action": { "const": "resize" } }, "required": ["action"] }] }
                        },
                        {
                            "if": { "required": ["height"] },
                            "then": { "allOf": [{ "required": ["width"] }, { "properties": { "action": { "const": "resize" } }, "required": ["action"] }] }
                        },
                        {
                            "if": { "properties": { "action": { "const": "move" } }, "required": ["action"] },
                            "then": { "allOf": [{ "required": ["x"] }, { "not": { "anyOf": [{ "required": ["width"] }, { "required": ["height"] }] } }] }
                        },
                        {
                            "if": { "properties": { "action": { "const": "resize" } }, "required": ["action"] },
                            "then": { "allOf": [{ "required": ["width"] }, { "not": { "anyOf": [{ "required": ["x"] }, { "required": ["y"] }] } }] }
                        }
                    ]
                }
            }),
        }
    }

    /// List running desktop applications with their PIDs.
    ///
    /// See [`apps`] for details.
    ///
    /// # Errors
    ///
    /// Returns `Err` when the platform accessibility API is unreachable, or -
    /// for `target: "focused"` - when no application holds the foreground
    /// within the timeout.
    pub async fn apps(&self, input: &ComputerApps) -> Result<apps::AppsResult, String> {
        apps::apps(input).await
    }

    /// Capture an application's accessibility tree.
    ///
    /// See [`snapshot`] for details.
    ///
    /// # Errors
    ///
    /// Returns `Err` for invalid input, an app/selector that never matches,
    /// or an unreachable platform accessibility API.
    pub async fn snapshot(&self, input: &ComputerSnapshot) -> Result<SnapshotOutput, String> {
        snapshot::snapshot_with(input, Some(self.observations.clone())).await
    }

    /// Block until an element reaches a state/value or the app raises an
    /// event, or time out with a diagnosis of the last observed state.
    ///
    /// See [`wait`] for details.
    ///
    /// # Errors
    ///
    /// Returns `Err` for invalid input, an app that never surfaces, a
    /// selector that never matches, or a condition not met within the
    /// timeout (the error embeds xa11y's `Diagnosis`).
    pub async fn wait(&self, input: &ComputerWait) -> Result<WaitResult, String> {
        wait::wait(input).await
    }

    /// List an application's windows, or minimize/maximize/close/move/
    /// resize one of them.
    ///
    /// See [`windows`] for details.
    ///
    /// # Errors
    ///
    /// Returns `Err` for invalid input, an app that never surfaces, a
    /// selector that never matches a window, or when the platform
    /// accessibility API rejects the window operation.
    pub async fn windows(&self, input: &ComputerWindows) -> Result<WindowsResult, String> {
        windows::windows(input).await
    }

    /// Capture the screen (full display, a region, or one element) and get
    /// the PNG inline as base64.
    ///
    /// See [`screenshot`] for details.
    ///
    /// # Errors
    ///
    /// Returns `Err` for invalid input, an app/selector that never matches,
    /// a failed capture (e.g. missing screen-recording permission), or an
    /// encode failure.
    pub async fn screenshot(&self, input: &ComputerScreenshot) -> Result<ScreenshotOutput, String> {
        screenshot::screenshot_with(input, Some(self.observations.clone())).await
    }

    /// Run a semantic pipeline on an accessibility-tree element: actions,
    /// keyboard steps and waits chained via `then`, in ONE call.
    ///
    /// See [`act`] for details.
    ///
    /// # Errors
    ///
    /// Returns `Err` for an invalid step anywhere in the chain (validated
    /// before any action), a missing `value`/`numeric_value`/`range`
    /// payload, when the app or a visible+enabled element match does not
    /// appear within the timeout, or when the platform rejects the action.
    pub async fn act(&self, input: &ComputerAct) -> Result<ActOutput, String> {
        act::act_with(input, Some(self.observations.clone())).await
    }

    /// Run a desktop-control pipeline: pointer and keyboard steps chained
    /// via `then`, executed sequentially in ONE call.
    ///
    /// See [`control`] for details.
    ///
    /// # Errors
    ///
    /// Returns `Err` for an invalid step anywhere in the chain (validated
    /// before any event), an app/selector that does not resolve, or an
    /// unavailable input backend.
    pub async fn control(&self, input: &ComputerControl) -> Result<ControlOutput, String> {
        control::control_with(input, Some(self.observations.clone())).await
    }

    /// Execute a mixed sequence bound to a window in this computer session.
    pub async fn sequence(&self, input: &ComputerSequence) -> Result<SequenceOutput, String> {
        sequence::run(input.clone(), self.observations.clone()).await
    }
    /// Construct an independent computer session with a specified routine catalog.
    pub fn with_routine_catalog(path: std::path::PathBuf) -> Self {
        Self {
            routines: routine::Routines::at(path),
            ..Self::new()
        }
    }

    /// List the catalog without accessing the desktop.
    pub async fn routine_list(
        &self,
        input: ComputerRoutineList,
    ) -> Result<Vec<RoutineSummary>, String> {
        self.routines.list(input.app).await
    }

    /// Resolve and validate the exact routine that will be dispatched.
    pub async fn prepare_routine(&self, input: ComputerRoutine) -> Result<PreparedRoutine, String> {
        self.routines
            .prepare(input, self.observations.clone())
            .await
    }

    /// Execute a previously prepared plan in this computer session.
    pub async fn run_prepared_routine(
        &self,
        plan: PreparedRoutine,
    ) -> Result<RoutineOutput, String> {
        self.routines.execute(plan, self.observations.clone()).await
    }

    pub async fn routine(&self, input: ComputerRoutine) -> Result<RoutineOutput, String> {
        let plan = self.prepare_routine(input).await?;
        self.run_prepared_routine(plan).await
    }
}
