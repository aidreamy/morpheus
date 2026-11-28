//! Bounded recovery for an observed semantic step.

use std::{
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use xa11y::{Element, EventKind, Locator, Role, Selector, SelectorGroup, Subscription};
use xa11y_core::selector::matches_simple;

use super::{
    observation::{BoundTarget, Frame, Observations},
    snapshot::{DEFAULT_TIMEOUT_MS, recovery_snapshot},
    touch,
    types::{
        ActAction, ActGuard, ComputerAct, GuardedStatus, GuardedStep, ObservedElement,
        ReopenAction, SnapshotOutput, UiCondition,
    },
};

pub(super) const MAX_GUARDED_TIMEOUT_MS: u64 = 10_000;
const POLL_INTERVAL: Duration = Duration::from_millis(60);
const TOOL: &str = "computer_act";

pub(super) fn validate(step: &ComputerAct, guard: &ActGuard) -> Result<(), String> {
    let target = step
        .observed
        .as_ref()
        .ok_or("guard requires an observed element")?;
    if !matches!(step.timeout_ms, None | Some(1..=MAX_GUARDED_TIMEOUT_MS)) {
        return Err(format!(
            "guarded timeout_ms must be between 1 and {MAX_GUARDED_TIMEOUT_MS}"
        ));
    }
    if let Some(reopen) = &guard.reopen
        && (reopen.element_id == 0 || reopen.element_id == target.element_id)
    {
        return Err("reopen requires a distinct element ID from the same observation".into());
    }
    if guard.expect.len() > 4 {
        return Err("expect allows up to four alternative outcomes".into());
    }
    for condition in guard.precondition.iter().chain(&guard.expect) {
        if condition.state.is_some() && condition.value.is_some() {
            return Err("a guard condition accepts either state or value".into());
        }
        if condition
            .scope
            .as_ref()
            .is_some_and(|scope| scope.element_id == 0 || scope.observation_id.trim().is_empty())
        {
            return Err(
                "a guard condition's scope requires an observation ID and positive element ID"
                    .into(),
            );
        }
        scoped_selector(&condition.selector)?;
    }
    Ok(())
}

pub(super) fn scoped_selector(selector: &str) -> Result<Selector, String> {
    let mut group = SelectorGroup::parse(selector.trim())
        .map_err(|error| format!("invalid scoped selector: {error}"))?;
    if group.clauses.len() != 1
        || group.clauses[0]
            .segments
            .iter()
            .any(|segment| segment.simple.nth.is_some())
    {
        return Err(
            "scoped conditions require a unique selector without alternatives or nth".into(),
        );
    }
    Ok(group.clauses.remove(0))
}

pub(super) fn scoped_element(
    window: &Element,
    selector: &Selector,
    source: &str,
) -> Result<Option<Element>, String> {
    ScopedLocator::new(selector, source).find(window)
}

pub(super) struct ScopedLocator<'a> {
    selector: &'a Selector,
    source: &'a str,
    cached: Option<(u64, Locator)>,
}

impl<'a> ScopedLocator<'a> {
    pub(super) fn new(selector: &'a Selector, source: &'a str) -> Self {
        Self {
            selector,
            source,
            cached: None,
        }
    }

    pub(super) fn find(&mut self, window: &Element) -> Result<Option<Element>, String> {
        let handle = window.data().handle;
        if self
            .cached
            .as_ref()
            .is_none_or(|(previous, _)| *previous != handle)
        {
            self.cached = Some((
                handle,
                Locator::new(
                    window.provider().clone(),
                    Some(window.data().clone()),
                    self.source.trim(),
                ),
            ));
        }
        let (_, locator) = self.cached.as_ref().expect("a scoped locator was prepared");
        let mut matches = locator
            .elements()
            .map_err(|error| format!("resolve scoped selector: {error}"))?;
        if let [root] = self.selector.segments.as_slice()
            && matches_simple(window.data(), &root.simple)
        {
            matches.push(window.clone());
        }
        if matches.len() > 1 {
            return Err(format!(
                "scoped selector {:?} matched {} elements",
                self.source,
                matches.len()
            ));
        }
        Ok(matches.pop())
    }
}

