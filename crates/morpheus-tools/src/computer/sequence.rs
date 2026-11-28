//! A window-scoped desktop sequence with explicit dialog transitions.

use std::sync::{Arc, atomic::AtomicBool};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use xa11y::{Element, InputSim, Key, MouseButton, Role, Selector};
use xa11y_core::selector::matches_simple;

use super::{
    control::verified_point,
    execution, keyboard, mouse,
    observation::{BoundTarget, Frame, Observations, Scope},
    recovery::{Budget, ScopedLocator, navigation_action, scoped_element, scoped_selector},
    snapshot::window_snapshot,
    touch,
    types::{
        ActAction, ComputerAct, ComputerControl, GuardedStatus, GuardedStep, ObservedElement,
        PointerAction, ReopenAction, ReopenTarget, SnapshotOutput, WaitState,
    },
    wait::condition_met,
};

const TOOL: &str = "computer_sequence";
const MAX_STEPS: usize = 24;
const MAX_TIMEOUT_MS: u64 = 30_000;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComputerSequence {
    /// A reference in the window that will own the sequence.
    pub observed: ObservedElement,
    /// A shared deadline for the whole sequence in milliseconds. Defaults to 10000.
    #[schemars(range(min = 1, max = 30000))]
    pub timeout_ms: Option<u64>,
    /// Include a fuller snapshot on success or interruption.
    #[schemars(range(max = 12))]
    pub snapshot_depth: Option<usize>,
    #[schemars(length(min = 1, max = 24))]
    pub steps: Vec<SequenceStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SequenceStep {
    Act {
        selector: String,
        action: Option<ActAction>,
        value: Option<String>,
        numeric_value: Option<f64>,
        range: Option<Vec<u32>>,
        /// An observed reversible opener from the initial window.
        reopen: Option<ReopenTarget>,
    },
    Pointer {
        selector: String,
        action: Option<PointerAction>,
        dx: Option<i32>,
        dy: Option<i32>,
    },
    PointerUp,
    Key {
        selector: String,
        key: String,
    },
    KeyDown {
        selector: String,
        key: String,
    },
    KeyUp {
        key: String,
    },
    Text {
        selector: String,
        text: String,
    },
    Wait {
        selector: String,
        state: Option<WaitState>,
        value: Option<String>,
    },
    /// After a guarded opener, bind the newly opened modal with this selector.
    EnterDialog {
        selector: String,
    },
    /// Wait for that modal to close, then resume in the original window.
    LeaveDialog,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SequenceOutput {
    pub steps: Vec<GuardedStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<SnapshotOutput>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cleanup_errors: Vec<String>,
}

pub(super) fn description() -> serde_json::Value {
    serde_json::json!({
        "name": TOOL,
        "description": concat!(
            "Run a bounded sequence in the window of an observed element. Selectors ",
            "are relative to the active window and must uniquely match. Use act with ",
            "set_value to replace an editable field. Mix semantic ",
            "act, verified pointer, focused text/key and wait steps with one deadline. ",
            "After a step that opens a modal, use enter_dialog with its unique selector, ",
            "then act inside it. Use leave_dialog after dismissing it and verify the ",
            "durable outcome with wait in the original window. A stopped_at response ",
            "preserves earlier receipts. A mutating step can report uncertain after ",
            "dispatch. Read the result before repeating it. A bounded fresh snapshot ",
            "is included on interruption when the window can still be identified. ",
            "Set snapshot_depth to request a fuller snapshot. Key and button holds ",
            "belong to this call and are released when it ends."
        ),
        "inputSchema": schemars::schema_for!(ComputerSequence),
    })
}

pub(super) async fn run(
    input: ComputerSequence,
    observations: Observations,
) -> Result<SequenceOutput, String> {
    execution::blocking(TOOL, move |cancelled| {
        let prepared = prepare(&input)?;
        run_blocking(&input, &observations, &prepared, cancelled)
    })
    .await
}

impl SequenceStep {
    pub(super) fn selector(&self) -> Option<&str> {
        match self {
            Self::Act { selector, .. }
            | Self::Pointer { selector, .. }
            | Self::Key { selector, .. }
            | Self::KeyDown { selector, .. }
            | Self::Text { selector, .. }
            | Self::Wait { selector, .. }
            | Self::EnterDialog { selector } => Some(selector),
            Self::KeyUp { .. } | Self::PointerUp | Self::LeaveDialog => None,
        }
    }

    fn may_open_dialog(&self) -> bool {
        matches!(
            self,
            Self::Act {
                action: None
                    | Some(ActAction::Press | ActAction::ShowMenu | ActAction::PerformAction),
                ..
            } | Self::Pointer {
                action: None | Some(PointerAction::Click | PointerAction::DoubleClick),
                ..
            } | Self::Key { .. }
        )
    }
}

/// Validate the complete sequence without accessing the desktop.
pub fn validate(input: &ComputerSequence) -> Result<(), String> {
    prepare(input).map(|_| ())
}

fn prepare(input: &ComputerSequence) -> Result<Vec<Option<Selector>>, String> {
    if input.observed.observation_id.trim().is_empty() || input.observed.element_id == 0 {
        return Err(format!("{TOOL}: provide an observed window reference"));
    }
    prepare_steps(&input.steps, input.timeout_ms, input.snapshot_depth)
}

pub(super) fn prepare_steps(
    steps: &[SequenceStep],
    timeout_ms: Option<u64>,
    snapshot_depth: Option<usize>,
) -> Result<Vec<Option<Selector>>, String> {
    if steps.is_empty() || steps.len() > MAX_STEPS {
        return Err(format!("{TOOL}: use between 1 and {MAX_STEPS} steps"));
    }
    if !matches!(timeout_ms, None | Some(1..=MAX_TIMEOUT_MS))
        || snapshot_depth.is_some_and(|depth| depth > 12)
    {
        return Err(format!(
            "{TOOL}: timeout_ms must be 1–{MAX_TIMEOUT_MS} and snapshot_depth at most 12"
        ));
    }
    let mut state = PlannedState::default();
    steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            let previous = index.checked_sub(1).map(|index| &steps[index]);
            state
                .step(step, previous)
                .map_err(|error| format!("{TOOL}: step {}: {error}", index + 1))
        })
        .collect()
}

