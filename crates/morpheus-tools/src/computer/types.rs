use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What `computer_apps` should report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AppsTarget {
    /// Every running application (default).
    #[default]
    All,
    /// The application that currently holds the system foreground, plus the
    /// element inside it holding keyboard focus - the cheap "where do my
    /// keystrokes go?" check before sending input.
    Focused,
}

/// Input for `computer_apps`.
///
/// `target: "all"` (default) lists every running application;
/// `target: "focused"` resolves the foreground application and its
/// keyboard-focused element instead.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ComputerApps {
    /// What to report: `all` (default) = every running app with PIDs and the
    /// foreground flag; `focused` = the foreground app plus the element
    /// holding keyboard focus inside it.
    pub target: Option<AppsTarget>,
    /// How long to wait for a foreground application to exist, in
    /// milliseconds (`target: "focused"` only). Default 3000.
    pub timeout_ms: Option<u64>,
}

/// Output format for `computer_snapshot`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SnapshotFormat {
    /// Compact indented outline (one line per element). Default.
    #[default]
    Tree,
    /// Structured JSON (`role`/`name`/`value`/`children` per node).
    Json,
}

/// Input for `computer_snapshot`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ComputerSnapshot {
    /// Application name (exact match, e.g. `"Safari"`). Provide `name` or
    /// `pid` - exactly one.
    pub name: Option<String>,
    /// Application process ID. Provide `name` or `pid` - exactly one.
    pub pid: Option<u32>,
    /// Optional CSS-like selector to snapshot only the matching subtree
    /// instead of the whole application, e.g. `"window[name='Main'] > group"`.
    pub selector: Option<String>,
    /// 1-based match index when `selector` matches multiple elements
    /// (default 1).
    pub nth: Option<usize>,
    /// Maximum snapshot depth. Default 12; hard cap 40.
    pub max_depth: Option<u32>,
    /// Output format. Default `tree`.
    pub format: Option<SnapshotFormat>,
    /// How long to wait for the application to surface in the accessibility
    /// tree, in milliseconds. Default 3000.
    pub timeout_ms: Option<u64>,
    /// Target an OS SHELL SURFACE instead of an application (mutually
    /// exclusive with `name`/`pid`): the menu bar, Dock/taskbar/panel, tray
    /// status items, the desktop, or a flyout open right now. `selector`
    /// then narrows within that surface's tree.
    pub surface: Option<SurfaceKind>,
}

/// One running application, as reported by `computer_apps`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct AppInfo {
    /// Application name.
    pub name: String,
    /// Process ID, when the platform reports one.
    pub pid: Option<u32>,
    /// Whether this app currently holds the system foreground.
    pub foreground: bool,
}

/// Output of `computer_apps`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct AppsOutput {
    /// Running applications (unsorted, platform enumeration order).
    pub apps: Vec<AppInfo>,
    /// Convenience count of [`AppsOutput::apps`].
    pub count: usize,
}

/// The element holding keyboard focus inside the foreground application,
/// reported by `computer_apps` with `target: "focused"`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct FocusedElement {
    /// Element role, snake_case (same vocabulary as selectors).
    pub role: String,
    /// Accessible name, when the element has one.
    pub name: Option<String>,
    /// Current value, when the element has one (e.g. the text in a focused
    /// field).
    pub value: Option<String>,
    /// Path of roles from the application root down to the focused element
    /// (inclusive), e.g. `["window", "group", "text_field"]` - context for
    /// locating the field without another snapshot.
    pub path: Vec<String>,
}

/// Output of `computer_apps` with `target: "focused"`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct FocusedOutput {
    /// Name of the foreground application.
    pub app: String,
    /// Process ID of the foreground application.
    pub pid: Option<u32>,
    /// The element inside the app holding keyboard focus, when one does.
    /// `None` when the app has no focused element (e.g. focus is on the
    /// window itself or the platform does not report element focus).
    pub focused_element: Option<FocusedElement>,
}

/// Action to perform on ONE window of the target application
/// (`computer_windows` manage mode).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WindowAction {
    /// Bring the window to the front (give it the system foreground and
    /// keyboard focus).
    #[default]
    Activate,
    /// Minimize the window (can no longer receive input).
    Minimize,
    /// Maximize the window to fill the work area (screen minus taskbar /
    /// Dock).
    Maximize,
    /// Fill the whole screen (fullscreen-style; the platform's native
    /// when supported - never aWM hand-rolled simulation).
    EnterFullscreen,
    /// Restore from minimized / maximized / fullscreen to the previous
    /// geometry.
    Restore,
    /// Close the window. Unsaved-change prompts are the APP's own dialogs -
    /// they open as new windows/tree nodes, re-list to see them.
    Close,
    /// Move the window's top-left corner to `x`/`y` (desktop pixels; may be
    /// negative on multi-monitor layouts).
    Move,
    /// Resize the window to `width` × `height` (desktop pixels; excludes
    /// nothing - it is the OUTER size).
    Resize,
}

/// Bounds of one window, in desktop pixels (origin top-left of the primary
/// display; same space `move`/`resize` take).
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct WindowBounds {
    /// X of the window's top-left corner.
    pub x: i32,
    /// Y of the window's top-left corner.
    pub y: i32,
    /// Outer width.
    pub width: u32,
    /// Outer height.
    pub height: u32,
}