pub(super) fn run(
    cancelled: &AtomicBool,
    store: Option<&Observations>,
    step: &ComputerAct,
    target: &ObservedElement,
    guard: &ActGuard,
    index: usize,
) -> (Option<String>, GuardedStep) {
    let mut report = GuardedStep {
        step: index,
        status: GuardedStatus::NotDispatched,
        reopen_attempted: false,
        detail: None,
        snapshot: None,
    };
    let Some(store) = store else {
        report.detail = Some("guarded actions require a Computer session".into());
        return (None, report);
    };
    let bound = match store.bound(target) {
        Ok(bound) => bound,
        Err(error) => {
            report.detail = Some(error);
            return (None, report);
        }
    };
    let mut sent = None;
    let budget = Budget::new(step.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS), cancelled);
    if let Err(error) = execute(
        budget,
        store,
        step,
        target,
        guard,
        &bound,
        &mut sent,
        &mut report,
    ) {
        report.detail = Some(match report.detail.take() {
            Some(preceding) => format!("{preceding}. {error}"),
            None => error,
        });
        if super::execution::ensure_running(cancelled).is_err() {
            return (sent, report);
        }
        report.snapshot = fresh_subtree(store, &bound).or_else(|| {
            guard
                .expect
                .iter()
                .chain(&guard.precondition)
                .filter_map(|condition| condition.scope.as_ref())
                .filter_map(|scope| store.bound(scope).ok())
                .filter(|scope| scope.frame().scope() == bound.frame().scope())
                .find_map(|scope| fresh_subtree(store, &scope))
        });
    }
    (sent, report)
}

fn fresh_subtree(store: &Observations, target: &BoundTarget) -> Option<SnapshotOutput> {
    let window = target.frame().refresh()?;
    let root = target.subtree(&window);
    recovery_snapshot(store, target.frame(), &window, &root).ok()
}

