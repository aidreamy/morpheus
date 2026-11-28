//! Opt-in local timing of desktop tool turns.
//!
//! Set `MORPHEUS_COMPUTER_TIMING=1` and filter the local Morpheus log by
//! `morpheus::harness::computer_timing`. Model totals cover the main loop's
//! request and stream attempts. Observation age is measured from the last
//! successful snapshot or screenshot in the turn.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

const LOG_TARGET: &str = "morpheus::harness::computer_timing";
static NEXT_TURN: AtomicU64 = AtomicU64::new(1);

pub(super) struct ComputerTiming {
    turn: u64,
    started: Instant,
    model_rounds: u64,
    model_time: Duration,
    calls: u64,
    approval_time: Duration,
    dispatch_time: Duration,
    last_observation: Option<Instant>,
}

impl ComputerTiming {
    pub(super) fn enabled() -> Option<Self> {
        (std::env::var_os("MORPHEUS_COMPUTER_TIMING").as_deref() == Some("1".as_ref()))
            .then(|| Self::new(Instant::now()))
    }

    fn new(started: Instant) -> Self {
        Self {
            turn: NEXT_TURN.fetch_add(1, Ordering::Relaxed),
            started,
            model_rounds: 0,
            model_time: Duration::ZERO,
            calls: 0,
            approval_time: Duration::ZERO,
            dispatch_time: Duration::ZERO,
            last_observation: None,
        }
    }

    pub(super) fn model_finished(&mut self, duration: Duration) {
        self.model_rounds += 1;
        self.model_time += duration;
    }

    pub(super) fn call(&mut self, name: &str) -> Option<ComputerCall<'_>> {
        // Use only built-in names. Never put tool arguments, replies, app
        // titles, or other content into these measurement records.
        let name = match name {
            "computer_apps" => "computer_apps",
            "computer_snapshot" => "computer_snapshot",
            "computer_screenshot" => "computer_screenshot",
            "computer_wait" => "computer_wait",
            "computer_act" => "computer_act",
            "computer_control" => "computer_control",
            "computer_sequence" => "computer_sequence",
            "computer_routine" => "computer_routine",
            "computer_routine_list" => "computer_routine_list",
            "computer_windows" => "computer_windows",
            _ => return None,
        };
        self.calls += 1;
        Some(ComputerCall {
            timing: self,
            name,
            approval_time: None,
            started: None,
            dispatch_time: None,
            since_last_observation: None,
            outcome: "not_dispatched",
        })
    }
}

impl Drop for ComputerTiming {
    fn drop(&mut self) {
        if self.calls > 0 {
            log::info!(target: LOG_TARGET, "{}", json!({
                "event": "turn",
                "pid": std::process::id(),
                "turn": self.turn,
                "tool_calls": self.calls,
                "model_rounds": self.model_rounds,
                "model_us": self.model_time.as_micros(),
                "approval_us": self.approval_time.as_micros(),
                "dispatch_us": self.dispatch_time.as_micros(),
                "elapsed_us": self.started.elapsed().as_micros(),
            }));
        }
    }
}

pub(super) struct ComputerCall<'a> {
    timing: &'a mut ComputerTiming,
    name: &'static str,
    approval_time: Option<Duration>,
    started: Option<Instant>,
    dispatch_time: Option<Duration>,
    since_last_observation: Option<Duration>,
    outcome: &'static str,
}

impl ComputerCall<'_> {
    pub(super) fn approval_finished(&mut self, duration: Duration) {
        self.approval_time = Some(duration);
        self.timing.approval_time += duration;
    }

    pub(super) fn dispatch_started(&mut self, now: Instant) {
        self.started = Some(now);
        if matches!(
            self.name,
            "computer_act" | "computer_control" | "computer_sequence"
        ) {
            self.since_last_observation = self
                .timing
                .last_observation
                .map(|observation| now.duration_since(observation));
        }
    }

    pub(super) fn dispatch_succeeded(&mut self, now: Instant, output: &str) {
        self.dispatch_finished(now, successful_outcome(self.name, output));
    }

    pub(super) fn dispatch_finished(&mut self, now: Instant, outcome: &'static str) {
        self.outcome = outcome;
        if let Some(started) = self.started {
            let duration = now.duration_since(started);
            self.dispatch_time = Some(duration);
            self.timing.dispatch_time += duration;
        }
        if outcome == "ok" && matches!(self.name, "computer_snapshot" | "computer_screenshot") {
            self.timing.last_observation = Some(now);
        }
    }

    fn record(&self) -> Value {
        json!({
            "event": "call",
            "pid": std::process::id(),
            "turn": self.timing.turn,
            "call": self.timing.calls,
            "tool": self.name,
            "outcome": self.outcome,
            "model_rounds": self.timing.model_rounds,
            "approval_us": self.approval_time.map(|time| time.as_micros()),
            "dispatch_us": self.dispatch_time.map(|time| time.as_micros()),
            "since_last_observation_us": self.since_last_observation.map(|time| time.as_micros()),
        })
    }
}