/// One window (or native dialog) of the target application, as listed by
/// `computer_windows`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WindowInfo {
    /// Element role - `window`, or `dialog` for native dialogs.
    pub role: String,
    /// Window title (a native dialog's caption), when it has one.
    pub name: Option<String>,
    /// Current geometry in desktop pixels (matches the space `move`/`resize`
    /// take), when the platform reports bounds.
    pub bounds: Option<WindowBounds>,
    /// Whether this window is the ACTIVE one (the app's foreground window
    /// that receives keyboard input). `null` = the platform does not say.
    pub active: Option<bool>,
    /// Whether the window is minimized. `null` = unknown to the platform.
    pub minimized: Option<bool>,
    /// Whether the window is maximized. `null` = unknown (Linux AT-SPI
    /// never reports this flag, so it stays `null` there).
    pub maximized: Option<bool>,
    /// Whether the window is fullscreen. `null` = unknown.
    pub fullscreen: Option<bool>,
}

/// Output of `computer_windows` list mode (no `action`).
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WindowsOutput {
    /// Name of the application the listing came from.
    pub app: String,
    /// Process ID of the application, when the platform reports one.
    pub pid: Option<u32>,
    /// The application's windows (and native dialogs), enumeration order.
    pub windows: Vec<WindowInfo>,
    /// Convenience count of [`WindowsOutput::windows`].
    pub count: usize,
}

/// Output of `computer_windows` manage mode (`action` set).
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WindowManageOutput {
    /// The action that was performed (wire name, e.g. `"minimize"`).
    pub action: String,
    /// The target window's state AFTER the action (fresh re-read), when it
    /// could be re-observed. `null` after `close` (the window is gone) or
    /// when the platform no longer returns it.
    pub window: Option<WindowInfo>,
}

/// Result of `computer_windows`, by mode.
///
/// Untagged: the model sees the plain `WindowsOutput` (list) or
/// `WindowManageOutput` (manage) JSON shape, never the enum wrapper.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum WindowsResult {
    /// No `action` - the application's window listing.
    List(WindowsOutput),
    /// An `action` was performed on one window.
    Manage(WindowManageOutput),
}

/// Input for `computer_windows` - list ONE application's windows, or
/// perform an action on one of them.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ComputerWindows {
    /// Application name (exact match, e.g. `"Safari"`). Provide `name` or
    /// `pid` - exactly one.
    pub name: Option<String>,
    /// Application process ID. Provide `name` or `pid` - exactly one.
    pub pid: Option<u32>,
    /// CSS-like selector for ONE window or dialog, e.g.
    /// `"dialog[name='Erasing…']"` - which window an `action` operates on
    /// (default: the app's first window). In list mode it narrows the
    /// listing to the matched element.
    pub selector: Option<String>,
    /// 1-based match index when `selector` matches multiple elements
    /// (default 1).
    pub nth: Option<usize>,
    /// Omitted (default): list every window. Set: perform the action on one
    /// window - activate/minimize/maximize/enter_fullscreen/restore/close,
    /// or move (needs `x`/`y`) / resize (needs `width`/`height`).
    pub action: Option<WindowAction>,
    /// New top-left X for `move` (desktop pixels).
    pub x: Option<i32>,
    /// New top-left Y for `move` (desktop pixels).
    pub y: Option<i32>,
    /// New outer width for `resize` (desktop pixels).
    pub width: Option<u32>,
    /// New outer height for `resize` (desktop pixels).
    pub height: Option<u32>,
    /// How long to wait for the application to surface in the accessibility
    /// tree, in milliseconds. Default 3000.
    pub timeout_ms: Option<u64>,
}

/// Input for `computer_screenshot`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ComputerScreenshot {
    /// Capture only this region of the display, as `[x, y, width, height]`
    /// in display pixels (origin top-left). Mutually exclusive with element
    /// capture (`app`/`pid` + `selector`).
    pub region: Option<Vec<i32>>,
    /// Application name (exact match) for element capture: shoot only the
    /// pixels under the element matched by `selector`. Requires `selector`.
    pub app: Option<String>,
    /// Application process ID for element capture. Requires `selector`.
    pub pid: Option<u32>,
    /// Optional CSS-like selector for element capture, e.g.
    /// `"window[name='Main'] > group"`. Requires `app` or `pid`.
    ///
    /// With `annotate: true` this changes meaning: it selects which elements
    /// get annotated boxes (default `"*"` - every element of the app), and
    /// the legend maps each tag to a round-trippable selector. Comma
    /// alternations (`"button, link"`) are rejected in both modes.
    pub selector: Option<String>,
    /// 1-based match index when `selector` matches multiple elements
    /// (default 1). Not applicable to annotated captures - the legend
    /// covers every match; narrow `selector` instead.
    pub nth: Option<usize>,
    /// Draw a labeled box on every matching element and return a legend
    /// mapping each tag (`B7`) back to a selector (`*:nth(7)`) that
    /// `computer_act` accepts directly - visual grounding without pixel
    /// coordinates. Requires `app` or `pid` (annotation groups must be
    /// application-scoped) and is mutually exclusive with `region`.
    /// Default `false`.
    #[serde(default)]
    pub annotate: bool,
    /// Exact, unique top-level window selector to bound an annotated capture.
    pub window: Option<String>,
    /// Maximum delivered image width in pixels (default 1568). Larger
    /// captures are downscaled preserving aspect ratio; coordinates always
    /// refer to the delivered image.
    pub max_width: Option<u32>,
    /// How long to wait for the app to appear (element capture only), in
    /// milliseconds. Default 3000.
    pub timeout_ms: Option<u64>,
    /// ALSO write the PNG to this file path (any capture form) - relative
    /// paths resolve against morpheus's working directory; the file is
    /// overwritten. The image still returns inline so you can see it.
    /// Outside any project root the harness asks for approval.
    pub save_path: Option<String>,
    /// Target an OS SHELL SURFACE instead of an application (mutually
    /// exclusive with `app`/`pid`; requires `selector`): shoot the pixels
    /// under the matched element of the menu bar, Dock/taskbar/panel, tray
    /// status items, the desktop, or a flyout open right now. With
    /// `annotate: true` the legend covers the surface's elements the same
    /// way it covers an app's.
    pub surface: Option<SurfaceKind>,
}