fn execute(
    mut budget: Budget<'_>,
    store: &Observations,
    step: &ComputerAct,
    target: &ObservedElement,
    guard: &ActGuard,
    bound: &BoundTarget,
    sent: &mut Option<String>,
    report: &mut GuardedStep,
) -> Result<(), String> {
    let expectations = guard
        .expect
        .iter()
        .map(|condition| Check::new(condition, store, bound))
        .collect::<Result<Vec<_>, _>>()?;
    let precondition = guard
        .precondition
        .as_ref()
        .map(|condition| Check::new(condition, store, bound))
        .transpose()?;
    let opener = guard
        .reopen
        .as_ref()
        .map(|reopen| {
            let opener = store.bound(&ObservedElement {
                observation_id: target.observation_id.clone(),
                element_id: reopen.element_id,
            })?;
            if !Arc::ptr_eq(opener.frame(), bound.frame()) {
                return Err("reopen must stay in the primary target's observed window".into());
            }
            Ok::<_, String>((opener, reopen.action))
        })
        .transpose()?;

    // Subscribe before either input. Events wake a read of the scoped tree.
    if opener.is_some() || !expectations.is_empty() {
        budget.events = bound.frame().subscribe();
    }
    budget.ensure_time()?;
    let window = bound.frame().resolve_optional()?;
    check_precondition(precondition.as_ref())?;
    if let Some(met) = met_outcome(&expectations, false)? {
        report.status = GuardedStatus::AlreadySatisfied;
        report.detail = Some(format!("outcome already satisfied by {met:?}"));
        return Ok(());
    }
    let mut window =
        window.ok_or("the observed window or surface changed. Take a fresh observation.")?;
    let mut element = target_in_window(bound, &window)?;
    if recoverable(element.as_ref(), step)
        && let Some((opener, action)) = opener.as_ref()
    {
        window = bound.frame().resolve()?;
        check_precondition(precondition.as_ref())?;
        // A menu can reappear between the first read and setup of the
        // subscription. Recheck before toggling or pressing its opener.
        element = target_in_window(bound, &window)?;
        if recoverable(element.as_ref(), step) {
            let opener = opener.find(&window)?.ok_or_else(|| opener.missing())?;
            let action = navigation_action(*action, &opener)?;
            budget.ensure_time()?;
            report.reopen_attempted = true;
            touch::run_observed(
                &ComputerAct {
                    action: Some(action),
                    ..Default::default()
                },
                &opener,
                TOOL,
            )
            .map_err(|error| format!("reopen was attempted, then the provider reported {error}"))?;
            window = bound.frame().resolve()?;
            check_precondition(precondition.as_ref())?;
            element = target_in_window(bound, &window)?;
        }
    }

    // Poll a narrowly anchored subtree first. Full window resolution is
    // used on a miss to distinguish absence from an unexpected relocation.
    let element = loop {
        if !recoverable(element.as_ref(), step) {
            break element.ok_or_else(|| bound.missing())?;
        }
        budget.pause().map_err(|error| {
            let pending = if element.is_some() {
                "The observed target remained hidden.".to_string()
            } else {
                bound.missing()
            };
            format!("{error} {pending}")
        })?;
        window = bound.frame().resolve()?;
        check_precondition(precondition.as_ref())?;
        element = target_in_window(bound, &window)?;
    };

    check_precondition(precondition.as_ref())?;
    if let Some(met) = met_outcome(&expectations, false)? {
        report.status = GuardedStatus::AlreadySatisfied;
        report.detail = Some(format!("outcome already satisfied by {met:?}"));
        return Ok(());
    }
    if !touch::usable(
        &element,
        step.action.unwrap_or_default(),
        step.value.as_deref(),
    ) {
        return Err("the observed element is hidden or disabled".into());
    }
    budget.ensure_time()?;
    // A provider error can arrive after the action took effect.
    report.status = GuardedStatus::Uncertain;
    let dispatch = touch::run_observed(step, &element, TOOL);
    match dispatch {
        Ok(dispatched) => {
            *sent = Some(dispatched);
            if expectations.is_empty() {
                report.status = GuardedStatus::Dispatched;
                return Ok(());
            }
        }
        Err(error) if expectations.is_empty() => {
            return Err(format!(
                "dispatch was attempted and its effect is uncertain: {error}"
            ));
        }
        Err(error) => {
            report.detail = Some(format!(
                "provider returned {error} after dispatch was attempted"
            ));
        }
    }

    loop {
        if let Some(met) = met_outcome(&expectations, true)? {
            report.status = GuardedStatus::Confirmed;
            report.detail = Some(format!("confirmed by {met:?}"));
            return Ok(());
        }
        budget.pause().map_err(|error| {
            if super::execution::ensure_running(budget.cancelled).is_err() {
                return error;
            }
            let outcomes = expectations.iter().map(|check| check.condition.selector.as_str())
                .collect::<Vec<_>>().join(", ");
            format!("no expected outcome was verified before the deadline ({outcomes}). The action may have taken effect. Inspect the result before repeating it.")
        })?;
    }
}

fn target_in_window(bound: &BoundTarget, window: &Element) -> Result<Option<Element>, String> {
    match bound.find_in_subtree(window)? {
        Some(element) => Ok(Some(element)),
        None => bound.find(window),
    }
}

fn recoverable(element: Option<&Element>, step: &ComputerAct) -> bool {
    element.is_none_or(|element| {
        !element.states.visible
            && element.states.enabled
            && !touch::usable(
                element,
                step.action.unwrap_or_default(),
                step.value.as_deref(),
            )
    })
}

pub(super) fn navigation_action(
    action: ReopenAction,
    element: &Element,
) -> Result<ActAction, String> {
    match action {
        ReopenAction::Press if matches!(element.role, Role::Button | Role::MenuItem) => {
            Ok(ActAction::Press)
        }
        ReopenAction::Press => Err("reopen press requires an observed menu item or button".into()),
        ReopenAction::Expand => Ok(ActAction::Expand),
        ReopenAction::ShowMenu => Ok(ActAction::ShowMenu),
    }
}

