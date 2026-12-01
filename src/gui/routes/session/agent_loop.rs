use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use gpui::{AppContext as _, Context};
use morpheus::assembly::{agent_runtime, assemble, run_assembled_loop};
use morpheus::harness::{
    ContextManagerState, HarnessEvent, Mode, PermissionAction, context::ContextItem,
    events::ToastVariant,
};
use morpheus::setup::settings::{POST_TOOL_USE_EVENT, PRE_TOOL_USE_EVENT, enabled_hooks};
use morpheus::types::{Message, MessageRole, Part, ToolStatus};
use morpheus_tools::question::types::AnswerItem;
use tokio::sync::{Notify, mpsc};

use super::{Chat, UNAVAILABLE_TOOLS, right_panel::todo, text_message, tool_render, usage};

pub(super) struct Turn {
    stop: Arc<AtomicBool>,
    cancel_assembly: Arc<Notify>,
    answer: mpsc::UnboundedSender<Result<Vec<AnswerItem>, String>>,
    permission: mpsc::UnboundedSender<PermissionAction>,
    pub(super) approval: Option<Approval>,
    pub(super) tool: Option<String>,
    pub(super) stopping: bool,
    reply: ReplyStream,
}

pub(super) struct Approval {
    pub(super) id: u64,
    pub(super) tool: String,
    pub(super) description: String,
    pub(super) args: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TurnFinish {
    Done,
    Stopped,
    Error,
    Fallback,
}

impl TurnFinish {
    fn should_drain_queue(self) -> bool {
        matches!(self, Self::Done | Self::Stopped | Self::Fallback)
    }
}

#[derive(Default)]
struct ReplyStream {
    slot: Option<ReplySlot>,
    leading_text: String,
}

#[derive(Clone, Copy)]
enum ReplySlot {
    Streaming(usize),
    Retrying(usize),
}

impl ReplyStream {
    fn begin(&mut self) {
        if matches!(self.slot, Some(ReplySlot::Streaming(_))) {
            self.slot = None;
        }
        self.leading_text.clear();
    }

    fn retry(&mut self) {
        // Keep the old layout until the retry sends replacement text.
        if let Some(ReplySlot::Streaming(index)) = self.slot {
            self.slot = Some(ReplySlot::Retrying(index));
        }
        self.leading_text.clear();
    }

    fn append(&mut self, text: &str, messages: &mut Vec<Message>) -> bool {
        if text.is_empty() {
            return false;
        }
        if let Some(ReplySlot::Streaming(index)) = self.slot {
            if let Part::Text(part) = &mut messages[index].parts[0] {
                part.text.push_str(text);
            }
            return true;
        }

        self.leading_text.push_str(text);
        if text.trim().is_empty() {
            return false;
        }
        let text = std::mem::take(&mut self.leading_text);
        let index = if let Some(ReplySlot::Retrying(index)) = self.slot {
            if let Part::Text(part) = &mut messages[index].parts[0] {
                part.text = text;
            }
            index
        } else {
            let index = messages.len();
            messages.push(text_message(
                format!("msg-gui-{index}"),
                MessageRole::Assistant,
                text,
            ));
            index
        };
        self.slot = Some(ReplySlot::Streaming(index));
        true
    }