/// Output of `computer_screenshot`.
///
/// The PNG travels inline via [`ScreenshotOutput::images`] (base64
/// `ImageBlock`s) - no file references.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ScreenshotOutput {
    /// Resolved application name for application-scoped captures.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// Reference for guarded actions in this computer session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation_id: Option<String>,
    /// Width of the DELIVERED image, in pixels (after any downscale).
    /// Coordinates for touch tools are expressed in this space.
    pub width: u32,
    /// Height of the DELIVERED image, in pixels.
    pub height: u32,
    /// Desktop-coordinate origin of the image: the desktop point under the
    /// delivered image's pixel (0, 0) - `(x, y)`.
    pub desktop_origin: (i32, i32),
    /// Desktop pixels per delivered image pixel - `(dx, dy)`. Map an image
    /// coordinate back to the screen as
    /// `desktop = desktop_origin + image_coord * desktop_scale`.
    pub desktop_scale: (f64, f64),
    /// Size of the encoded PNG in bytes.
    pub bytes: usize,
    /// Legend of the annotated capture: one entry per drawn box, mapping the
    /// tag drawn on the image (`B7`) to a selector that resolves the
    /// element - pass it to `computer_act` as-is. Empty for plain
    /// captures.
    pub legend: Vec<LegendEntryOutput>,
    /// Elements that matched the annotation selector but could not be
    /// drawn, each with the reason - the picture and the legend never
    /// disagree silently. Empty for plain captures.
    pub omitted: Vec<OmissionOutput>,
    /// How many matched elements were not described at all because the
    /// annotation cap (100) was reached. `0` when the cap did not bite;
    /// narrow the `selector` when it does.
    pub truncated: usize,
    /// Path the PNG was additionally written to, when `save_path` was given
    /// (echoed as provided).
    pub saved_to: Option<String>,
    /// Inline image payload (base64 PNG) for the multimodal channel.
    #[serde(skip)]
    pub images: Vec<aiface::connector::ImageBlock>,
}

/// One legend entry of an annotated capture: a box on the image plus the
/// selector that reaches the element it labels.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct LegendEntryOutput {
    /// Element in the capture's observation, when its scope is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub element_id: Option<u32>,
    /// What is drawn in the box - `"B7"`.
    pub tag: String,
    /// Selector usable as-is against the annotation scope -
    /// `"button[name='Export']:nth(7)"`. This round-trip is the point: read
    /// the tag off the image, act on the selector.
    pub selector: String,
    /// The element's role, snake_case as everywhere else.
    pub role: String,
    /// The element's accessible name, when it has one.
    pub name: Option<String>,
    /// The box colour, RGB, for correlating a box with its entry by eye.
    pub color: [u8; 3],
}

/// An element the annotation selector matched but that could not be drawn.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct OmissionOutput {
    /// The selector that would reach this element.
    pub selector: String,
    /// The element's role, snake_case.
    pub role: String,
    /// The element's accessible name, when it has one.
    pub name: Option<String>,
    /// Why it could not be drawn: `no_bounds`, `zero_area` or
    /// `outside_capture`.
    pub reason: String,
}

/// Output of `computer_snapshot`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SnapshotOutput {
    /// Observation that owns the element IDs shown in the tree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation_id: Option<String>,
    /// Name of the application the snapshot was taken from.
    pub app: String,
    /// Process ID of the application, when known.
    pub pid: Option<u32>,
    /// Rendered snapshot: an indented outline (`tree`) or pretty-printed
    /// JSON (`json`), one element per node with role, name, value and states.
    pub snapshot: String,
    /// Number of elements in the snapshot.
    pub elements: usize,
}

/// Serde predicate: omit a `false` flag from the JSON snapshot.
fn is_false(flag: &bool) -> bool {
    !*flag
}

/// Tri-state toggle value for a checkable control (`checked` in
/// [`ElementStates`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ToggleState {
    /// Checkable and currently off.
    Off,
    /// Checkable and currently on.
    On,
    /// Tri-state checkbox in the indeterminate state.
    Mixed,
}

impl From<xa11y::Toggled> for ToggleState {
    fn from(t: xa11y::Toggled) -> Self {
        match t {
            xa11y::Toggled::Off => Self::Off,
            xa11y::Toggled::On => Self::On,
            xa11y::Toggled::Mixed => Self::Mixed,
        }
    }
}

