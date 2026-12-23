//! Feed for the Right Panel's MAIN-AGENT mirror window.
//!
//! While the `/agents` mode is open, the Right Panel's Subagent section can
//! display the MAIN agent itself through the exact viewer the subagents use
//! (F1 expands the section; the mirror outranks every normal candidate
//! while it exists). The mirror is a display-only `PtySession` in
//! `RightPanelState` (`main_mirror` - see `open_main_mirror_window`) fed
//! EXCLUSIVELY by this module: every hook translates a main-loop
//! `HarnessEvent` into the typed `SubagentEvent` the window's timeline
//! already renders, so the mirror reads like the chat with zero new
//! rendering code.
//!
//! The translation mirrors `InternalEventBridge` and `manager_context_
//! replay_events` (the two other projections of the morpheus event vocabulary)
//! with one deliberate difference: there is no STREAMING tool-output feed.
//! The live path projects a tool call's FINAL result tail (`ToolResult`/`
//! `ToolError` patch the row once, like a pane mirror's); the mid-stream
//! `ToolOutput` chunks are chat-only - the mirror shows the agent's
//! narration, thinking, tool activity, plan and usage in the
//! subagent-window visual language. The OPEN path additionally backfills
//! the timeline from the session transcript (`backfill_from_transcript`)
//! so a mirror opened after prior dialog shows that dialog too.

use morpheus::harness::events::HarnessEvent;
use morpheus_agents::events::{SubagentEvent, ToolCallStatus, ToolOutputBlock};

use super::App;

/// Bridge state for ONE main-agent turn: announced tool calls awaiting
/// their result, FIFO (the main loop guarantees the Nth `ToolResult`/`
/// ToolError` matches the Nth `ToolCall` - the same sequential contract the
/// internal sub-agent bridge relies on). Ids are synthesized per
/// announcement; the mirror is display-only, so ids only need to pair a
/// patch with its row.
#[derive(Default)]
pub(super) struct MirrorBridge {
    issued: usize,
    outstanding: std::collections::VecDeque<(String, String)>,
}

impl MirrorBridge {
    fn tool_call(&mut self, tool: &str, input: &serde_json::Value) -> SubagentEvent {
        let id = format!("main-mirror-{}", self.issued);
        self.issued += 1;
        self.outstanding.push_back((id.clone(), tool.to_string()));
        SubagentEvent::ToolCall {
            id,
            title: tool.to_string(),
            kind: morpheus_agents::internal::tool_kind(tool),
            status: ToolCallStatus::InProgress,
            raw_input: Some(input.clone()),
            tool: Some(tool.to_string()),
            result: None,
        }
    }

    fn patch(&mut self, status: ToolCallStatus, tail: String) -> Option<SubagentEvent> {
        let (id, tool) = self.outstanding.pop_front()?;
        Some(SubagentEvent::ToolCallUpdate {
            id,
            status: Some(status),
            title: None,
            raw_output: None,
            content: Some(morpheus_agents::events::ToolOutputBlock {
                text: morpheus_agents::internal::output_tail(&tail),
                skipped: 0,
                diff: morpheus_agents::internal::diff_summary_from_result(tool, &tail),
                additional_diffs: Vec::new(),
            }),
            properties: None,
            output_delta: None,
        })
    }
}

/// Map a main-loop event to the typed events the mirror window renders.
/// `None` = nothing worth projecting (bookkeeping, LSP/MCP footers,
/// question/permission dialogs - the chat shows those differently).
fn mirror_events(bridge: &mut MirrorBridge, event: &HarnessEvent) -> Vec<SubagentEvent> {
    match event {
        HarnessEvent::Token { text } => {
            vec![SubagentEvent::Message { text: text.clone() }]
        }
        HarnessEvent::Reasoning { text } => {
            vec![SubagentEvent::Thought { text: text.clone() }]
        }
        HarnessEvent::ToolCall { tool, input, .. } => {
            let mut events = vec![bridge.tool_call(tool, input)];
            if tool == "plan_todo_write"
                && let Some(plan) =
                    morpheus_agents::internal::InternalEventBridge::plan_from_todo_write(input)
            {
                events.push(plan);
            }
            events
        }
        HarnessEvent::ToolResult { output, .. } => bridge
            .patch(ToolCallStatus::Completed, output.clone())
            .into_iter()
            .collect(),
        HarnessEvent::ToolError { error, .. } => bridge
            .patch(ToolCallStatus::Failed, error.clone())
            .into_iter()
            .collect(),
        HarnessEvent::ContextInfo { info } => {
            vec![morpheus_agents::internal::InternalEventBridge::usage(
                info.total_tokens,
                info.max_tokens,
            )]
        }
        _ => Vec::new(),
    }
}