    fn discard_retry(&mut self, messages: &mut Vec<Message>) {
        if let Some(ReplySlot::Retrying(index)) = self.slot {
            messages.remove(index);
            self.slot = None;
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.request_stop();
    }
}

impl Turn {
    fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.cancel_assembly.notify_one();
    }
}

impl Chat {
    pub(super) fn run_turn(&mut self, input: String, cx: &mut Context<Self>) {
        let config = self.config.clone();
        let context = self.context.clone();
        let session_id = self.session.id.clone();
        let is_agent_pane = self.is_agent_pane;
        let usage_session = session_id.clone();
        let selected_mode = turn_mode(self.prompt.read(cx).mode());
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let (answer, answer_rx) = mpsc::unbounded_channel();
        let (permission, perm_rx) = mpsc::unbounded_channel();
        let stop = Arc::new(AtomicBool::new(false));
        let cancel_assembly = Arc::new(Notify::new());
        self.turn = Some(Turn {
            stop: stop.clone(),
            cancel_assembly: cancel_assembly.clone(),
            answer,
            permission,
            approval: None,
            tool: None,
            stopping: false,
            reply: ReplyStream::default(),
        });
        self.prompt
            .update(cx, |prompt, cx| prompt.set_busy(true, cx));

        let worker = agent_runtime().spawn(async move {
            let mut assembly = config.assembly(selected_mode, context, Some(session_id.clone()));
            assembly
                .disabled_tools
                .extend(UNAVAILABLE_TOOLS.iter().map(ToString::to_string));
            if is_agent_pane {
                assembly.disabled_tools =
                    morpheus::coordinator::policy::pane_disabled_tools(&assembly.disabled_tools);
            }

            let assembled = tokio::select! {
                biased;
                _ = cancel_assembly.notified() => return,
                result = assemble(assembly, &event_tx) => result,
            };
            let mut harness = match assembled {
                Ok(harness) => harness.with_background_session(session_id).with_hooks(
                    &enabled_hooks(&config.hooks, PRE_TOOL_USE_EVENT),
                    &enabled_hooks(&config.hooks, POST_TOOL_USE_EVENT),
                    &config.cwd,
                ),
                Err(message) => {
                    let _ = event_tx.send(HarnessEvent::Error {
                        message,
                        context: None,
                        checkup_verdict: None,
                    });
                    return;
                }
            };
            run_assembled_loop(
                &mut harness,
                &input,
                event_tx,
                answer_rx,
                perm_rx,
                stop,
                None,
            )
            .await;
        });

        cx.spawn(async move |chat, cx| {
            let mut finished = false;
            let mut closed = false;
            while let Some(event) = event_rx.recv().await {
                if let Some(record) = usage::record(&usage_session, &event) {
                    cx.background_spawn(async move { usage::append(&record) })
                        .detach();
                    continue;
                }
                if closed {
                    continue;
                }
                if chat
                    .update(cx, |chat, cx| {
                        if finished {
                            // Detached subagents can still emit on this turn's channel.
                            chat.handle_tool_stream(event, false, cx);
                        } else {
                            finished = chat.handle_agent_event(event, cx);
                        }
                    })
                    .is_err()
                {
                    closed = true;
                }
            }
            if finished || closed {
                return;
            }
            let error = match worker.await {
                Ok(()) => "The agent ended without completing the turn.",
                Err(error) => {
                    log::error!("desktop agent task failed: {error}");
                    "The agent task ended unexpectedly."
                }
            };
            let _ = chat.update(cx, |chat, cx| {
                chat.finish_turn(None, Some(error.to_owned()), TurnFinish::Fallback, cx);
            });
        })
        .detach();
    }

    pub(crate) fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(compaction) = &self.compaction {
            compaction.cancel.notify_one();
        }
        if let Some(turn) = &mut self.turn {
            turn.stopping = true;
            turn.approval = None;
            turn.request_stop();
            cx.notify();
        }
    }

    pub(super) fn approve(&mut self, id: u64, action: PermissionAction, cx: &mut Context<Self>) {
        if let Some(turn) = &mut self.turn
            && turn
                .approval
                .as_ref()
                .is_some_and(|request| request.id == id)
        {
            turn.approval = None;
            let _ = turn.permission.send(action);
            cx.notify();
        }
    }