/// The element states a snapshot reports, normalized from the platform's
/// [`xa11y::StateSet`].
///
/// The subset is chosen for action planning: these are the flags that change
/// whether an interaction will succeed (a `disabled` button fails
/// `computer_act`'s press; a `hidden` row needs `scroll_into_view` first).
/// `modal`, `required` and `active` are included because each one explains a
/// failure the model would otherwise misread: a modal dialog silently
/// swallows clicks outside it, a `required` field left empty blocks submit,
/// and `active` names the window that actually receives input.
///
/// Default (`enabled` + `visible`, everything else off/absent) matches
/// [`xa11y::StateSet`]'s default, so "all defaults" renders as nothing in the
/// outline and as a predictable flat object in JSON.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ElementStates {
    /// Whether the element accepts interaction (`false` = aria `disabled`).
    pub enabled: bool,
    /// Whether the element is on-screen (`false` = aria `hidden`).
    pub visible: bool,
    /// Whether the element currently holds keyboard focus.
    pub focused: bool,
    /// `None` = not checkable. `Some(Off)` is meaningful (an unchecked
    /// checkbox), hence `Option` rather than a plain bool.
    pub checked: Option<ToggleState>,
    /// Whether the element is the selected item of its container.
    pub selected: bool,
    /// `None` = not expandable. `Some(false)` = a collapsed disclosure.
    pub expanded: Option<bool>,
    /// Whether the element accepts text input.
    pub editable: bool,
    /// Whether an async operation is in progress on the element.
    pub busy: bool,
    /// Whether the element is a modal dialog (input outside it is ignored).
    pub modal: bool,
    /// Whether a form field is required and still empty.
    pub required: bool,
    /// Whether this window is the active (foreground) one of its app.
    pub active: bool,
}

impl Default for ElementStates {
    fn default() -> Self {
        Self {
            enabled: true,
            visible: true,
            focused: false,
            checked: None,
            selected: false,
            expanded: None,
            editable: false,
            busy: false,
            modal: false,
            required: false,
            active: false,
        }
    }
}

impl ElementStates {
    /// Normalize a platform [`xa11y::StateSet`] into the reported subset.
    #[must_use]
    pub fn from_state_set(states: &xa11y::StateSet) -> Self {
        Self {
            enabled: states.enabled,
            visible: states.visible,
            focused: states.focused,
            checked: states.checked.map(ToggleState::from),
            selected: states.selected,
            expanded: states.expanded,
            editable: states.editable,
            busy: states.busy,
            modal: states.modal,
            required: states.required,
            active: states.active,
        }
    }

    /// Whether every flag matches the default (enabled + visible, nothing
    /// else). The outline renders nothing for such elements.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// aria-vocabulary tokens for the non-default flags, in fixed order:
    /// `disabled`, `hidden`, `focused`, `checked`/`unchecked`/`mixed`,
    /// `selected`, `expanded`/`collapsed`, `editable`, `busy`, `modal`,
    /// `required`, `active`. Fixed order keeps the outline predictable to
    /// parse.
    #[must_use]
    pub fn outline_tokens(&self) -> Vec<&'static str> {
        let mut tokens = Vec::new();
        if !self.enabled {
            tokens.push("disabled");
        }
        if !self.visible {
            tokens.push("hidden");
        }
        if self.focused {
            tokens.push("focused");
        }
        match self.checked {
            Some(ToggleState::On) => tokens.push("checked"),
            Some(ToggleState::Off) => tokens.push("unchecked"),
            Some(ToggleState::Mixed) => tokens.push("mixed"),
            None => {}
        }
        if self.selected {
            tokens.push("selected");
        }
        match self.expanded {
            Some(true) => tokens.push("expanded"),
            Some(false) => tokens.push("collapsed"),
            None => {}
        }
        if self.editable {
            tokens.push("editable");
        }
        if self.busy {
            tokens.push("busy");
        }
        if self.modal {
            tokens.push("modal");
        }
        if self.required {
            tokens.push("required");
        }
        if self.active {
            tokens.push("active");
        }
        tokens
    }
}

/// One element of the rendered snapshot: role, name, value, current states
/// and children.
///
/// This is the tool's own tree - xa11y's `TreeNode` carries no states, and
/// the builder below reads them from the same `ElementData` the node's
/// identity comes from, so building here adds zero extra provider round
/// trips per node.
#[derive(Debug, Clone, Default, Serialize)]
pub struct StateNode {
    /// Action target within this observation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub element_id: Option<u32>,
    /// Element role, snake_case (same vocabulary as selectors).
    pub role: String,
    /// Accessible name, when the element has one.
    pub name: Option<String>,
    /// Current value, when the element has one.
    pub value: Option<String>,
    /// Supplementary description (tooltip, help text), when present - often
    /// the only text that distinguishes two same-named controls.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Platform-assigned stable identifier (`stable_id` selector attribute),
    /// when present - resolves the same element across snapshots.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stable_id: Option<String>,
    /// Actions the platform says the element supports - the exact verb
    /// names `perform_action` accepts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    /// Current element states.
    pub states: ElementStates,
    /// Children were NOT read because `max_depth` was reached: the subtree is
    /// unknown, not empty.
    #[serde(default, skip_serializing_if = "is_false")]
    pub children_not_read: bool,
    /// Child elements.
    pub children: Vec<StateNode>,
}
/// Action to perform on the element matched by `selector`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActAction {
    /// Click / invoke the element via the accessibility action layer
    /// (buttons, links, menu items).
    #[default]
    Press,
    /// Set keyboard focus.
    Focus,
    /// Remove keyboard focus.
    Blur,
    /// Toggle a two- or three-state control (checkbox, switch).
    Toggle,
    /// Select the element (list item, tab, row).
    Select,
    /// Expand a disclosure, menu, combo box or tree item.
    Expand,
    /// Collapse an expanded element.
    Collapse,
    /// Open the element's context menu or dropdown.
    ShowMenu,
    /// Increment a stepper/slider.
    Increment,
    /// Decrement a stepper/slider.
    Decrement,
    /// Scroll the element into view.
    ScrollIntoView,
    /// Replace the element's text value entirely (text fields). Requires
    /// `value`.
    SetValue,
    /// Set a numeric value (slider, spinner). Requires `numeric_value`.
    SetNumericValue,
    /// Select a text range `start..end` inside the element. Requires `range`.
    SelectText,
    /// Type `value` at the element's caret (focuses it first, inserts rather
    /// than replacing). Requires `value`.
    TypeText,
    /// Platform-specific action by name (e.g. `"raise"`). Requires `value`.
    PerformAction,
}