fn successful_outcome(name: &str, output: &str) -> &'static str {
    match name {
        "computer_act" | "computer_sequence"
            if serde_json::from_str::<Value>(output)
                .is_ok_and(|result| result["stopped_at"].as_u64().is_some()) =>
        {
            "stopped"
        }
        "computer_routine" => match serde_json::from_str::<Value>(output) {
            Ok(result) if result["sequence"]["stopped_at"].is_u64() => "stopped",
            Ok(result) if result["catalog_error"].is_string() => "catalog_error",
            Ok(result) if result["already_satisfied"] == true => "already_satisfied",
            _ => "ok",
        },
        "computer_control"
            if serde_json::from_str::<Value>(output)
                .is_ok_and(|result| result["rejected"].is_string()) =>
        {
            "rejected"
        }
        _ => "ok",
    }
}

impl Drop for ComputerCall<'_> {
    fn drop(&mut self) {
        log::info!(target: LOG_TARGET, "{}", self.record());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_stops_are_visible_in_computer_timing() {
        let start = Instant::now();
        let mut timing = ComputerTiming::new(start);
        for (tool, output, outcome) in [
            ("computer_act", r#"{"sent":"","stopped_at":1}"#, "stopped"),
            (
                "computer_control",
                r#"{"sent":"","rejected":"stale point"}"#,
                "rejected",
            ),
            ("computer_act", r#"{"sent":"press Save"}"#, "ok"),
        ] {
            let mut call = timing.call(tool).unwrap();
            call.dispatch_started(start);
            call.dispatch_succeeded(start, output);
            assert_eq!(call.record()["outcome"], outcome);
        }
    }

    #[test]
    fn computer_timing_separates_observation_age_approval_and_dispatch() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut timing = ComputerTiming::new(start);
        assert!(timing.call("bash_run").is_none());
        timing.model_finished(Duration::from_millis(10));

        {
            let mut snapshot = timing.call("computer_snapshot").unwrap();
            snapshot.dispatch_started(at(10));
            snapshot.dispatch_finished(at(14), "ok");
            assert_eq!(snapshot.record()["since_last_observation_us"], Value::Null);
        }
        timing.model_finished(Duration::from_millis(20));

        {
            let mut act = timing.call("computer_act").unwrap();
            act.approval_finished(Duration::from_millis(8));
            act.dispatch_started(at(42));
            act.dispatch_finished(at(45), "error");
            let event = act.record();
            assert_eq!(event["since_last_observation_us"], 28_000);
            assert_eq!(event["approval_us"], 8_000);
            assert_eq!(event["dispatch_us"], 3_000);
            assert_eq!(event["model_rounds"], 2);
            assert_eq!(event["outcome"], "error");
        }
        assert_eq!(timing.model_time, Duration::from_millis(30));
        assert_eq!(timing.approval_time, Duration::from_millis(8));
        assert_eq!(timing.dispatch_time, Duration::from_millis(7));
    }

    #[test]
    fn computer_timing_reports_approval_without_dispatch() {
        let mut timing = ComputerTiming::new(Instant::now());
        let mut denied = timing.call("computer_control").unwrap();
        denied.approval_finished(Duration::from_millis(20));
        let event = denied.record();
        assert_eq!(event["outcome"], "not_dispatched");
        assert_eq!(event["approval_us"], 20_000);
        assert_eq!(event["dispatch_us"], Value::Null);
    }
}