#[derive(Default)]
struct PlannedState {
    dialog: bool,
    button: bool,
    keys: Vec<Key>,
}

impl PlannedState {
    fn step(
        &mut self,
        step: &SequenceStep,
        previous: Option<&SequenceStep>,
    ) -> Result<Option<Selector>, String> {
        let selector = step.selector().map(scoped_selector).transpose()?;
        match step {
            SequenceStep::Act {
                action,
                value,
                numeric_value,
                range,
                reopen,
                ..
            } => {
                touch::validate_payload(&semantic(*action, value, *numeric_value, range), TOOL)?;
                if let Some(reopen) = reopen
                    && (reopen.element_id == 0 || self.dialog)
                {
                    return Err("reopen requires an observed opener in the initial window".into());
                }
            }
            SequenceStep::Pointer { action, dx, dy, .. } => {
                let action = action.unwrap_or_default();
                if matches!(action, PointerAction::Up | PointerAction::Drag) {
                    return Err("use pointer_up to release a held button. Drag is available in computer_control.".into());
                }
                if action != PointerAction::Scroll && (dx.is_some() || dy.is_some()) {
                    return Err("dx and dy apply to scroll".into());
                }
                if self.button && action != PointerAction::Move {
                    return Err(
                        "release the sequence's pointer button before another pointer action"
                            .into(),
                    );
                }
                mouse::validate(
                    &ComputerControl {
                        x: Some(0),
                        y: Some(0),
                        action: Some(action),
                        dx: *dx,
                        dy: *dy,
                        ..Default::default()
                    },
                    TOOL,
                )?;
                self.button |= action == PointerAction::Down;
            }
            SequenceStep::PointerUp => {
                if !std::mem::take(&mut self.button) {
                    return Err("pointer_up needs a pointer button held by this sequence".into());
                }
            }
            SequenceStep::Key { key, .. } => {
                let key = keyboard::parse_key(key, TOOL)?;
                if self.keys.contains(&key) {
                    return Err("release the key before tapping it".into());
                }
            }
            SequenceStep::KeyDown { key, .. } => {
                let key = hold_key(key)?;
                if self.keys.contains(&key) {
                    return Err("the requested key is already held by this sequence".into());
                }
                self.keys.push(key);
            }
            SequenceStep::KeyUp { key } => {
                let key = hold_key(key)?;
                let index = self
                    .keys
                    .iter()
                    .position(|held| *held == key)
                    .ok_or("key_up needs a key held by this sequence")?;
                self.keys.remove(index);
            }
            SequenceStep::Text { text, .. } => {
                if text.is_empty() || text.chars().any(char::is_control) {
                    return Err("a text step requires printable text. Use a targeted key step for control keys.".into());
                }
                if !self.keys.is_empty() {
                    return Err("release the sequence's keys before typing text".into());
                }
            }
            SequenceStep::Wait {
                state: Some(_),
                value: Some(_),
                ..
            } => {
                return Err("a wait step accepts state or value".into());
            }
            SequenceStep::EnterDialog { .. } => {
                if self.dialog
                    || !previous.is_some_and(SequenceStep::may_open_dialog)
                    || !selector
                        .as_ref()
                        .is_some_and(|selector| selector.segments.len() == 1)
                {
                    return Err("enter_dialog requires a single selector immediately after a dialog opener in the original window".into());
                }
                self.dialog = true;
            }
            SequenceStep::LeaveDialog => {
                if !self.dialog {
                    return Err("leave_dialog requires an entered dialog".into());
                }
                self.dialog = false;
            }
            _ => {}
        }
        Ok(selector)
    }
}