/// Input for `computer_act` - ONE step of a semantic pipeline: either an
/// accessibility action on the element matched by `selector`, a keyboard
/// action (`key`/`text`), or a `wait` pause - chained via `then` with
/// shell `&&` semantics.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ComputerAct {
    /// Element from a snapshot or annotated screenshot in this session.
    pub observed: Option<ObservedElement>,
    /// Optional precondition, recovery and effect verification for an observed action.
    pub guard: Option<ActGuard>,
    /// Application name (exact match, e.g. 'Safari'). Provide `name` or `pid`.
    /// Semantic-action steps only.
    pub name: Option<String>,
    /// Application process ID. Provide `name` or `pid`. Semantic-action
    /// steps only.
    pub pid: Option<u32>,
    /// CSS-like selector for the target element, e.g. `button[name='OK']`.
    /// Required on a semantic-action step; absent on keyboard/wait steps.
    pub selector: Option<String>,
    /// 1-based match index when `selector` matches multiple elements
    /// (required for multiple matches).
    pub nth: Option<usize>,
    /// Action to perform (default `press`). Semantic-action steps only.
    pub action: Option<ActAction>,
    /// Text for `set_value`, `type_text` and `perform_action`.
    pub value: Option<String>,
    /// Number for `set_numeric_value`.
    pub numeric_value: Option<f64>,
    /// `[start, end]` (0-based; `end` EXCLUSIVE - `[0, 3]` selects three
    /// characters, matching the AT-SPI convention) for `select_text`.
    pub range: Option<Vec<u32>>,
    /// How long to wait for the app AND a visible+enabled element match, in
    /// milliseconds (default 3000). Unlike computer_snapshot/computer_screenshot,
    /// actions auto-wait for actionability.
    pub timeout_ms: Option<u64>,
    /// Target an OS SHELL SURFACE instead of an application (mutually
    /// exclusive with `name`/`pid`): the menu bar, Dock/taskbar/panel, tray
    /// status items, the desktop, or a flyout open right now. Semantic
    /// steps only - a surface has no process to type into; keyboard steps
    /// in the same chain still need an element step to have set focus.
    pub surface: Option<SurfaceKind>,
    // ── Keyboard fields (shared engine with computer_control) ──
    /// Key to tap, by name: single characters (lowercase - for uppercase
    /// hold `shift`) or named keys (`enter`, `escape`, `tab`, `space`,
    /// `backspace`, `delete`, `insert`, `up`, `down`, `left`, `right`,
    /// `home`, `end`, `pageup`, `pagedown`, `f1`..`f12`). Types into
    /// whatever holds keyboard focus NOW.
    pub key: Option<String>,
    /// Literal text to type into the focused element. Mutually exclusive
    /// with `key`.
    pub text: Option<String>,
    /// Modifier keys held while tapping `key` (`shift`, `ctrl`, `alt`,
    /// `meta`) - e.g. key `a` + `held: ["ctrl"]` = select all. `text`
    /// rejects `held`.
    pub held: Option<Vec<String>>,
    /// Milliseconds to WAIT as a STANDALONE step (no other fields): gives
    /// the app time to settle before the next step acts. Capped at 10 s.
    pub wait: Option<u64>,
    /// Keys to press DOWN and KEEP held as a STANDALONE step (no other
    /// fields): modifier names (`shift`, `ctrl`, `alt`, `meta`) or ordinary
    /// key names (`a`, `enter`, `space`…). E.g. `hold ["shift"]`, then a
    /// click step, then `release ["shift"]`. Keys stay down across steps
    /// and calls until a later `release` - release what you hold.
    pub hold: Option<Vec<String>>,
    /// Keys to RELEASE (pressed by an earlier `hold`) - STANDALONE step.
    pub release: Option<Vec<String>>,
    /// Optional NEXT step of the pipeline, executed only if this step
    /// succeeded. Same shape as this step, recursively.
    pub then: Option<Box<ComputerAct>>,
}