/// Backfill the mirror from the session's chat transcript: the conversation
/// the user ALREADY had with the main agent before opening the panel. The
/// mirror opens EMPTY otherwise - a user who interacted first would see no
/// trace of that dialog (the reported defect). Projected through the same
/// typed-event vocabulary, newest last, with the mirror bridge left alone
/// (backfill and live stream never interleave: the bridge is fresh at open).
fn backfill_from_transcript(session: &crate::types::Session) -> Vec<SubagentEvent> {
    let mut events = Vec::new();
    for message in &session.messages {
        match message.role {
            crate::types::MessageRole::User => {
                for part in &message.parts {
                    if let crate::types::Part::Text(text) = part {
                        events.push(SubagentEvent::UserMessage {
                            text: text.text.clone(),
                        });
                    }
                }
            }
            crate::types::MessageRole::Assistant => {
                for part in &message.parts {
                    match part {
                        crate::types::Part::Text(text) => {
                            events.push(SubagentEvent::Message {
                                text: text.text.clone(),
                            });
                        }
                        crate::types::Part::Reasoning(reasoning) => {
                            if !reasoning.text.is_empty() {
                                events.push(SubagentEvent::Thought {
                                    text: reasoning.text.clone(),
                                });
                            }
                        }
                        crate::types::Part::Tool(tool) => {
                            let status = match &tool.status {
                                crate::types::ToolStatus::Running => ToolCallStatus::InProgress,
                                crate::types::ToolStatus::Completed => ToolCallStatus::Completed,
                                crate::types::ToolStatus::Failed(_) => ToolCallStatus::Failed,
                            };
                            let output_block = tool.output.as_ref().map(|tail| ToolOutputBlock {
                                text: morpheus_agents::internal::output_tail(tail),
                                skipped: 0,
                                diff: morpheus_agents::internal::diff_summary_from_result(
                                    tool.tool.clone(),
                                    tail,
                                ),
                                additional_diffs: Vec::new(),
                            });
                            // ONE id for the call AND its update: a fallback
                            // id computed per-event would drift (events.len()
                            // grows between the two pushes) and the patch
                            // would never pair with its row.
                            let id = tool
                                .tool_call_id
                                .clone()
                                .unwrap_or_else(|| format!("backfill-{}", events.len()));
                            events.push(SubagentEvent::ToolCall {
                                id: id.clone(),
                                title: tool.tool.clone(),
                                kind: morpheus_agents::internal::tool_kind(&tool.tool),
                                status,
                                raw_input: Some(tool.input.clone()),
                                tool: Some(tool.tool.clone()),
                                result: None,
                            });
                            if let Some(block) = output_block {
                                events.push(SubagentEvent::ToolCallUpdate {
                                    id,
                                    status: Some(status),
                                    title: None,
                                    raw_output: None,
                                    content: Some(block),
                                    properties: None,
                                    output_delta: None,
                                });
                            }
                        }
                        crate::types::Part::File(_)
                        | crate::types::Part::Compaction(_)
                        | crate::types::Part::Install(_) => {}
                    }
                }
            }
        }
    }
    events
}

impl App {
    /// Whether the main-agent mirror owns the Subagent section right now.
    pub(super) fn main_mirror_open(&self) -> bool {
        self.state.right_panel.main_mirror_index().is_some()
    }

    /// Open the main-agent mirror. Idempotent; the bridge is reset on EVERY
    /// open (a close→reopen mid-turn must not patch the new window against
    /// ids its fresh timeline has never seen - the old bridge's outstanding
    /// deque would feed patches for tool rows that no longer exist, dropped
    /// silently).
    ///
    /// NO list-mode handling here: `subagent_list_active` is false whenever
    /// the mirror exists (the sole-owner guard in `RightPanelState`), so the
    /// section renders exactly the mirror window expanded. The list-mode /
    /// focus state the user left behind is left UNTOUCHED - it reasserts
    /// itself the moment the mirror closes, unchanged.
    ///
    /// Idempotent for real: an already-open mirror is left exactly as it is
    /// (no second backfill stacking a duplicate transcript into the window).
    ///
    /// OPEN lands at the live edge: the backfill re-pins the viewport to the
    /// bottom (the same sticky-bottom rule any newly opened subagent window
    /// gets), so the mirror opens showing the conversation's TAIL, not its
    /// top. The `user_scrolled_away` guard is honored: a pin the user set
    /// through navigation stays.
    pub(super) fn open_main_mirror(&mut self) {
        if self.main_mirror_open() {
            return;
        }
        self.main_mirror_bridge = MirrorBridge::default();
        self.state.right_panel.open_main_mirror_window();
        // BACKFILL: project the conversation the user ALREADY had with the
        // main agent into the fresh window (a user who interacted first
        // must still see that dialog - the panel opens showing the main
        // agent's history, not an empty pane). The bridge stays untouched:
        // backfill and live stream never interleave (it was just reset).
        let session = self.state.current_session().cloned();
        if let Some(session) = session {
            let running = self.state.status == crate::types::SessionStatus::Working;
            for event in backfill_from_transcript(&session) {
                self.state
                    .right_panel
                    .sync_main_mirror_event(&event, running);
            }
        }
        // The backfilled transcript IS the newest content: pin the viewport
        // to its tail exactly like every other window reveal does. (A pin
        // the user deliberately armed is left alone.)
        if !self.state.right_panel.is_scrolled_up() {
            self.state.right_panel.scroll_to_bottom();
        }
    }