    fn handle_agent_event(&mut self, event: HarnessEvent, cx: &mut Context<Self>) -> bool {
        let Some(turn) = &mut self.turn else {
            return true;
        };
        match event {
            HarnessEvent::Token { text } => {
                if !turn.reply.append(&text, &mut self.session.messages) {
                    return false;
                }
            }
            HarnessEvent::BeginAssistant => {
                turn.reply.begin();
                return false;
            }
            HarnessEvent::ClearAssistant => {
                turn.reply.retry();
                return false;
            }
            HarnessEvent::PermissionRequest {
                tool,
                description,
                args,
            } => {
                if !turn.stopping {
                    self.next_approval += 1;
                    turn.approval = Some(Approval {
                        id: self.next_approval,
                        tool,
                        description,
                        args,
                    });
                }
            }
            HarnessEvent::Toast { message, variant } => {
                // The desktop has no toast overlay: actionable warnings are
                // surfaced in the chat's notice row, and stay there until the
                // next prompt replaces them.
                if matches!(variant, ToastVariant::Warning | ToastVariant::Error) {
                    self.notice = Some(message);
                }
                return false;
            }
            HarnessEvent::QuestionRequest { .. } => {
                let _ = turn
                    .answer
                    .send(Err("The desktop interface has no question form.".into()));
                return false;
            }
            HarnessEvent::ToolCall {
                tool,
                input,
                call_ref,
            } => {
                turn.reply.discard_retry(&mut self.session.messages);
                turn.reply.begin();
                if tool == tool_render::SUBAGENT {
                    self.subagents.start(&input, call_ref.clone());
                }
                turn.tool = Some(tool.clone());
                tool_render::record(&mut self.session.messages, tool, input, call_ref);
            }
            HarnessEvent::ToolResult { output, call_ref } => {
                self.complete_tool(call_ref.as_deref(), Ok(output));
            }
            HarnessEvent::ToolError { error, call_ref } => {
                self.complete_tool(call_ref.as_deref(), Err(error));
            }
            event @ (HarnessEvent::ToolOutput { .. } | HarnessEvent::SubagentEvent { .. }) => {
                self.handle_tool_stream(event, true, cx);
                return false;
            }
            HarnessEvent::ContextSnapshot { context } => {
                self.persist(Some(context));
                return false;
            }
            HarnessEvent::Done { context, .. } => {
                turn.reply.discard_retry(&mut self.session.messages);
                if turn.reply.slot.is_none()
                    && let Some(ContextItem::Closure { content, .. }) = context.items.back()
                    && !content.trim().is_empty()
                    && !self.session.messages.last().is_some_and(|message| message.role == MessageRole::Assistant
                        && matches!(message.parts.first(), Some(morpheus::types::Part::Text(part)) if part.text == *content))
                {
                    self.push_text(MessageRole::Assistant, content.clone());
                }
                #[cfg(feature = "speak")]
                if self.turn.as_ref().is_some_and(|turn| !turn.stopping)
                    && let Some(ContextItem::Closure { content, .. }) = context.items.back()
                {
                    self.prepare_audio(content, cx);
                }
                self.finish_turn(Some(context), None, TurnFinish::Done, cx);
                return true;
            }
            HarnessEvent::Stopped { context } => {
                self.finish_turn(Some(context), None, TurnFinish::Stopped, cx);
                return true;
            }
            HarnessEvent::Error {
                message, context, ..
            } => {
                self.finish_turn(context, Some(message), TurnFinish::Error, cx);
                return true;
            }
            _ => return false,
        }
        cx.notify();
        false
    }

    fn complete_tool(&mut self, call_ref: Option<&str>, result: Result<String, String>) {
        let Some(part) = tool_render::running(&mut self.session.messages, call_ref, None) else {
            return;
        };
        if part.tool == tool_render::SUBAGENT {
            let agent = part.input["agent"]
                .as_str()
                .filter(|agent| !agent.is_empty())
                .unwrap_or("internal");
            self.subagents.complete(
                call_ref,
                Some(agent),
                result.as_ref().map(String::as_str).map_err(String::as_str),
            );
        }
        match result {
            Ok(mut output) => {
                part.status = ToolStatus::Completed;
                // TODO snapshots stay whole for parsing; ordinary outputs are bounded before storage.
                match part.tool.as_str() {
                    tool_render::BASH => {
                        tool_render::trim_output(&mut output);
                        part.output = Some(output);
                    }
                    tool_render::TODO => part.output = Some(output),
                    _ => {
                        tool_render::trim_output(&mut output);
                        part.output = Some(output);
                    }
                }
            }
            Err(mut error) => {
                tool_render::trim_output(&mut error);
                part.status = ToolStatus::Failed(error);
            }
        }
        if part.tool == tool_render::TODO && todo::is_snapshot(part) {
            let mut snapshots = self
                .session
                .messages
                .iter_mut()
                .rev()
                .take_while(|message| message.role != MessageRole::User)
                .flat_map(|message| &mut message.parts)
                .filter_map(|part| match part {
                    Part::Tool(part)
                        if part.tool == tool_render::TODO && todo::is_snapshot(part) =>
                    {
                        Some(part)
                    }
                    _ => None,
                });
            snapshots.next();
            for previous in snapshots {
                previous.output = None;
            }
        }
        if let Some(turn) = &mut self.turn {
            turn.tool = tool_render::running(&mut self.session.messages, None, None)
                .map(|part| part.tool.clone());
        }
    }