/// Checks and recovery for one observed semantic action.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActGuard {
    /// Required state before any input and again before the primary action.
    pub precondition: Option<UiCondition>,
    /// Any of these outcomes confirms the action. Include a durable outcome
    /// such as a record with a unique name when a toast may disappear.
    #[serde(default)]
    pub expect: Vec<UiCondition>,
    /// An explicitly known reversible navigation action in the same observation.
    pub reopen: Option<ReopenTarget>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UiCondition {
    /// Unique selector rooted at the observed window or shell surface.
    pub selector: String,
    /// Optional element whose observed window contains the condition.
    pub scope: Option<ObservedElement>,
    /// Defaults to visible when no exact value is specified.
    pub state: Option<WaitState>,
    /// Exact expected value, mutually exclusive with state.
    pub value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReopenTarget {
    /// Element ID from the primary target's observation and window.
    pub element_id: u32,
    /// Use press only for a control known to open the menu or panel.
    pub action: ReopenAction,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReopenAction {
    Press,
    Expand,
    ShowMenu,
}

#[derive(Debug, Clone, Copy, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GuardedStatus {
    NotDispatched,
    Dispatched,
    Confirmed,
    AlreadySatisfied,
    Uncertain,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct GuardedStep {
    pub step: usize,
    pub status: GuardedStatus,
    /// Recovery input was attempted. The provider may have applied it even
    /// if it returned an error.
    #[serde(skip_serializing_if = "is_false")]
    pub reopen_attempted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<SnapshotOutput>,
}

/// Output of `computer_act`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ActOutput {
    /// What was executed, per step: semantic actions as
    /// `<action> \`<selector>\` (app)`, keyboard steps as the tapped key +
    /// held modifiers or the typed text, waits as `waited N ms`.
    /// Pipeline steps join with ` → `.
    pub sent: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub guarded_steps: Vec<GuardedStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<usize>,
    /// Failure from a later unguarded step. Earlier guarded receipts are retained.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The condition `computer_wait` watches, mirroring xa11y's
/// [`xa11y::ElementState`] (the same vocabulary `computer_snapshot` reports
/// as state tokens).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum WaitState {
    /// A matching element exists in the tree.
    Attached,
    /// No element matches the selector (a dialog closed, a spinner went
    /// away). Tolerates the element never having existed.
    Detached,
    /// A matching element exists and is visible (default).
    #[default]
    Visible,
    /// A matching element is hidden or no longer exists.
    Hidden,
    /// A matching element exists and is enabled.
    Enabled,
    /// A matching element exists but is disabled.
    Disabled,
    /// A matching element holds keyboard focus.
    Focused,
    /// No matching element holds keyboard focus.
    Unfocused,
}

/// Input for `computer_wait` - block until a condition in a target
/// application is met, then time out with a diagnosis.
///
/// Three modes (mutually exclusive): an ELEMENT STATE (`selector` +
/// `state`, default `visible`), a VALUE condition (`selector` +
/// `value`/`value_contains`), or an app-scoped GRAPHICAL EVENT (`event`
/// with exactly one of `name`/`pid` - no selector).
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ComputerWait {
    /// Application name (exact match, e.g. `"Safari"`). Provide `name` or
    /// `pid` - exactly one, unless `surface` is used.
    pub name: Option<String>,
    /// Application process ID. Provide `name` or `pid` - exactly one, unless
    /// `surface` is used.
    pub pid: Option<u32>,
    /// Target an OS SHELL SURFACE instead of an application (mutually
    /// exclusive with `name`/`pid`, element modes only): menu bar, taskbar,
    /// panel, dock, status items, desktop, or a flyout open right now.
    pub surface: Option<SurfaceKind>,
    /// CSS-like selector for the element to watch, e.g.
    /// `progress_bar[name='Exporting…']`. Element-state and value modes.
    pub selector: Option<String>,
    /// 1-based match index when `selector` matches multiple elements
    /// (default 1).
    pub nth: Option<usize>,
    /// The element condition to wait for (default `visible`).
    pub state: Option<WaitState>,
    /// Wait until the element's value EQUALS this string (e.g. `"100%"`).
    /// Requires `selector`; mutually exclusive with `state`.
    pub value: Option<String>,
    /// Wait until the element's value CONTAINS this substring. Requires
    /// `selector`; mutually exclusive with `state`.
    pub value_contains: Option<String>,
    /// Wait until the element's NUMERIC value (slider, spinner, progress bar)
    /// reaches at least this number. Requires `selector`; mutually exclusive
    /// with `state`/`value`/`value_contains`.
    pub numeric_value_gte: Option<f64>,
    /// Wait for a GRAPHICAL EVENT in the application INSTEAD of an element
    /// condition - app-scoped: needs exactly one of `name`/`pid`, takes no
    /// `selector`/`nth`/`state`/`value`. The platform's event stream
    /// answers "wait until something happens" without a poll loop.
    pub event: Option<WaitEvent>,
    /// How long to wait for the condition, in milliseconds. Default 10 000;
    /// capped at 60 000 so a stuck call cannot pin the session for minutes.
    pub timeout_ms: Option<u64>,
}

/// Graphical event `computer_wait` listens for (app-scoped). Mirrors
/// xa11y's [`xa11y::EventKind`]; a variant's coverage notes carry over.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaitEvent {
    /// A new window of the app was created (the app-scoped answer to "wait
    /// for the window to appear").
    #[default]
    WindowOpened,
    /// One of the app's windows was closed (a dialog accepted/cancelled -
    /// pair with the window's `close` action).
    WindowClosed,
    /// An app window gained the system foreground. Not emitted on Windows
    /// (UIA has no first-class activation event).
    WindowActivated,
    /// An app window lost the system foreground. Not emitted on Windows.
    WindowDeactivated,
    /// Keyboard focus moved to a different element inside the app (target:
    /// the element that GAINED focus).
    FocusChanged,
    /// An element's value changed (progress, slider, text contents…).
    ValueChanged,
    /// Text content changed in an editable element (distinct pulse from
    /// `value_changed` on some toolkits).
    TextChanged,
    /// An element's name/label changed.
    NameChanged,
    /// An element gained or lost a boolean state flag (enabled, checked,
    /// busy, minimized… - the target identifies the element; the flag and
    /// its new value are not reported in the wire output).
    StateChanged,
    /// Elements were added/removed or the tree was invalidated (list
    /// populated, pane opened).
    StructureChanged,
    /// The selected item(s) of a container changed.
    SelectionChanged,
    /// A menu became visible.
    MenuOpened,
    /// A menu was dismissed.
    MenuClosed,
    /// The app posted an accessibility announcement / alert (live region).
    /// No text payload - re-query a nearby alert for contents.
    Announcement,
}