fn semantic(
    action: Option<ActAction>,
    value: &Option<String>,
    numeric_value: Option<f64>,
    range: &Option<Vec<u32>>,
) -> ComputerAct {
    ComputerAct {
        action,
        value: value.clone(),
        numeric_value,
        range: range.clone(),
        ..Default::default()
    }
}

fn run_blocking(
    input: &ComputerSequence,
    store: &Observations,
    selectors: &[Option<Selector>],
    cancelled: &AtomicBool,
) -> Result<SequenceOutput, String> {
    let budget = Budget::new(input.timeout_ms.unwrap_or(10_000), cancelled);
    let _lease = execution::acquire(cancelled, Some(budget.deadline()))?;
    let anchor = store.bound(&input.observed)?;
    let mut scope = WindowScope::new((**anchor.frame()).clone());
    let openers = input
        .steps
        .iter()
        .map(|step| {
            let SequenceStep::Act {
                reopen: Some(reopen),
                ..
            } = step
            else {
                return Ok(None);
            };
            let target = store.bound(&ObservedElement {
                observation_id: input.observed.observation_id.clone(),
                element_id: reopen.element_id,
            })?;
            if !Arc::ptr_eq(anchor.frame(), target.frame()) {
                return Err("the reversible opener must be in the initial observed window".into());
            }
            Ok::<_, String>(Some(Opener::Observed(target, reopen.action)))
        })
        .collect::<Result<Vec<_>, _>>()?;
    run_steps(
        &input.steps,
        selectors,
        &openers,
        &mut scope,
        0,
        input.snapshot_depth,
        store,
        budget,
    )
}

pub(super) enum Opener {
    Observed(BoundTarget, ReopenAction),
    Semantic {
        source: String,
        selector: Selector,
        action: ReopenAction,
    },
}