struct Check<'a> {
    condition: &'a UiCondition,
    frame: Arc<Frame>,
    selector: Selector,
}

impl<'a> Check<'a> {
    fn new(
        condition: &'a UiCondition,
        store: &Observations,
        target: &BoundTarget,
    ) -> Result<Self, String> {
        let frame = match &condition.scope {
            Some(reference) => store.bound(reference)?.frame().clone(),
            None => target.frame().clone(),
        };
        if frame.scope() != target.frame().scope() {
            return Err("guard conditions must stay in the observed app or shell surface".into());
        }
        let selector = scoped_selector(&condition.selector)?;
        Ok(Self {
            condition,
            frame,
            selector,
        })
    }

    fn evaluate(&self, window: Option<&Element>) -> Result<(bool, Option<Element>), String> {
        let Some(window) = window else {
            if !self.frame.can_disappear() {
                return Err(
                    "the observed window or surface changed. Take a fresh observation.".into(),
                );
            }
            return Ok((
                self.condition.value.is_none()
                    && super::wait::wait_state(self.condition.state.unwrap_or_default())
                        .is_absence_state(),
                None,
            ));
        };
        let element = scoped_element(window, &self.selector, &self.condition.selector)?;
        let met = super::wait::condition_met(
            element.as_ref(),
            self.condition.state,
            self.condition.value.as_deref(),
        );
        Ok((met, element))
    }
}

fn check_precondition(precondition: Option<&Check<'_>>) -> Result<(), String> {
    if let Some(check) = precondition {
        let window = check
            .frame
            .read()?
            .ok_or("the precondition's observed window disappeared")?;
        check.frame.check_context(&window, &[])?;
        if !check.evaluate(Some(&window))?.0 {
            return Err(format!(
                "precondition failed for {:?}",
                check.condition.selector
            ));
        }
    }
    Ok(())
}

struct OutcomeWindow<'a> {
    frame: &'a Arc<Frame>,
    window: Option<Element>,
    expected_changes: Vec<Element>,
}

fn met_outcome<'a>(checks: &[Check<'a>], after_dispatch: bool) -> Result<Option<&'a str>, String> {
    let mut windows: Vec<OutcomeWindow<'_>> = Vec::new();
    let mut met = None;
    for check in checks {
        let index = match windows
            .iter()
            .position(|entry| Arc::ptr_eq(entry.frame, &check.frame))
        {
            Some(index) => index,
            None => {
                windows.push(OutcomeWindow {
                    frame: &check.frame,
                    window: check.frame.read()?,
                    expected_changes: Vec::new(),
                });
                windows.len() - 1
            }
        };
        let entry = &mut windows[index];
        let (satisfied, element) = check.evaluate(entry.window.as_ref())?;
        if satisfied {
            met.get_or_insert(check.condition.selector.as_str());
            if after_dispatch {
                entry.expected_changes.extend(element);
            }
        }
    }
    for entry in windows {
        if let Some(window) = entry.window {
            entry
                .frame
                .check_context(&window, &entry.expected_changes)?;
        }
    }
    Ok(met)
}

pub(super) struct Budget<'a> {
    cancelled: &'a AtomicBool,
    started: Instant,
    timeout: Duration,
    pub(super) events: Option<Subscription>,
}

impl<'a> Budget<'a> {
    pub(super) fn new(timeout_ms: u64, cancelled: &'a AtomicBool) -> Self {
        Self {
            cancelled,
            started: Instant::now(),
            timeout: Duration::from_millis(timeout_ms),
            events: None,
        }
    }

    pub(super) fn deadline(&self) -> Instant {
        self.started + self.timeout
    }

    fn remaining(&self) -> Duration {
        self.timeout.saturating_sub(self.started.elapsed())
    }