/// Output of `computer_wait` when the condition was met in time.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WaitOutput {
    /// Resolved application name for application-scoped conditions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// Whether the condition was met before the timeout (always `true` in
    /// the success response - a timeout is an error carrying the diagnosis).
    pub met: bool,
    /// How long the call actually waited, in milliseconds.
    pub elapsed_ms: u64,
    /// The state the element was in when the condition was met - a
    /// convenience sanity check for the model (e.g. a `detached` wait's
    /// element is gone; an `enabled` wait's element reports enabled).
    pub observed: WaitObservation,
}

/// What the watched element looked like when the wait resolved.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WaitObservation {
    /// Whether an element matched the selector at resolution time.
    pub attached: bool,
    /// Whether the matched element was visible (absent when detached).
    pub visible: Option<bool>,
    /// Whether the matched element was enabled (absent when detached).
    pub enabled: Option<bool>,
    /// Whether the matched element held keyboard focus (absent when
    /// detached).
    pub focused: Option<bool>,
}

/// The event that arrived when an `event` wait resolved.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WaitedEvent {
    /// The event kind, in the same snake_case vocabulary the `event`
    /// argument uses (an unknown future platform kind falls back to its
    /// Rust variant name).
    pub kind: String,
    /// Name of the application that produced the event.
    pub app: String,
    /// Process ID of the application that produced the event.
    pub pid: Option<u32>,
    /// The element the event was about (the window that opened, the field
    /// that changed, …), when the platform reported one.
    pub element: Option<WaitedEventTarget>,
}

/// Snapshot of the element an event was about.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WaitedEventTarget {
    /// Element role, snake_case (same vocabulary as selectors).
    pub role: String,
    /// Accessible name, when the element has one.
    pub name: Option<String>,
    /// Current value, when the element has one.
    pub value: Option<String>,
}

/// Output of `computer_wait` - one shape per mode.
///
/// Untagged: the model sees the plain `WaitOutput` (element condition) or
/// `EventWaitOutput` (event) JSON, never the enum wrapper.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum WaitResult {
    /// Element-state / value condition met.
    State(WaitOutput),
    /// A subscribed graphical event arrived.
    Event(WaitedEvent),
}

/// Which OS shell surface to target instead of an application - the parts
/// of the desktop OUTSIDE any app: menu bar, Dock/taskbar/panel, tray
/// status items, the desktop itself, transient flyouts (Notification
/// Center, Quick Settings, shell context menus). Mirrors xa11y's
/// [`xa11y::ShellSurfaceKind`] exactly (same snake_case wire spelling).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceKind {
    /// The frontmost application's menu bar (macOS: File → Save As, the
    /// Apple menu). Windows/Linux: per-window menu bars live in the app's
    /// own tree, not here.
    #[default]
    MenuBar,
    /// System status items / tray icons (macOS menu-bar extras, Windows
    /// tray overflow needs a press first - content only exists while the
    /// overflow is open).
    StatusItems,
    /// The Windows taskbar.
    Taskbar,
    /// Linux desktop panels (GNOME top bar, KDE panel, …).
    Panel,
    /// The macOS Dock.
    Dock,
    /// The desktop itself (icons, wallpaper-level widgets).
    Desktop,
    /// Transient shell flyouts open RIGHT NOW: Notification Center, Quick
    /// Settings, shell context menus. They exist only while open - the
    /// caller performs the press that opens them on a real element first,
    /// then re-enumerates.
    Flyout,
    /// A shell surface the platform reported without a known kind.
    Unknown,
}

/// Pointer action to perform at desktop coordinates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PointerAction {
    /// Left-click at (`x`, `y`).
    #[default]
    Click,
    /// Double left-click at (`x`, `y`).
    DoubleClick,
    /// Right-click at (`x`, `y`).
    RightClick,
    /// Move the cursor to (`x`, `y`) without clicking.
    Move,
    /// Press a mouse button down at the current position (`button`, default
    /// left) - pair with `up` for custom drags.
    Down,
    /// Release a previously pressed mouse button.
    Up,
    /// Scroll by (`dx`, `dy`) wheel steps at (`x`, `y`). Requires `dx`/`dy`.
    Scroll,
    /// Press at the start point, interpolate movement to the end point
    /// (~60 Hz), release. Requires both endpoints - coordinates (`x`/`y` +
    /// `x2`/`y2`) or elements (`selector` + `to_selector`), not a mix.
    /// `duration_ms` paces the movement (default 150, min 50).
    Drag,
}

/// Where a pointer action lands inside the element's bounds.
///
/// The element form is tree-grounded and therefore allowed in Build mode;
/// the coordinate form is position-dependent and stays Yolo/Command only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PointerAnchor {
    /// Center of the bounds (default).
    #[default]
    Center,
    /// Top-left corner (half-open bounds: the last point inside, not the
    /// exclusive edge).
    TopLeft,
    /// Top-right corner.
    TopRight,
    /// Bottom-left corner.
    BottomLeft,
    /// Bottom-right corner.
    BottomRight,
}

