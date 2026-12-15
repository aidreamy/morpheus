//! Loop detection: interaction signatures, repetition windows and history
//! bookkeeping shared by the agent-loop iteration.

use std::collections::VecDeque;

pub(super) const INTERRUPTED_TOOL_RESULT: &str =
    "The tool call was interrupted by the user before it produced a result.";

use super::{
    Harness,
    limits::{
        LOOP_DETECTION_MAX_REPEATS, LOOP_DETECTION_WINDOW_SIZE, REPETITION_MAX_IDENTICAL,
        REPETITION_MIN_TEXT_LEN,
    },
};

/// What the textual-output repetition detector decided for this iteration.
///
/// Three outcomes, not two: besides "nothing to do" and "stop the loop", a
/// turn that OWES A REPORT gets a RESUME - the detector noticed the model
/// stuck, but nobody asked the turn to stop (a pane cannot: `stop_agent_loop`
/// is blocked for it), so handing its requester `incomplete` would discard
/// work one attempt short of the report. A two-valued `bool` could not carry
/// the steering message the resume needs, which is why this is a type.
pub(super) enum RepetitionVerdict {
    /// Below the threshold, below the minimum length, or the streak reset:
    /// the iteration proceeds normally.
    Clear,
    /// The detector fired on a report-owing turn and the resume was granted.
    /// Carries the steering message for the next request.
    Resume(String),
    /// The detector fired and the stop STANDS (a chat turn, a user stop, or
    /// the resume budget spent). The terminal `Done` was already emitted.
    Stopped,
}

/// What the tool-interaction loop detector decided for this iteration - the
/// three-outcome shape of [`RepetitionVerdict`], for the detector the
/// repetition one mirrors (see `check_loop_detection`): a report-owing
/// turn's FIRST firing becomes a bounded recovery instead of a stop.
pub(super) enum LoopGuardVerdict {
    /// Below the threshold or the window not yet full: proceed normally.
    Clear,
    /// The detector granted one recovery attempt.
    Recovery(String),
    /// The detector stopped the loop. The terminal `Done` was already emitted.
    Stopped,
}

/// Counts consecutive iterations whose only tool interaction is the same
/// plan call. Compare arguments to detect rewrites even when results differ.
#[derive(Default)]
pub(super) struct PlanWriteStreak {
    signature: Option<String>,
    count: usize,
}

impl PlanWriteStreak {
    pub(super) fn observe(&mut self, interactions: &[String]) -> usize {
        let signature = match interactions {
            [interaction] => {
                let mut parts = interaction.splitn(3, '\u{0}');
                let name = parts.next().unwrap_or_default();
                let args = parts.next().unwrap_or_default();
                name.starts_with("plan_")
                    .then(|| format!("{name}\u{0}{args}"))
            }
            _ => None,
        };
        if signature.is_some() && signature == self.signature {
            self.count += 1;
        } else {
            self.signature = signature;
            self.count = usize::from(self.signature.is_some());
        }
        self.count
    }
}