impl Opener {
    fn resolve(&self, window: &Element) -> Result<(Element, ReopenAction), String> {
        match self {
            Self::Observed(target, action) => Ok((
                target.find(window)?.ok_or_else(|| target.missing())?,
                *action,
            )),
            Self::Semantic {
                source,
                selector,
                action,
            } => Ok((
                scoped_element(window, selector, source)?
                    .ok_or_else(|| format!("reversible opener {source:?} is unavailable"))?,
                *action,
            )),
        }
    }
}

pub(super) fn run_steps(
    steps: &[SequenceStep],
    selectors: &[Option<Selector>],
    openers: &[Option<Opener>],
    scope: &mut WindowScope,
    start: usize,
    snapshot_depth: Option<usize>,
    store: &Observations,
    mut budget: Budget<'_>,
) -> Result<SequenceOutput, String> {
    if keyboard::has_held_keys() || mouse::has_held_buttons() {
        return Err(
            "release input held by an earlier desktop call before starting a sequence".into(),
        );
    }
    budget.events = scope.original.subscribe();
    let mut inputs = InputLease::default();
    let mut output = SequenceOutput {
        steps: Vec::new(),
        app: match scope.original.scope() {
            Scope::App { name, .. } => Some(name.clone()),
            Scope::Surface(_) => None,
        },
        stopped_at: None,
        snapshot: None,
        cleanup_errors: Vec::new(),
    };
    for (index, ((step, selector), opener)) in steps
        .iter()
        .zip(selectors)
        .zip(openers)
        .enumerate()
        .skip(start)
    {
        let mut report = GuardedStep {
            step: index + 1,
            status: GuardedStatus::NotDispatched,
            reopen_attempted: false,
            detail: None,
            snapshot: None,
        };
        let result = budget.ensure_time().and_then(|()| {
            // Establish that this modal was absent before its opener acted.
            if let Some(SequenceStep::EnterDialog { .. }) = steps.get(index + 1)
                && !scope.visible_dialogs()?.is_empty()
            {
                return Err("a modal is already open in the observed application".into());
            }
            run_step(
                step,
                selector.as_ref(),
                opener.as_ref(),
                scope,
                &mut inputs,
                &budget,
                &mut report,
            )
        });
        match result {
            Ok(detail) => report.detail = Some(detail),
            Err(error) => {
                report.detail = Some(error);
                output.stopped_at = Some(index + 1);
            }
        }
        output.steps.push(report);
        if output.stopped_at.is_some() {
            break;
        }
    }
    output.cleanup_errors = inputs.release();
    if budget.running() && (output.stopped_at.is_some() || snapshot_depth.is_some()) {
        let depth = snapshot_depth.unwrap_or(3);
        let frame = scope.active();
        output.snapshot = frame
            .refresh()
            .and_then(|window| {
                window_snapshot(
                    store,
                    frame,
                    &window,
                    &window,
                    depth,
                    if snapshot_depth.is_some() { 1000 } else { 64 },
                )
                .ok()
            })
            .or_else(|| {
                scope.original.refresh().and_then(|window| {
                    window_snapshot(store, &scope.original, &window, &window, depth, 64).ok()
                })
            });
    }
    Ok(output)
}

#[derive(Clone)]
pub(super) struct WindowScope {
    original: Frame,
    dialog: Option<Frame>,
}

impl WindowScope {
    pub(super) fn new(original: Frame) -> Self {
        Self {
            original,
            dialog: None,
        }
    }

    pub(super) fn original(&self) -> &Frame {
        &self.original
    }

    pub(super) fn active(&self) -> &Frame {
        self.dialog.as_ref().unwrap_or(&self.original)
    }

    fn verify_document_in_dialog(&self) -> Result<(), String> {
        if self.dialog.is_some() {
            self.read_original()?;
        }
        Ok(())
    }