/// Input for `computer_control` - one step of a desktop-control pipeline:
/// EITHER a pointer action (click/scroll/move/drag - `key`/`text` absent)
/// OR a keyboard action (`key` or `text`), at raw coordinates or on an
/// accessibility-tree element.
///
/// A step may chain the NEXT step via `then`: the steps run sequentially in
/// a single call, each only if the previous succeeded (shell `&&` semantics)
/// - the first failing step aborts the chain with the point of failure.
/// Targeting is PER STEP: the canonical pattern is `click` an element (the
/// real click moves OS keyboard focus - the one mechanism that works on
/// every toolkit) and `then` type into the focused field. `up` needs no
/// target.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ComputerControl {
    /// Element or image point from an observation in this session.
    pub observed: Option<ObservedPointer>,
    // ── Pointer fields ──
    /// X coordinate in desktop pixels (coordinate form; also the drag START).
    pub x: Option<i32>,
    /// Y coordinate in desktop pixels (coordinate form; also the drag START).
    pub y: Option<i32>,
    /// Pointer action (default `click`). Ignored - and rejected together
    /// with any other pointer field - when the step is a keyboard step
    /// (`key`/`text`).
    pub action: Option<PointerAction>,
    /// Button for `down`/`up` (`left` default, `right`, `middle`).
    pub button: Option<String>,
    /// Horizontal scroll delta (wheel steps) for `scroll`.
    pub dx: Option<i32>,
    /// Vertical scroll delta (wheel steps) for `scroll`; positive scrolls down.
    pub dy: Option<i32>,
    /// Targeting PER STEP: application name (exact match) scoping
    /// `selector`. Provide `app` or `pid` - exactly one, only together with
    /// `selector`.
    pub app: Option<String>,
    /// Application process ID for the element form. Per step.
    pub pid: Option<u32>,
    /// Target an OS SHELL SURFACE instead of an application (mutually
    /// exclusive with `app`/`pid`; only together with `selector`): the
    /// menu bar, Dock/taskbar/panel, tray status items, the desktop, or a
    /// flyout open right now. Pointer steps act on the element matched
    /// under the surface's root the same way they do under an app-scoped
    /// step.
    pub surface: Option<SurfaceKind>,
    /// CSS-like selector of the element this step acts on, e.g.
    /// `"button[name='OK']"` - the point resolves from the element's CURRENT
    /// bounds when the step runs, never stale. A `click` on an element moves
    /// OS keyboard focus to it, which is how the next step's typing finds
    /// the right field. Per step.
    pub selector: Option<String>,
    /// 1-based match index when `selector` matches multiple elements
    /// (required for multiple matches). Requires `selector`. Per step.
    pub nth: Option<usize>,
    /// Where inside the element's bounds the point lands (default `center`).
    pub anchor: Option<PointerAnchor>,
    /// Number of consecutive clicks for click actions (1 default, 2 =
    /// double-click, 3 = triple). Independent of `action`: `click` +
    /// `count: 2` is a double-click.
    pub count: Option<u32>,
    /// Modifier keys for THIS step: held during a click or drag, or held
    /// while tapping `key` (`shift`, `ctrl`, `alt`, `meta`) - e.g. `click` +
    /// `held: ["ctrl"]` = ctrl+click; key `a` + `held: ["ctrl"]` = select
    /// all. `text` rejects `held`.
    pub held: Option<Vec<String>>,
    /// End X for `drag` (with `y2`). Mutually exclusive with `to_selector`.
    pub x2: Option<i32>,
    /// End Y for `drag`.
    pub y2: Option<i32>,
    /// End element selector for `drag` (CSS-like selector on the same app) -
    /// the element form for the drag's end point. Mutually exclusive with
    /// `x2`/`y2`.
    pub to_selector: Option<String>,
    /// Total duration of a `drag`'s movement, in milliseconds (default 150,
    /// range 50–10000). The pointer follows an eased path.
    pub duration_ms: Option<u64>,
    // ── Keyboard fields ──
    /// Key to tap, by name: single characters (`a`, `5`, `.` - lowercase;
    /// for uppercase hold `shift`), or `enter`, `escape`, `tab`, `space`,
    /// `backspace`, `delete`, `insert`, `up`, `down`, `left`, `right`,
    /// `home`, `end`, `pageup`, `pagedown`, `f1`..`f12`. Typing goes into
    /// the element focused by an earlier step's element click (or whatever
    /// holds focus).
    pub key: Option<String>,
    /// Literal text to type into the focused element. On Linux, the current
    /// keyboard layout must support all characters. Mutually exclusive with `key`.
    pub text: Option<String>,
    /// Optional standalone pause capped at 10 s. Prefer a condition in
    /// computer_sequence when a step depends on a UI transition.
    pub wait: Option<u64>,
    /// Keys to press DOWN and KEEP held as a STANDALONE step (no other
    /// fields): modifier names (`shift`, `ctrl`, `alt`, `meta`) or ordinary
    /// key names (`a`, `enter`, `space`…). E.g. `hold ["shift"]`, then a
    /// click step, then `release ["shift"]` = shift + click across steps.
    /// Keys stay down across steps and calls until a later `release` -
    /// release what you hold.
    pub hold: Option<Vec<String>>,
    /// Keys to RELEASE (pressed by an earlier `hold`) - STANDALONE step.
    pub release: Option<Vec<String>>,
    /// Optional NEXT step of the pipeline, executed only if this step
    /// succeeded (e.g. click `text_field` → then text `"olá"` → then key
    /// `enter`). Same shape as this step, recursively.
    pub then: Option<Box<ComputerControl>>,
}

/// Output of `computer_control`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ControlOutput {
    /// What was executed, per step: pointer actions as
    /// `click <what>@x,y`, keyboard steps as the tapped key + held modifiers
    /// or the typed text. Pipeline steps join with ` → `.
    pub sent: String,
    /// Why an observed image point was rejected before input was sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejected: Option<String>,
    /// Fresh image of the target area for the next decision.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crop: Option<ScreenshotOutput>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ObservedElement {
    pub observation_id: String,
    pub element_id: u32,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ObservedPoint {
    pub observation_id: String,
    pub image_x: i32,
    pub image_y: i32,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ObservedPointer {
    Element(ObservedElement),
    Image(ObservedPoint),
}