impl Harness {
    /// Hash one iteration's tool interactions (name, arguments, result - in
    /// dispatch order) into a stable signature for loop detection, mirroring
    /// crush's `getToolInteractionSignature`. Two iterations whose tool calls
    /// and results are byte-identical hash equal, so a model stuck repeating
    /// the exact same failing action is detected (see
    /// [`LOOP_DETECTION_WINDOW_SIZE`]/[`LOOP_DETECTION_MAX_REPEATS`]).
    ///
    /// FNV-1a 64-bit - deterministic within a run, no external deps.
    fn tool_interaction_signature(interactions: &[String]) -> String {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for part in interactions {
            for b in part.as_bytes() {
                hash ^= u64::from(*b);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            // Separator so "a" + "b" and "ab" cannot collide.
            hash ^= 0xff;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("{hash:016x}")
    }

    /// Crush-style loop detection over the current tool interactions.
    ///
    /// Pushes the current interaction signature into `loop_window` and, when
    /// the same signature shows up more than [`LOOP_DETECTION_MAX_REPEATS`]
    /// times within a full [`LOOP_DETECTION_WINDOW_SIZE`] window, gives
    /// the model one opportunity to change course before ending the turn.
    ///
    /// Called BOTH mid-iteration (the guardrail/hook denial arms, whose
    /// `continue` skips the end-of-iteration checks - without this a stuck
    /// model re-issuing an identical denied call burned the whole
    /// [`MAX_TOOL_RETRIES`] budget on one mistake, observed in the field)
    /// and once at the end of each iteration. A denied call pushes twice
    /// per iteration (deny arm + end-of-iteration), so repeated denials
    /// fill the window in half the iterations - detection still lands
    /// safely inside the retry budget.
    pub(super) async fn check_loop_detection(
        &mut self,
        tool_interactions: &[String],
        loop_window: &mut VecDeque<String>,
        stop_signal: &std::sync::atomic::AtomicBool,
        tx: &tokio::sync::mpsc::UnboundedSender<super::events::HarnessEvent>,
    ) -> LoopGuardVerdict {
        use std::sync::atomic::Ordering;
        if tool_interactions.is_empty() {
            return LoopGuardVerdict::Clear;
        }
        let sig = Self::tool_interaction_signature(tool_interactions);
        loop_window.push_back(sig.clone());
        if loop_window.len() > LOOP_DETECTION_WINDOW_SIZE {
            loop_window.pop_front();
        }
        let repeats = loop_window.iter().filter(|s| **s == sig).count();
        if loop_window.len() == LOOP_DETECTION_WINDOW_SIZE && repeats > LOOP_DETECTION_MAX_REPEATS {
            // A mid-dispatch recovery could strand sibling calls in the
            // history. Only continue once the entire batch has results.
            let owes_report = self.owes_report();
            if self.tool_loop_recovery_left
                && (!owes_report || self.coworker_resumes_left > 0)
                && !self.has_pending_tools()
                && !self.stop
                && !stop_signal.load(Ordering::Relaxed)
            {
                self.tool_loop_recovery_left = false;
                if owes_report {
                    self.coworker_resumes_left -= 1;
                }
                let _ = tx.send(super::events::HarnessEvent::Toast {
                    message: "Loop guard: repeated identical tool calls detected - \
                              one recovery attempt granted before the loop stops."
                        .to_string(),
                    variant: super::events::ToastVariant::Info,
                });
                log::warn!(target: "laya", "loop-detection: steering after identical tool results");
                return LoopGuardVerdict::Recovery(
                    super::limits::TOOL_LOOP_RECOVERY_PROMPT.to_owned(),
                );
            }
            // Heuristic guard: the stop stands, but the decision model
            // audits it so an improper stop is never silent.
            let verdict = self.review_guard_stop("loop-detection").await;
            self.context_manager.close_loop();
            let _ = tx.send(super::events::HarnessEvent::Toast {
                message: "Agent stopped: repeated identical tool calls \
                          detected (the model appears stuck in a loop)."
                    .to_string(),
                variant: super::events::ToastVariant::Info,
            });
            let _ = tx.send(self.lsp_snapshot_event());
            let _ = tx.send(super::events::HarnessEvent::Done {
                context: self.context_manager.save_state(),
                checkup_verdict: verdict,
            });
            return LoopGuardVerdict::Stopped;
        }
        LoopGuardVerdict::Clear
    }

    /// Textual-output repetition detection: the blind spot of the crush-style
    /// window above. That detector only sees TOOL interactions, so a model
    /// stuck repeating the same THOUGHT with no tool call (a reasoning-only
    /// `stop` stream that the natural-stop gate keeps continuing, or a final
    /// answer the checkup keeps vetoing) loops until `MAX_ITERATIONS`,
    /// re-sending the ever-growing context on every iteration.
    ///
    /// Called once per iteration, right after the record site, with the
    /// CURRENT iteration's textual output: the visible answer when one was
    /// produced, otherwise the attempt's reasoning. Whitespace is collapsed
    /// before comparison so tokenization differences between attempts cannot
    /// mask an identical thought; texts shorter than
    /// [`REPETITION_MIN_TEXT_LEN`] are skipped (too little signal, too cheap
    /// to guard). After [`REPETITION_MAX_IDENTICAL`] consecutive identical
    /// texts the loop stops (Toast + `Done`) with the same guard-stop audit
    /// the tool detector performs - UNLESS the turn owes a report, in which
    /// case [`Self::resume_pane_turn`] may continue it instead (see
    /// [`RepetitionVerdict`]).
    ///
    /// The reset happens on ANY differing text and on tool-calling turns
    /// (the caller clears the streak when `had_tools` is set) - a turn that
    /// dispatched tools is progress, and a single different text proves the
    /// model is still moving, so only an unbroken streak of verbatim repeats
    /// counts.
    pub(super) async fn check_repetition_detection(
        &mut self,
        text: &str,
        identical_text_streak: &mut usize,
        last_output_signature: &mut Option<u64>,
        stop_signal: &std::sync::atomic::AtomicBool,
        tx: &tokio::sync::mpsc::UnboundedSender<super::events::HarnessEvent>,
    ) -> RepetitionVerdict {
        let normalized: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalized.len() < REPETITION_MIN_TEXT_LEN {
            *identical_text_streak = 0;
            *last_output_signature = None;
            return RepetitionVerdict::Clear;
        }
        let sig = Self::text_signature(&normalized);
        if *last_output_signature == Some(sig) {
            *identical_text_streak += 1;
        } else {
            *identical_text_streak = 1;
            *last_output_signature = Some(sig);
        }
        if *identical_text_streak > REPETITION_MAX_IDENTICAL {
            // A turn that OWES A REPORT is not allowed to end on a detector
            // firing: nobody asked it to stop (a pane cannot - see
            // `resume_pane_turn`), so the requester would be handed
            // `incomplete` for work that was still moving. `resume_pane_turn`
            // returns the steering message for another attempt under its own
            // per-loop budget, and refuses when the USER stopped the turn -
            // in which case the detector's stop stands below, exactly as it
            // always did. The streak is reset so the resumed turn is judged on
            // its own output instead of tripping on the pre-resume history.
            if let Some(steering) =
                self.resume_pane_turn(stop_signal, super::guards::ResumeCause::Repetition, None)
            {
                // The streak is deliberately NOT reset: the resume grants
                // another turn, but the model's output is still the suspect.
                // Clearing it here would let a permanently repeating pane run
                // the threshold again from scratch on every resume (three
                // identical texts times one resume each) instead of stopping
                // as soon as the budget is gone - and it would diverge from
                // the tool-interaction detector, whose window is never reset
                // either. The verdict still lets this iteration proceed, so a
                // model that produces DIFFERENT text on the resumed turn is
                // never penalised: any differing text resets the streak on
                // its own.
                return RepetitionVerdict::Resume(steering);
            }
            // Heuristic guard: the stop stands, but the decision model
            // audits it so an improper stop is never silent.
            let verdict = self.review_guard_stop("repetition-detection").await;
            self.context_manager.close_loop();
            let _ = tx.send(super::events::HarnessEvent::Toast {
                message: concat!(
                    "Agent stopped: the model repeated the same output ",
                    "verbatim across consecutive turns (it appears stuck ",
                    "in a repetition loop)."
                )
                .to_string(),
                variant: super::events::ToastVariant::Info,
            });
            let _ = tx.send(self.lsp_snapshot_event());
            let _ = tx.send(super::events::HarnessEvent::Done {
                context: self.context_manager.save_state(),
                checkup_verdict: verdict,
            });
            return RepetitionVerdict::Stopped;
        }
        RepetitionVerdict::Clear
    }

    /// FNV-1a 64-bit over one normalized text - the same deterministic hash
    /// used for tool-interaction signatures above, so two byte-identical
    /// texts (post whitespace-collapsing) always compare equal.
    fn text_signature(text: &str) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in text.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    /// Add a tool call + its result to the context manager (structural
    /// layer - structural). The native `tool_call → tool` chain is
    /// preserved 1:1: the call item renders as an `assistant` message with
    /// `tool_calls`, the result as a `tool` message with the matching id.
    pub(super) fn push_tool_history(
        &mut self,
        id: &str,
        name: &str,
        args: &serde_json::Value,
        signature: &str,
        result: &str,
    ) {
        let tool_id = self.record_tool_call(id, name, args, signature);
        self.record_tool_result(&tool_id, name, result);
    }

    /// Record ONLY the call half of a tool turn: the `assistant` message
    /// with `tool_calls`, BEFORE the tool runs. The dispatch loop pre-records
    /// the intent so a dispatch that never returns (a hung tool await) leaves
    /// a visible call-without-result in the timeline instead of vanishing
    /// without a trace - and every later outcome (result, denial, error,
    /// interruption) lands on this exact item via [`Self::record_tool_result`].
    ///
    /// Returns the id the call was recorded under: the provider id when one
    /// arrived, a synthesized `call_<n>` otherwise (inline JSON calls) - the
    /// result site MUST reuse it, or the `tool_call → tool` chain breaks.
    pub(super) fn record_tool_call(
        &mut self,
        id: &str,
        name: &str,
        args: &serde_json::Value,
        signature: &str,
    ) -> String {
        let args_str = serde_json::to_string(args).unwrap_or_default();
        // Providers require a non-empty tool_call_id; synthesize one when the
        // extractor did not attach an id (inline JSON calls).
        let tool_id = if id.is_empty() {
            format!("call_{:016x}", self.context_manager_pending_id())
        } else {
            id.to_string()
        };
        // `signature` is the Gemini 3.x thought signature (empty for every
        // other path) - carried so the follow-up request can replay the
        // native functionCall with its sibling thoughtSignature.
        // `thinking_blocks` are the Claude extended-thinking blocks that
        // preceded this turn's tool call (empty for every other path) -
        // replayed verbatim, signature included, on the follow-up request.
        // Harness tools are routed MID-STREAM, before the real tool calls of
        // the same response are dispatched - they must never consume the
        // stashed thinking blocks, which belong to the turn's real tool_use
        // (Anthropic validates them on the follow-up request).
        let thinking_blocks = if self.harness_tools.iter().any(|t| t.name == name) {
            Vec::new()
        } else {
            std::mem::take(&mut self.pending_thinking_blocks)
        };
        // DeepSeek-style reasoning models require the reasoning that preceded
        // a tool call to be replayed as `reasoning_content` on the following
        // request; capture it (without draining - the final text response may
        // still need it) so the assistant tool-call message carries it.
        let reasoning = if self.attempt_reasoning.trim().is_empty() {
            None
        } else {
            Some(self.attempt_reasoning.clone())
        };
        self.context_manager
            .add_tool_call_with_thinking_and_reasoning(
                &tool_id,
                name,
                &args_str,
                signature,
                thinking_blocks,
                reasoning,
            );
        tool_id
    }

    /// Record ONLY the result half of a tool turn: the `tool` message bound
    /// to the id [`Self::record_tool_call`] returned. Consumes the staged
    /// multimodal images of THIS dispatch (see the drain contract below).
    pub(super) fn record_tool_result(&mut self, tool_id: &str, name: &str, result: &str) {
        // Multimodal channel: the Tier-1 dispatch (`dispatch_next`) drained
        // this dispatch's staged PNG payload into `self.pending_images`
        // right after the call returned. Consume it here so the images ride
        // on THIS result's `ChatMessage`; a payload drained by any other
        // path (hook halt, stop, MCP fallback) is dropped there instead.
        self.context_manager.add_tool_result_with_images(
            tool_id,
            result,
            result_is_useless(name, result),
            std::mem::take(&mut self.pending_images),
        );
    }

    pub(super) fn interrupt_tool_call(&mut self, tool_id: Option<&str>, name: &str) {
        self.tool_issuer.clear();
        if let Some(id) = tool_id {
            self.record_tool_result(id, name, INTERRUPTED_TOOL_RESULT);
        }
    }

    /// Monotonic id generator for synthetic tool_call ids (inline JSON calls
    /// without an extractor id).
    pub(super) fn context_manager_pending_id(&mut self) -> u64 {
        // Reuse the context manager's monotonic counter through a tiny wrapper:
        // every tool without an id gets a fresh, globally-unique number.
        self.tool_call_synthetic += 1;
        self.tool_call_synthetic
    }
}

/// Whether a tool RESULT should be flagged `useless` in the context manager.
///
/// Reads the tool's own declared output contract: `find_grep` marks zero-match
/// results with `"useless": true` in its JSON, and the model sees the same
/// field. Gate by tool name so no other tool's JSON is ever interpreted.
/// A successful `mask_tool_result` call is always useless: the model has
/// reacted to the masked result, so its chain is dead weight and the
/// useless-chain sweep removes it on the next turn at no extra cost.
/// `pub(crate)` for the bridge unit test in `harness::test`.
pub(crate) fn result_is_useless(name: &str, result: &str) -> bool {
    if matches!(name, "mask_tool_result") {
        return true;
    }
    if !matches!(name, "find_grep" | "find_glob") {
        return false;
    }
    match serde_json::from_str::<serde_json::Value>(result) {
        Ok(value) => value
            .get("useless")
            .and_then(|field| field.as_bool())
            .unwrap_or(false),
        Err(_) => false,
    }
}