    pub(super) fn cancelled(&self) -> &AtomicBool {
        self.cancelled
    }

    pub(super) fn running(&self) -> bool {
        super::execution::ensure_running(self.cancelled).is_ok()
    }

    pub(super) fn ensure_time(&self) -> Result<(), String> {
        super::execution::ensure_running(self.cancelled)?;
        if self.remaining().is_zero() {
            Err("the desktop operation reached its deadline.".into())
        } else {
            Ok(())
        }
    }

    pub(super) fn pause(&self) -> Result<(), String> {
        self.ensure_time()?;
        let interval = self.remaining().min(POLL_INTERVAL);
        let start = Instant::now();
        if self.events.as_ref().is_some_and(|events| {
            events
                .wait_for(
                    |event| {
                        matches!(
                            event.kind,
                            EventKind::StructureChanged
                                | EventKind::StateChanged { .. }
                                | EventKind::NameChanged
                                | EventKind::ValueChanged
                                | EventKind::FocusChanged
                                | EventKind::SelectionChanged
                                | EventKind::WindowOpened
                                | EventKind::WindowClosed
                                | EventKind::MenuOpened
                                | EventKind::MenuClosed
                        )
                    },
                    interval,
                )
                .is_ok()
        }) {
            return self.ensure_time();
        }
        std::thread::sleep(interval.saturating_sub(start.elapsed()));
        self.ensure_time()
    }
}

#[cfg(test)]
mod tests {
    use crate::computer::act::{ACT_CHAIN_MAX_DEPTH, validate_chain};

    #[test]
    fn hidden_element_can_be_scrolled_into_view() {
        use super::{ActAction, ComputerAct, recoverable};
        use std::time::Duration;
        use xa11y::App;

        let app =
            App::by_name_with(xa11y::mock::build_provider(), "TestApp", Duration::ZERO).unwrap();
        let locator = app.locator("window");
        locator.minimize().unwrap();
        let hidden = locator.element().unwrap();
        assert!(!hidden.states.visible);
        assert!(recoverable(Some(&hidden), &ComputerAct::default()));
        assert!(!recoverable(
            Some(&hidden),
            &ComputerAct {
                action: Some(ActAction::ScrollIntoView),
                ..Default::default()
            }
        ));
    }

    #[test]
    fn guard_validation_rejects_invalid_conditions_before_the_chain_runs() {
        for (guard, error) in [
            (
                serde_json::json!({ "expect": [{ "selector": "button:nth(2)" }] }),
                "unique selector",
            ),
            (
                serde_json::json!({ "precondition": { "selector": "button", "state": "visible", "value": "" } }),
                "either state or value",
            ),
            (
                serde_json::json!({ "reopen": { "element_id": 2, "action": "press" } }),
                "distinct element ID",
            ),
        ] {
            let step = serde_json::from_value(serde_json::json!({
                "wait": 1,
                "then": {
                    "observed": { "observation_id": "o1", "element_id": 2 },
                    "guard": guard
                }
            }))
            .unwrap();
            assert!(
                validate_chain(&step, ACT_CHAIN_MAX_DEPTH)
                    .unwrap_err()
                    .contains(error)
            );
        }
    }

    #[test]
    fn guard_requires_observation_and_a_bounded_timeout() {
        let legacy = serde_json::from_value(serde_json::json!({
            "name": "Editor",
            "selector": "button",
            "guard": {}
        }))
        .unwrap();
        assert!(
            validate_chain(&legacy, ACT_CHAIN_MAX_DEPTH)
                .unwrap_err()
                .contains("observed element")
        );

        let no_budget = serde_json::from_value(serde_json::json!({
            "observed": { "observation_id": "o1", "element_id": 2 },
            "timeout_ms": 0,
            "guard": {}
        }))
        .unwrap();
        assert!(
            validate_chain(&no_budget, ACT_CHAIN_MAX_DEPTH)
                .unwrap_err()
                .contains("timeout_ms")
        );
    }
}