    /// Close the mirror for good: the timeline resets, the next open starts
    /// a fresh projection of the then-current conversation.
    pub(super) fn close_main_mirror(&mut self) {
        self.state.right_panel.close_main_mirror_window(true);
    }

    /// Feed ONE main-loop event into the mirror (a no-op while closed).
    /// The mirror is only projected while `/agents` is open - a turn run
    /// outside the mode builds no projection (the transcript is the view).
    ///
    /// A visible change re-pins the viewport to the bottom - the EXACT
    /// contract `events.rs` applies to normal subagent traffic
    /// (`update_subagent_activity(..) && !is_scrolled_up()`). This is what
    /// makes the mirror's follow behave like the subagents': every token,
    /// thought, tool row and usage line climbs the window instead of the
    /// viewport only re-pinning at the tool-call/tool-result events the
    /// main-loop handlers touch (the pre-fix behavior, which left narration
    /// and thinking streaming below a static viewport - non-sequential,
    /// and absent entirely on a tool-less turn).
    pub(super) fn mirror_main_event(&mut self, event: &HarnessEvent, running: bool) {
        if self.primary_turn_is_offscreen()
            || self.agents_split.is_none()
            || !self.main_mirror_open()
        {
            return;
        }
        for sub in mirror_events(&mut self.main_mirror_bridge, event) {
            let applied = self.state.right_panel.sync_main_mirror_event(&sub, running);
            if applied && !self.state.right_panel.is_scrolled_up() {
                self.state.right_panel.scroll_to_bottom();
            }
        }
    }

    /// Echo the just-submitted prompt as the mirror's turn input (a no-op
    /// while closed). Called on the same submit path `start_agent_loop`
    /// serves.
    ///
    /// A new turn RE-ENGAGES the follow UNCONDITIONALLY - the pane mirror's
    /// `auto_follow` re-arm at dispatch, and the same rule a freshly spawned
    /// subagent window gets (`events.rs`'s unguarded pin on spawn). The
    /// user just submitted the prompt, so the turn start is the natural
    /// moment to land on the live edge; the echo swap also grows/shrinks
    /// the window's head and shifts the whole timeline, so without the
    /// re-pin the viewport would land mid-content - or worse, clamp to the
    /// bottom only when the echo happened to shrink, the drift the
    /// reported unpredictability came from. (A user pin still wins for
    /// every STREAM event - only the turn start re-engages.)
    pub(super) fn mirror_main_input(&mut self, input: &str) {
        if !self.agents_split.is_some() || !self.main_mirror_open() {
            return;
        }
        self.main_mirror_bridge = MirrorBridge::default();
        self.state
            .right_panel
            .set_main_mirror_input_echo(Some(input));
        self.state.right_panel.scroll_to_bottom();
    }

    /// Append a free-form line (a loop error, an interrupted-turn notice)
    /// to the mirror's transcript - the same `Message` entry a subagent
    /// window renders for its failure text. A visible append re-pins the
    /// follow like any other mirror event.
    pub(super) fn mirror_main_message(&mut self, text: &str) {
        if self.primary_turn_is_offscreen()
            || self.agents_split.is_none()
            || !self.main_mirror_open()
        {
            return;
        }
        self.main_mirror_bridge = MirrorBridge::default();
        let applied = self.state.right_panel.sync_main_mirror_event(
            &SubagentEvent::Message {
                text: text.to_string(),
            },
            false,
        );
        if applied && !self.state.right_panel.is_scrolled_up() {
            self.state.right_panel.scroll_to_bottom();
        }
    }

    /// Seal the mirror's terminal marker for the turn that just ended
    /// (`failed` = Stopped/Error - the same rule `close_turn` applies).
    pub(super) fn mirror_main_done(&mut self, failed: bool) {
        if self.primary_turn_is_offscreen()
            || self.agents_split.is_none()
            || !self.main_mirror_open()
        {
            return;
        }
        self.main_mirror_bridge = MirrorBridge::default();
        self.state.right_panel.finish_main_mirror(failed);
    }
}