    pub(super) fn read_original(&self) -> Result<Element, String> {
        let window = self
            .original
            .read()?
            .ok_or("the original document window disappeared")?;
        self.original.check_context(&window, &[])?;
        Ok(window)
    }

    pub(super) fn visible_dialogs(&self) -> Result<Vec<Element>, String> {
        let Scope::App { .. } = self.original.scope() else {
            return Err("dialog transitions require an observed application window".into());
        };
        Ok(self
            .original
            .scope()
            .windows()?
            .into_iter()
            .filter(|window| {
                window.states.visible && (window.states.modal || window.role == Role::Dialog)
            })
            .collect())
    }

    fn enter(&mut self, selector: &Selector, budget: &Budget<'_>) -> Result<String, String> {
        loop {
            self.read_original()?;
            let dialogs = self.visible_dialogs()?;
            if let [dialog] = dialogs.as_slice()
                && matches_simple(dialog.data(), &selector.segments[0].simple)
            {
                self.dialog = Some(
                    Frame::new(self.original.scope().clone(), dialog)
                        .ok_or("the new dialog does not have a verifiable identity")?,
                );
                return Ok(format!("entered dialog {:?}", dialog.name));
            }
            if !dialogs.is_empty() {
                return Err(
                    "an unexpected or ambiguous dialog opened in the observed application".into(),
                );
            }
            budget.pause()?;
        }
    }

    fn leave(&mut self, budget: &Budget<'_>) -> Result<String, String> {
        let dialog = self.dialog.as_ref().ok_or("no entered dialog to leave")?;
        loop {
            self.read_original()?;
            let windows = self.original.scope().windows()?;
            if !dialog.is_visible(&windows) {
                self.original.resolve()?;
                self.dialog = None;
                return Ok("returned to the original window".into());
            }
            if windows.iter().filter(|window| is_dialog(window)).count() != 1 {
                return Err("the active dialog changed during the sequence".into());
            }
            budget.pause()?;
        }
    }
}

fn is_dialog(window: &Element) -> bool {
    window.states.visible && (window.states.modal || window.role == Role::Dialog)
}

fn run_step(
    step: &SequenceStep,
    selector: Option<&Selector>,
    opener: Option<&Opener>,
    scope: &mut WindowScope,
    inputs: &mut InputLease,
    budget: &Budget<'_>,
    report: &mut GuardedStep,
) -> Result<String, String> {
    match step {
        SequenceStep::EnterDialog { .. } => {
            let detail = scope.enter(selector.expect("prepared dialog selector"), budget)?;
            report.status = GuardedStatus::Confirmed;
            return Ok(detail);
        }
        SequenceStep::LeaveDialog => {
            let detail = scope.leave(budget)?;
            report.status = GuardedStatus::Confirmed;
            return Ok(detail);
        }
        SequenceStep::KeyUp { key } => {
            inputs.key_up(hold_key(key)?)?;
            report.status = GuardedStatus::Dispatched;
            return Ok(format!("released {key}"));
        }
        SequenceStep::PointerUp => {
            inputs.button_up()?;
            report.status = GuardedStatus::Dispatched;
            return Ok("released pointer button".into());
        }
        _ => {}
    }
    let selector = selector.expect("prepared element selector");
    let source = step.selector().expect("selector field");
    let mut target = ScopedLocator::new(selector, source);
    loop {
        scope.verify_document_in_dialog()?;
        let frame = scope.active();
        if let SequenceStep::Wait { state, value, .. } = step {
            let window = frame.read()?.ok_or("the active window disappeared")?;
            frame.check_context(&window, &[])?;
            let element = target.find(&window)?;
            if condition_met(element.as_ref(), *state, value.as_deref()) {
                report.status = GuardedStatus::Confirmed;
                return Ok(format!("condition met for {source:?}"));
            }
        } else {
            let window = frame.resolve()?;
            let element = target.find(&window)?;
            if let Some(element) = element {
                return dispatch(step, &element, &window, scope, inputs, budget, report);
            }
            if let Some(opener) = opener
                && !report.reopen_attempted
            {
                let (element, action) = opener.resolve(&window)?;
                let action = navigation_action(action, &element)?;
                budget.ensure_time()?;
                report.reopen_attempted = true;
                touch::run_observed(
                    &ComputerAct {
                        action: Some(action),
                        ..Default::default()
                    },
                    &element,
                    TOOL,
                )?;
                continue;
            }
        }
        budget
            .pause()
            .map_err(|error| format!("{error} Waiting for {source:?}"))?;
    }
}

