//! Terminal-error surfacing and the review-gate stop decision.

use super::Harness;
use morpheus_tools::plan::types::{TodoList, TodoStatus};

/// WHY a report-owing turn is being resumed - the `&str` this used to be
/// invited a typo to silently select the wrong steering text, and the value
/// doubles as log wording, so a type is the only place the two can be kept
/// consistent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResumeCause {
    /// The natural-stop gate's nudge budget was exhausted and the model
    /// produced no output at all.
    EmptyStop,
    /// The textual-output repetition detector fired.
    Repetition,
    /// The loop reached a natural completion while its own todo list still
    /// shows open work (dsh-run-guard's "continue" throttle - the pending
    /// state is the observable, not the model's judgement).
    PendingTodos,
}

impl ResumeCause {
    /// The short name for the log line / guard audit.
    const fn as_str(self) -> &'static str {
        match self {
            Self::EmptyStop => "empty response",
            Self::Repetition => "repetition-detection",
            Self::PendingTodos => "pending-todos",
        }
    }
}

/// The open (pending/in-progress) items of `list`, rendered as the
/// `- [status] description` lines both consumers list under the message.
pub fn todo_rerun_open_items(list: &TodoList) -> String {
    list.items
        .iter()
        .filter(|item| matches!(item.status, TodoStatus::Pending | TodoStatus::InProgress))
        .map(|item| format!("- [{}] {}", item.status, item.description))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The exact pending-todos re-run message: the steering text the natural-stop
/// gate resumes a report-owing turn with, plus the listed open items. Shared
/// with the TUI's idle wake (`App::wake_main_agent_if_pending_todos`) so both
/// surfaces send the SAME words - the list is the record the gate trusts, and
/// two phrasings of the same instruction would drift apart.
///
/// The open items are a bookkeeping signal, NOT an unconditional order to
/// continue: the model must judge from context. Work truly finished (or the
/// user having taken over) means reconcile the list and stop; only real
/// remaining work the user still wants done warrants continuing.
pub fn todo_rerun_message(listed_open_items: Option<&str>) -> String {
    let mut message = String::from(
        "[System note: your todo list still shows open items, but that alone does \
         NOT mean you must continue - judge from the context. If the work is done, \
         or the user said they will take it from here (\"I'll adjust it myself\"), \
         mark the items done/cancelled (plan_todo_write) and end your turn. \
         Continue with the next open item ONLY if real work remains and the user \
         has not asked you to stop.]",
    );
    if let Some(listed) = listed_open_items {
        message.push_str(&format!("\n\nOpen items:\n{listed}"));
    }
    message
}

impl Harness {
    /// Emit the terminal `Error` event of an agent loop. The failure is first
    /// recorded as a DISPLAY-ONLY context item (`ContextManager::add_error`)
    /// and its snapshot travels with the event: the transcript restores the
    /// styled error line after a restart, while the model never sees a
    /// provider failure as assistant output.
    ///
    /// `checkup_verdict`: the decision model's audit of the stop, from
    /// [`Self::review_guard_stop`] - `None` for explicit stops (hook halt)
    /// and infrastructure failures (provider error, context window).
    pub(super) fn emit_terminal_error(
        &mut self,
        tx: &tokio::sync::mpsc::UnboundedSender<super::events::HarnessEvent>,
        msg: String,
        checkup_verdict: Option<String>,
    ) {
        self.context_manager.add_error(&format!("Error: {msg}"));
        let _ = tx.send(super::events::HarnessEvent::Error {
            message: msg,
            context: Some(self.context_manager.save_state()),
            checkup_verdict,
        });
    }

    /// Whether this loop owes a REPORT - the one class of turn that must
    /// never end on a stop nobody asked for.
    ///
    /// Two loops owe one:
    /// - the internal sub-agent (`as_nested`): its ONLY deliverable is the
    ///   final report text (`stop_agent_loop` is blocked for it, see
    ///   [`super::limits::SUBAGENT_BLOCKED_TOOLS`]);
    /// - the `/agents` morpheus coworker (`with_own_coworker_id`): a requester is
    ///   BLOCKED on its report, and the coworker ROLE has no `stop_agent_loop`
    ///   (stripped by role in `core::build`).
    ///
    /// The main chat loop owes no report: its stop is final, the user reads
    /// the answer and asks again. It therefore never resumes - the reason
    /// this helper is gated on the loop's ROLE rather than on the stop shape
    /// alone.
    pub(crate) fn owes_report(&self) -> bool {
        self.nested || self.own_coworker_id.is_some()
    }

    /// Continue a REPORT-OWING turn whose loop stopped without anybody
    /// asking it to - returning the steering message for the next iteration,
    /// or `None` when the stop must stand.
    ///
    /// This is the missing seam behind the field defect: a `/agents` coworker
    /// whose loop ended right after a reasoning (or on an exhausted
    /// natural-stop budget) closed the turn `incomplete`, handing its
    /// requester "the pane produced no report" for work that was one
    /// attempt away from delivering one. The loop COULD have continued - a
    /// continuation is just the history plus one steering turn, exactly what
    /// every other `continue` in the loop does - nothing but the absence of
    /// this helper made the stop final.
    ///
    /// The stop STANDS when any of these holds, and each is exact rather
    /// than heuristic:
    ///
    /// 1. The loop owes no report ([`Self::owes_report`]) - a chat turn's
    ///    stop is the user's to read.
    /// 2. The USER stopped it: `self.stop` / the shared `stop_signal`, the
    ///    SAME flags `check_stop!` reads. For a coworker `self.stop` cannot come
    ///    from the model (`stop_agent_loop` is blocked), so this is the
    ///    user's stop and nothing else - the single legitimate early end.
    /// 3. The resume budget is spent ([`super::limits::COWORKER_RESUME_BUDGET`]).
    ///    Kept per LOOP, because the inner nudges renew per ENTRY and would
    ///    otherwise make the resume unbounded.
    ///
    /// The reasoning of the cut attempt rides the steering message when there
    /// is one, the same one-shot promotion the natural-stop gate performs: the
    /// model already paid for that thinking, and re-deriving it wastes a whole
    /// attempt of a turn that is already behind.
    pub(crate) fn resume_pane_turn(
        &mut self,
        stop_signal: &std::sync::atomic::AtomicBool,
        cause: ResumeCause,
        listed_open_items: Option<String>,
    ) -> Option<String> {
        use std::sync::atomic::Ordering;
        let reason = cause.as_str();
        if !self.owes_report() {
            return None;
        }
        if self.stop || stop_signal.load(Ordering::Relaxed) {
            log::debug!(
                target: "laya",
                "pane resume declined: the USER stopped this turn ({reason}) - the stop stands"
            );
            return None;
        }
        if self.coworker_resumes_left == 0 {
            return None;
        }
        self.coworker_resumes_left -= 1;

        // The note must describe what ACTUALLY happened, or it steers the
        // model wrong: an empty-stop resume follows a stream that produced
        // nothing, while a repetition resume follows one that produced text
        // and then repeated itself verbatim. Naming the wrong cause invites
        // the model to "continue" work it never stopped doing.
        let mut steering = match cause {
            ResumeCause::Repetition => {
                "[harness:loop-guard:repetition] [Harness note: your last few attempts \
                 repeated the same text verbatim instead of advancing, so the harness is \
                 giving you one more turn rather than ending this one. Your context is \
                 intact. Do NOT restate the same message: take the next concrete step and \
                 end with your final report.]"
                    .to_string()
            }
            ResumeCause::EmptyStop => {
                "[harness:loop-guard:empty-stop] [Harness note: your previous attempt \
                 ended with no output at all before you delivered the report this turn \
                 exists to produce. Your context is intact - nothing was lost. Continue \
                 from exactly where you were cut and finish the task, ending with your \
                 final report.]"
                    .to_string()
            }
            ResumeCause::PendingTodos => todo_rerun_message(listed_open_items.as_deref()),
        };
        if cause == ResumeCause::PendingTodos {
            // A report-owing turn may reconcile its todo list, but it may
            // NOT end without delivering: the requester is blocked on the
            // report, and "the work is done" without one reads as
            // incomplete. The wake surface (the TUI's main-agent idle
            // wake) has no such obligation - the conditional core above
            // is shared, this suffix is the pane-side contract.
            steering.push_str(
                "\n\n[This turn owes your requester a final report: reconcile \
                 the list if you must, but do NOT end without delivering the \
                 report.]",
            );
        }
        let reasoning = std::mem::take(&mut self.attempt_reasoning);
        if !reasoning.trim().is_empty() {
            #[cfg(test)]
            self.promoted_reasoning_log.push(reasoning.clone());
            steering.push_str(&format!(
                "\n\n<your-previous-reasoning>\n{reasoning}\n</your-previous-reasoning>"
            ));
        }
        log::warn!(
            target: "laya",
            "pane resume ({reason}): this turn owes a report and NOBODY asked it to \
             stop (no user stop, no `stop_agent_loop` for a coworker) - re-sending the \
             context instead of closing `incomplete` ({} resumes left)",
            self.coworker_resumes_left
        );
        Some(steering)
    }

    /// Audit a heuristic guard stop (MAX_TOOL_RETRIES, MAX_ITERATIONS, loop
    /// detection) with the decision model. The stop itself always stands -
    /// the guards are cost/safety nets - but the verdict is recorded on the
    /// terminal event and toasted when the model disagrees, so an improper
    /// stop is never silent. Returns `None` when no checkup is attached.
    ///
    /// The review runs over the most recent assistant text in the context
    /// manager (the last thing the model said before the guard fired).
    pub(super) async fn review_guard_stop(&self, guard: &str) -> Option<String> {
        let checkup = self.checkup.as_ref()?;
        let last_text = self
            .context_manager
            .last_assistant_text()
            .unwrap_or_default();
        let verdict =
            super::checkup::review_async(checkup, last_text, self.stop_signal.clone()).await?;
        use super::checkup::TerminationDecision;
        let label = match verdict.decision {
            TerminationDecision::Terminated => "terminated",
            TerminationDecision::NotTerminated => "not-terminated",
        };
        let summary = format!(
            "termination checkup @ {guard}: {label} (confidence {:.2})",
            verdict.confidence
        );
        // A guard firing while the model believes the task is NOT done is a
        // suspicious stop - surface it instead of only recording it.
        if verdict.decision == TerminationDecision::NotTerminated {
            log::warn!(target: "laya", "{summary}");
            log::warn!("{summary}");
        } else {
            log::debug!(target: "laya", "{summary}");
            log::debug!("{summary}");
        }
        Some(summary)
    }
}