    fn handle_tool_stream(&mut self, event: HarnessEvent, main_turn: bool, cx: &mut Context<Self>) {
        let changed = match event {
            HarnessEvent::SubagentEvent {
                call_ref, event, ..
            } => self.subagents.activity(call_ref.as_deref(), event),
            HarnessEvent::ToolOutput {
                tool,
                output,
                finished,
                call_ref,
                agent,
            } => match tool.as_str() {
                tool_render::SUBAGENT => {
                    self.subagents
                        .stream(call_ref.as_deref(), agent.as_deref(), &output, finished)
                }
                "subagent_status" if finished => {
                    self.subagents.notification(call_ref.as_deref(), &output)
                }
                tool_render::BASH if main_turn => {
                    let Some(part) = tool_render::running(
                        &mut self.session.messages,
                        call_ref.as_deref(),
                        Some(tool_render::BASH),
                    ) else {
                        return;
                    };
                    let buffer = part.output.get_or_insert_with(String::new);
                    buffer.push_str(&output);
                    tool_render::trim_output(buffer);
                    true
                }
                _ => false,
            },
            _ => false,
        };
        if changed {
            cx.notify();
        }
    }

    fn finish_turn(
        &mut self,
        context: Option<ContextManagerState>,
        error: Option<String>,
        finish: TurnFinish,
        cx: &mut Context<Self>,
    ) {
        let stopping = self.turn.take().is_some_and(|mut turn| {
            turn.reply.discard_retry(&mut self.session.messages);
            turn.stopping
        });
        let interrupted = error.as_deref().unwrap_or("Interrupted");
        self.subagents.interrupt(interrupted);
        for part in self
            .session
            .messages
            .iter_mut()
            .flat_map(|message| &mut message.parts)
        {
            if let Part::Tool(part) = part
                && part.status == ToolStatus::Running
            {
                part.status = ToolStatus::Failed(interrupted.to_owned());
            }
        }
        if let Some(error) = error.filter(|_| !stopping) {
            self.error(error);
        }
        if let Some(state) = &context {
            self.context = Some(state.clone());
        }
        self.persist(context);
        self.prompt
            .update(cx, |prompt, cx| prompt.set_busy(false, cx));
        if finish.should_drain_queue() {
            self.start_queued_input(cx);
        }
        cx.notify();
    }
}

fn turn_mode(selected: Mode) -> Mode {
    match selected {
        Mode::Command | Mode::Yolo => Mode::Build,
        mode => mode,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(message: &Message) -> &str {
        let Part::Text(part) = &message.parts[0] else {
            panic!("expected an assistant text part");
        };
        &part.text
    }

    #[test]
    fn retry_replaces_its_partial_message_after_the_first_visible_delta() {
        let mut reply = ReplyStream::default();
        let mut messages = Vec::new();
        reply.append("Previous iteration", &mut messages);
        reply.begin();
        reply.append("Interrupted response", &mut messages);
        let id = messages[1].id.clone();

        reply.retry();
        reply.begin();
        assert!(!reply.append("    ", &mut messages));
        assert_eq!(text(&messages[1]), "Interrupted response");
        assert!(reply.append("code", &mut messages));
        reply.append("\nnext line", &mut messages);

        assert_eq!(messages.len(), 2);
        assert_eq!(text(&messages[0]), "Previous iteration");
        assert_eq!(messages[1].id, id);
        assert_eq!(text(&messages[1]), "    code\nnext line");
    }

    #[test]
    fn terminal_cleanup_discards_only_an_unreplaced_attempt() {
        let mut reply = ReplyStream::default();
        let mut messages = Vec::new();
        reply.append("Previous iteration", &mut messages);
        reply.begin();
        reply.append("Interrupted response", &mut messages);
        reply.retry();
        reply.discard_retry(&mut messages);

        assert!(reply.slot.is_none());
        assert_eq!(messages.len(), 1);
        assert_eq!(text(&messages[0]), "Previous iteration");
    }

    #[test]
    fn desktop_turn_clamps_unattended_modes() {
        for mode in [Mode::Build, Mode::Ask, Mode::Manager] {
            assert_eq!(turn_mode(mode), mode);
        }
        assert_eq!(turn_mode(Mode::Yolo), Mode::Build);
        assert_eq!(turn_mode(Mode::Command), Mode::Build);
    }

    #[test]
    fn queued_turns_drain_only_after_clean_completion_stop_or_fallback() {
        assert!(TurnFinish::Done.should_drain_queue());
        assert!(TurnFinish::Stopped.should_drain_queue());
        assert!(TurnFinish::Fallback.should_drain_queue());
        assert!(!TurnFinish::Error.should_drain_queue());
    }
}