fn dispatch(
    step: &SequenceStep,
    element: &Element,
    window: &Element,
    scope: &WindowScope,
    inputs: &mut InputLease,
    budget: &Budget<'_>,
    report: &mut GuardedStep,
) -> Result<String, String> {
    let frame = scope.active();
    let sent = match step {
        SequenceStep::Act {
            action,
            value,
            numeric_value,
            range,
            ..
        } => {
            let input = semantic(*action, value, *numeric_value, range);
            if !touch::usable(
                element,
                input.action.unwrap_or_default(),
                input.value.as_deref(),
            ) {
                return Err("the target is hidden or disabled".into());
            }
            budget.ensure_time()?;
            report.status = GuardedStatus::Uncertain;
            touch::run_observed(&input, element, TOOL)?
        }
        SequenceStep::Pointer { action, dx, dy, .. } => {
            frame.check_pointer_scope(window)?;
            let point = verified_point(element, window, Default::default())?;
            let action = action.unwrap_or_default();
            if inputs.button.is_some() && action != PointerAction::Move {
                return Err(
                    "release the sequence's pointer button before sending another pointer action"
                        .into(),
                );
            }
            let sim = inputs.sim()?;
            budget.ensure_time()?;
            if matches!(
                action,
                PointerAction::Click
                    | PointerAction::DoubleClick
                    | PointerAction::RightClick
                    | PointerAction::Down
            ) {
                inputs.button = Some(if action == PointerAction::RightClick {
                    MouseButton::Right
                } else {
                    MouseButton::Left
                });
            }
            report.status = GuardedStatus::Uncertain;
            let sent = mouse::run_at(
                &sim,
                &ComputerControl {
                    action: Some(action),
                    dx: *dx,
                    dy: *dy,
                    ..Default::default()
                },
                TOOL,
                Some(point),
                budget.cancelled(),
            )?;
            if action != PointerAction::Down && action != PointerAction::Move {
                inputs.button = None;
            }
            sent
        }
        SequenceStep::Key { key, .. } | SequenceStep::KeyDown { key, .. } => {
            verify_focus(element, window, frame)?;
            let key_id = if matches!(step, SequenceStep::KeyDown { .. }) {
                hold_key(key)?
            } else {
                keyboard::parse_key(key, TOOL)?
            };
            if inputs.keys.contains(&key_id) {
                return Err("the requested key is already held by this sequence".into());
            }
            let sim = inputs.sim()?;
            budget.ensure_time()?;
            inputs.keys.push(key_id.clone());
            report.status = GuardedStatus::Uncertain;
            if matches!(step, SequenceStep::KeyDown { .. }) {
                sim.keyboard()
                    .down(key_id)
                    .map_err(|error| error.to_string())?;
                format!("held {key}")
            } else {
                let sent = keyboard::run_keyboard_step(
                    &sim,
                    &keyboard::KeyboardStep {
                        key: Some(key),
                        ..Default::default()
                    },
                    TOOL,
                )?;
                inputs.keys.pop();
                sent
            }
        }
        SequenceStep::Text { text, .. } => {
            verify_focus(element, window, frame)?;
            if !inputs.keys.is_empty() {
                return Err("release the sequence's keys before typing text".into());
            }
            let send_text = keyboard::prepare_text(text)?;
            let sim = inputs.sim()?;
            budget.ensure_time()?;
            // Re-read the target after preparing the backend keymap.
            scope.verify_document_in_dialog()?;
            let window = frame.resolve()?;
            let selector = step.selector().expect("text has a selector");
            let parsed = scoped_selector(selector)?;
            let target = scoped_element(&window, &parsed, selector)?
                .ok_or("the requested keyboard target disappeared before dispatch")?;
            verify_focus(&target, &window, frame)?;
            budget.ensure_time()?;
            report.status = GuardedStatus::Uncertain;
            send_text(&sim)?;
            format!("typed {} characters", text.chars().count())
        }
        _ => unreachable!("non-input steps finish before dispatch"),
    };
    report.status = GuardedStatus::Dispatched;
    Ok(sent)
}

fn hold_key(key: &String) -> Result<Key, String> {
    keyboard::parse_hold_keys(std::slice::from_ref(key), TOOL)?
        .pop()
        .ok_or_else(|| "missing held key".into())
}

fn verify_focus(element: &Element, window: &Element, frame: &Frame) -> Result<(), String> {
    frame.check_pointer_scope(window)?;
    if element.states.focused && element.states.visible && element.states.enabled {
        Ok(())
    } else {
        Err("the requested keyboard target does not hold focus".into())
    }
}

#[derive(Default)]
struct InputLease {
    sim: Option<InputSim>,
    keys: Vec<Key>,
    button: Option<MouseButton>,
}

impl InputLease {
    fn sim(&mut self) -> Result<InputSim, String> {
        if self.sim.is_none() {
            self.sim = Some(keyboard::shared_sim()?);
        }
        Ok(self
            .sim
            .as_ref()
            .expect("initialized input simulator")
            .clone())
    }

    fn key_up(&mut self, key: Key) -> Result<(), String> {
        let index = self
            .keys
            .iter()
            .position(|held| *held == key)
            .ok_or("this sequence does not hold that key")?;
        self.sim()?
            .keyboard()
            .up(key)
            .map_err(|error| error.to_string())?;
        self.keys.remove(index);
        Ok(())
    }

    fn button_up(&mut self) -> Result<(), String> {
        let button = self
            .button
            .ok_or("this sequence does not hold a pointer button")?;
        mouse::release_button(&self.sim()?, button).map_err(|error| error.to_string())?;
        self.button = None;
        Ok(())
    }

    fn release(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        if let Some(sim) = &self.sim {
            if let Some(button) = self.button.take()
                && let Err(error) = mouse::release_button(sim, button)
            {
                mouse::remember_held_button(button);
                errors.push(format!("release pointer: {error}"));
            }
            for key in self.keys.drain(..).rev() {
                if let Err(error) = sim.keyboard().up(key.clone()) {
                    errors.push(format!("release {}: {error}", keyboard::key_name(&key)));
                    keyboard::remember_held_key(key);
                }
            }
        }
        errors
    }
}

impl Drop for InputLease {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sequence_rejects_invalid_transition_and_unowned_release_up_front() {
        for (step, problem) in [
            (json!({"kind":"leave_dialog"}), "entered dialog"),
            (json!({"kind":"pointer_up"}), "held by this sequence"),
            (
                json!({"kind":"key_up","key":"shift"}),
                "held by this sequence",
            ),
            (
                json!({"kind":"wait","selector":"button:nth(2)"}),
                "unique selector",
            ),
        ] {
            let input = serde_json::from_value(json!({
                "observed":{"observation_id":"o1","element_id":1},
                "steps":[{"kind":"act","selector":"button[name='Open']"}, step]
            }))
            .unwrap();
            let error = validate(&input).unwrap_err();
            assert!(
                error.contains("step 2") && error.contains(problem),
                "{error}"
            );
        }
    }
}
