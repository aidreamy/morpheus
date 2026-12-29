use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use gpui::{AppContext as _, Context};
use morpheus::assembly::{agent_runtime, assemble, run_assembled_loop};
use morpheus::github::issues::{self, VerifiedReport};
use morpheus::harness::{
    ContextManagerState, HarnessEvent, Mode, PermissionAction, context::ContextItem,
    events::ToastVariant as HarnessToastVariant, queued_input::QueuedInput,
};
use morpheus::session::reply::{ReplyAttempt, ReplyEffect};
use morpheus::session::{
    execution::{PrimaryHarness, PrimaryRewind},
    external::{ExternalMetadata, ExternalPrimary, ExternalPrompt},
};
use morpheus::setup::settings::{POST_TOOL_USE_EVENT, PRE_TOOL_USE_EVENT, enabled_hooks};
use morpheus::types::{AgentActivity, MessageRole, Part, ToolPart, ToolStatus};
use morpheus_tools::question::types::AnswerItem;
use tokio::sync::{Notify, mpsc};

use super::{
    AttentionChanged, Chat, ToastRequested, UNAVAILABLE_TOOLS, right_panel::todo, tool_render,
    usage,
};
use crate::component::toast::{self, Toast, ToastVariant};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PrimarySnapshotKey {
    pub(crate) session_id: String,
    pub(crate) harness: PrimaryHarness,
    pub(crate) workspace: std::path::PathBuf,
}

#[derive(Clone)]
pub(crate) struct PrimaryExternalSnapshot {
    pub(crate) key: PrimarySnapshotKey,
    pub(crate) metadata: Arc<ExternalMetadata>,
}

pub(super) struct Turn {
    stop: Arc<AtomicBool>,
    cancel_assembly: Arc<Notify>,
    pub(super) answer: mpsc::UnboundedSender<Result<Vec<AnswerItem>, String>>,
    permission: mpsc::UnboundedSender<PermissionAction>,
    pub(super) approval: Option<Approval>,
    pub(super) question: Option<super::question::Form>,
    pub(super) activity: AgentActivity,
    pub(super) stopping: bool,
    pub(super) mode: Mode,
    pub(super) queued_input: Option<QueuedInput>,
    config: Arc<morpheus::assembly::config::AgentConfig>,
    reply: ReplyAttempt,
    coworker: Option<super::coworkers::DelegatedTurn>,
    external_start: Option<usize>,
}

pub(super) struct PrimaryExternalConnection {
    pub(super) harness: PrimaryHarness,
    pub(super) workspace: std::path::PathBuf,
    manager: Option<morpheus::mcp_server::ManagerEndpoint>,
    live: ExternalPrimary,
}

impl Drop for PrimaryExternalConnection {
    fn drop(&mut self) {
        self.live.shutdown();
    }
}

impl PrimaryExternalConnection {
    pub(super) fn metadata(&self) -> Arc<morpheus::session::external::ExternalMetadata> {
        self.live.metadata()
    }

    pub(super) fn manager_discovery(&self) -> Option<bool> {
        self.manager
            .as_ref()
            .map(morpheus::mcp_server::ManagerEndpoint::tools_discovered)
    }

    pub(super) fn revoke_manager(&self) {
        if let Some(manager) = &self.manager {
            manager.revoke();
        }
    }
}

pub(super) struct Approval {
    pub(super) id: u64,
    pub(super) tool: String,
    pub(super) description: String,
    pub(super) args: String,
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.request_stop();
    }
}

impl Turn {
    pub(super) fn streaming_message_id(&self) -> Option<&str> {
        self.reply.streaming_message_id().map(String::as_str)
    }

    fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.cancel_assembly.notify_one();
    }
}

pub(super) enum TurnInput {
    Composer {
        text: String,
        images: Vec<aiface::connector::ImageBlock>,
        mode: Mode,
        coworker: Option<super::coworkers::DelegatedTurn>,
    },
    GitHub {
        mode: Mode,
        report: VerifiedReport,
    },
}

impl Chat {
    pub(super) fn waiting_tool(&self) -> Option<(&ToolPart, &'static str)> {
        let turn = self.turn.as_ref().filter(|turn| !turn.stopping)?;
        let (tool, label) = if turn.question.is_some() {
            ("ask_questions", "Waiting for answers")
        } else if let Some(approval) = &turn.approval {
            (approval.tool.as_str(), "Waiting for approval")
        } else {
            return None;
        };
        let mut open = self
            .tool_index
            .running()
            .map(|location| location.get(&self.session.messages))
            .peekable();
        let latest = open.next()?;
        let tool_part =
            if latest.tool == tool || (turn.external_start.is_some() && open.peek().is_none()) {
                latest
            } else {
                open.find(|part| part.tool == tool)?
            };
        Some((tool_part, label))
    }

    fn reply_changed(&mut self, index: Option<usize>, previous_len: usize) {
        let len = self.session.messages.len();
        if len < previous_len {
            if let Some(index) = index {
                self.transcript.get_mut().remove_message(index);
            }
            self.rebuild_message_indices();
        } else {
            for index in previous_len..len {
                self.index_message(index);
            }
            if let Some(index) = index {
                self.transcript.get_mut().invalidate(index);
            }
        }
    }

    fn finish_reply(&mut self) {
        if let Some(turn) = &mut self.turn {
            let index = turn.reply.message_index(&self.session);
            let previous_len = self.session.messages.len();
            turn.reply.finish(&mut self.session);
            self.reply_changed(index, previous_len);
        }
    }

    fn prepare_external(
        &mut self,
        mode: Mode,
    ) -> Result<(ExternalPrimary, PrimaryHarness, std::path::PathBuf), String> {
        use morpheus::harness::agent_coworkers::PRIMARY_MANAGER_ID;
        use morpheus::mcp_server::ManagerEndpoint;

        if mode == Mode::Ask {
            return Err("Select Build, Yolo, or Manager to use the external harness.".into());
        }
        let harness = self.primary_harness().clone();
        let workspace = std::path::PathBuf::from(&self.config.cwd);
        let managing = mode == Mode::Manager;
        if let Some(connection) = &self.external_primary
            && connection.harness == harness
            && connection.workspace == workspace
            && connection.manager.is_some() == managing
            && connection
                .manager
                .as_ref()
                .is_none_or(morpheus::mcp_server::ManagerEndpoint::is_active)
            && connection.live.is_alive()
        {
            return Ok((connection.live.clone(), harness, workspace));
        }
        self.external_primary = None;
        let manager = managing
            .then(|| {
                let store = self
                    .session_store
                    .clone()
                    .ok_or_else(|| std::io::Error::other("The chat session is unavailable."))?;
                ManagerEndpoint::bind_for_session(
                    agent_runtime().handle(),
                    self.coworkers.clone(),
                    PRIMARY_MANAGER_ID,
                    morpheus::mcp_server::ManagerHistory::new(
                        store,
                        self.session.id.clone(),
                        "primary".into(),
                    ),
                )
            })
            .transpose()
            .map_err(|error| error.to_string())?;
        let registration = manager
            .as_ref()
            .map(ManagerEndpoint::registration)
            .transpose()
            .map_err(|error| error.to_string())?;
        let resume = self
            .session
            .execution
            .primary_binding(&workspace)
            .map(str::to_owned);
        let live = ExternalPrimary::open(
            &harness,
            resume,
            workspace.clone(),
            registration,
            self.session.execution.native_workspace().is_some(),
        )?;
        self.external_primary = Some(PrimaryExternalConnection {
            harness: harness.clone(),
            workspace: workspace.clone(),
            manager,
            live: live.clone(),
        });
        Ok((live, harness, workspace))
    }

    pub(super) fn run_turn(&mut self, mut input: TurnInput, cx: &mut Context<Self>) {
        if let Some(message) = self.remote_station_message() {
            self.toast(
                Toast::new(message, ToastVariant::Warning)
                    .title("Station")
                    .duration(std::time::Duration::from_secs(5)),
                cx,
            );
            return;
        }
        let config = self.config.clone();
        let context = self.context.clone();
        let session_id = self.session.id.clone();
        let is_agent_pane = self.is_agent_pane;
        let usage_session = session_id.clone();
        let selected_mode = match &input {
            TurnInput::Composer { mode, .. } => *mode,
            TurnInput::GitHub { mode, .. } => *mode,
        };
        let coworker = match &mut input {
            TurnInput::Composer { coworker, .. } => coworker.take(),
            TurnInput::GitHub { .. } => None,
        };
        let (registry, coworker_id, coworker_label) = if let Some(coworker) = &coworker {
            let (registry, id, label) = coworker.workspace();
            (registry, Some(id), Some(label))
        } else if is_agent_pane {
            let id = cx.entity_id().as_u64();
            (
                self.coworkers.clone(),
                Some(id),
                self.coworkers.coworker_label(id),
            )
        } else {
            (self.coworkers.clone(), None, None)
        };
        if !is_agent_pane {
            self.sync_coworkers(cx);
        }
        let external = (!is_agent_pane
            && selected_mode != Mode::Command
            && *self.primary_harness() != PrimaryHarness::Morpheus)
            .then(|| self.prepare_external(selected_mode));
        let external_start = external
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .map(|_| self.session.messages.len());
        let external_picks = external
            .as_ref()
            .and_then(|prepared| prepared.as_ref().ok())
            .map(|(_, _, workspace)| self.session.execution.primary_config_picks(workspace))
            .unwrap_or_default();
        let rewind = external
            .as_ref()
            .and_then(|prepared| prepared.as_ref().ok())
            .and_then(|(_, harness, _)| self.session.execution.primary_rewind_for_turn(harness));
        if matches!(rewind, Some(PrimaryRewind::Summary { .. }))
            && let Some(store) = &self.session_store
        {
            store.save_session_async(&self.session);
        }
        let dispatching_report = matches!(input, TurnInput::GitHub { .. });
        let has_report =
            dispatching_report || context.as_deref().is_some_and(issues::has_report_context);
        let queued_input = (!has_report
            && selected_mode != Mode::Command
            && coworker.is_none()
            && external.is_none())
        .then(QueuedInput::default);
        let session_lease = self.session_store.clone();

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
            question: None,
            activity: AgentActivity::Working,
            stopping: false,
            mode: selected_mode,
            queued_input: queued_input.clone(),
            config: config.clone(),
            reply: ReplyAttempt::new(),
            coworker,
            external_start,
        });
        self.prompt.update(cx, |prompt, cx| {
            prompt.set_busy(true, cx);
            prompt.set_queueable(true, queued_input.as_ref().map(|_| selected_mode), cx);
        });
        self.pump_queue(cx);

        let worker = async move {
            let (text, images) = match input {
                TurnInput::Composer { text, images, .. } => (text, images),
                TurnInput::GitHub { report, .. } => {
                    let text = if external.is_some() {
                        report.external_input(selected_mode)
                    } else {
                        report.evidence
                    };
                    (text, Vec::new())
                }
            };
            if let Some(external) = external {
                match external {
                    Ok((connection, harness, workspace)) => {
                        let outcome = connection
                            .run(
                                ExternalPrompt {
                                    text,
                                    images,
                                    picks: external_picks,
                                    mode: selected_mode,
                                    rewind,
                                },
                                perm_rx,
                                answer_rx,
                                stop,
                                event_tx.clone(),
                            )
                            .await;
                        let _ = event_tx.send(HarnessEvent::ExternalPrimaryDone {
                            session_id,
                            harness,
                            workspace,
                            binding: outcome.session_id,
                            output: outcome.output,
                            stop_reason: outcome.stop_reason,
                            model: connection.metadata().model.clone(),
                        });
                    }
                    Err(message) => {
                        let _ = event_tx.send(HarnessEvent::Error {
                            message,
                            context: None,
                            checkup_verdict: None,
                        });
                    }
                }
                return;
            }
            // The harness takes ownership of its context. Copy it on the
            // agent runtime so opening a turn does not copy it on the UI thread.
            let context = context.map(Arc::unwrap_or_clone);
            if selected_mode == morpheus::harness::Mode::Command {
                morpheus::harness::command::run(text, config.cwd.clone(), context, event_tx, stop)
                    .await;
                return;
            }
            let mut assembly = config.assembly(selected_mode, context, Some(session_id.clone()));
            // Attached images ride the user turn (transport-only); the harness
            // moves them onto the context manager at loop start.
            assembly.user_images = images;
            assembly
                .disabled_tools
                .extend(UNAVAILABLE_TOOLS.iter().map(ToString::to_string));
            if has_report && assembly.model.as_deref() != Some("auto") {
                assembly.summarization_models.clear();
            }
            if is_agent_pane {
                assembly.as_pane = true;
                assembly.own_coworker_id = coworker_label;
                assembly.disabled_tools =
                    morpheus::coordinator::policy::pane_disabled_tools(&assembly.disabled_tools);
            }

            let assembled = tokio::select! {
                biased;
                _ = cancel_assembly.notified() => return,
                result = assemble(assembly, &event_tx) => result,
            };
            let mut harness = match assembled {
                Ok(harness) => harness.with_hooks(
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
            if has_report {
                harness = issues::guard_harness(harness, dispatching_report);
            }
            run_assembled_loop(
                &mut harness,
                &text,
                event_tx,
                answer_rx,
                perm_rx,
                stop,
                queued_input,
            )
            .await;
        };
        let worker = agent_runtime().spawn(async move {
            let _session_lease = session_lease;
            match coworker_id {
                Some(id) => registry.run_pane(id, worker).await,
                None => registry.run(worker).await,
            }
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
                chat.finish_turn(None, Some(error.to_owned()), false, cx);
            });
        })
        .detach();
    }

    pub(crate) fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(compaction) = &mut self.compaction {
            compaction.stopping = true;
            compaction.cancel.notify_one();
        }
        self.prompt
            .update(cx, |prompt, cx| prompt.set_queueable(false, None, cx));
        let had_attention = self.attention().is_some();
        self.clear_queue();
        if let Some(turn) = &mut self.turn {
            turn.stopping = true;
            turn.approval = None;
            if let Some(rejection) = turn
                .question
                .take()
                .and_then(|form| form.native_rejection())
            {
                let _ = turn.answer.send(Err(rejection));
            }
            turn.request_stop();
            if had_attention {
                cx.emit(AttentionChanged);
            }
        }
        cx.notify();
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
            cx.emit(AttentionChanged);
            cx.notify();
        }
    }

    pub(crate) fn external_primary_snapshot_key(&self) -> Option<PrimarySnapshotKey> {
        if self.session.execution.primary_mode == Some(Mode::Command) {
            return None;
        }
        let harness = self.session.execution.primary_harness.clone();
        if !matches!(harness, PrimaryHarness::External { .. }) {
            return None;
        }
        Some(PrimarySnapshotKey {
            session_id: self.session.id.clone(),
            harness,
            workspace: std::path::PathBuf::from(&self.config.cwd),
        })
    }

    pub(crate) fn external_primary_focused(&self, cx: &gpui::App) -> bool {
        self.focused_chat_agent(cx).is_none()
            && matches!(
                self.session.execution.primary_harness,
                PrimaryHarness::External { .. }
            )
            && self.session.execution.primary_mode != Some(Mode::Command)
    }

    pub(crate) fn ensure_external_primary_snapshot(&mut self, cx: &mut Context<Self>) {
        if !self.external_primary_focused(cx) {
            return;
        }
        let Some(key) = self.external_primary_snapshot_key() else {
            return;
        };
        if self
            .external_primary_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.key == key)
            || self.external_primary_snapshot_loading.as_ref() == Some(&key)
        {
            return;
        }
        if self.external_primary.as_ref().is_some_and(|live| {
            live.harness == key.harness && live.workspace == key.workspace && live.live.is_alive()
        }) {
            return;
        }
        let PrimaryHarness::External { agent, transport } = &key.harness else {
            return;
        };
        let agent = agent.clone();
        let transport = *transport;
        let resume = self
            .session
            .execution
            .primary_binding(&key.workspace)
            .map(str::to_owned);
        self.external_primary_snapshot_loading = Some(key.clone());
        let cwd = key.workspace.clone();
        let event_key = key;
        let chat = cx.entity().downgrade();
        let task = agent_runtime().spawn(async move {
            match transport {
                morpheus::session::execution::AgentTransport::Native => {
                    morpheus_agents::opencode::snapshot(&agent, resume, cwd).await
                }
                morpheus::session::execution::AgentTransport::Acp => {
                    morpheus_agents::acp::session_snapshot_acp(&agent, resume, cwd).await
                }
            }
        });
        cx.spawn(async move |_, cx| {
            let result = task.await;
            let (commands, options, error) = match result {
                Ok(Ok(snapshot)) => (snapshot.commands, snapshot.config_options, None),
                Ok(Err(err)) => (Vec::new(), Vec::new(), Some(err)),
                Err(err) => (Vec::new(), Vec::new(), Some(format!("{err}"))),
            };
            let _ = chat.update(cx, |chat, cx| {
                let was_loading = chat.external_primary_snapshot_loading.as_ref() == Some(&event_key);
                if was_loading {
                    chat.external_primary_snapshot_loading = None;
                }
                let current = chat.external_primary_snapshot_key().as_ref() == Some(&event_key);
                if was_loading && chat.external_primary_focused(cx) && (!current || error.is_some()) {
                    chat.prompt
                        .update(cx, |prompt, _| prompt.cancel_pending_catalog());
                }
                if current {
                    chat.external_primary_snapshot = Some(PrimaryExternalSnapshot {
                        key: event_key.clone(),
                        metadata: Arc::new(ExternalMetadata::from_snapshot(commands, options)),
                    });
                }
                if current && let Some(err) = error {
                    let agent = match &event_key.harness {
                        PrimaryHarness::External { agent, .. } => agent.clone(),
                        _ => String::new(),
                    };
                    log::warn!(target: "morpheus::gui", "command list for {agent} unavailable: {err}");
                }
                chat.refresh_native_commands(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_agent_event(&mut self, event: HarnessEvent, cx: &mut Context<Self>) -> bool {
        let Some(turn) = &mut self.turn else {
            return true;
        };
        match event {
            HarnessEvent::Token { text } => {
                let previous_len = self.session.messages.len();
                if turn.reply.append(&text, &mut self.session) == ReplyEffect::Unchanged {
                    return false;
                }
                turn.activity = AgentActivity::Working;
                let index = turn.reply.message_index(&self.session);
                self.reply_changed(index, previous_len);
                self.stream_redraw.schedule(cx);
                return false;
            }
            HarnessEvent::BeginAssistant => {
                let index = turn.reply.message_index(&self.session);
                turn.reply.begin(&mut self.session);
                if let Some(index) = index {
                    self.transcript.get_mut().invalidate(index);
                    self.stream_redraw.schedule(cx);
                }
                return false;
            }
            HarnessEvent::ClearAssistant => {
                turn.reply.retry();
                self.stream_redraw.schedule(cx);
                return false;
            }
            HarnessEvent::Reasoning { text } => {
                let previous_len = self.session.messages.len();
                if turn.reply.reasoning(&text, &mut self.session) == ReplyEffect::Unchanged {
                    return false;
                }
                turn.activity = AgentActivity::Pondering;
                let index = turn.reply.message_index(&self.session);
                self.reply_changed(index, previous_len);
                self.stream_redraw.schedule(cx);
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
                    cx.emit(AttentionChanged);
                }
            }
            HarnessEvent::Toast { message, variant } => {
                let variant = match variant {
                    HarnessToastVariant::Info => toast::ToastVariant::Info,
                    HarnessToastVariant::Success => toast::ToastVariant::Success,
                    HarnessToastVariant::Warning => toast::ToastVariant::Warning,
                    HarnessToastVariant::Error => toast::ToastVariant::Error,
                };
                cx.emit(ToastRequested(
                    Toast::new(message, variant).duration(std::time::Duration::from_secs(8)),
                ));
                return false;
            }
            HarnessEvent::QuestionRequest { questions } => {
                if !turn.stopping {
                    self.next_approval += 1;
                    turn.question = Some(super::question::Form::new(
                        self.next_approval,
                        questions,
                        cx,
                    ));
                    cx.emit(AttentionChanged);
                }
            }
            HarnessEvent::NativeQuestionRequest {
                questions,
                allow_custom,
            } => {
                if !turn.stopping {
                    self.next_approval += 1;
                    turn.question = Some(super::question::Form::native(
                        self.next_approval,
                        questions,
                        &allow_custom,
                        cx,
                    ));
                    cx.emit(AttentionChanged);
                }
            }
            HarnessEvent::NativeQuestionClosed => {
                if turn.question.as_ref().is_some_and(|form| form.native) {
                    self.native_question_return_focus = turn.question.take().map(|form| form.focus);
                    cx.emit(AttentionChanged);
                }
            }
            HarnessEvent::ToolCall {
                tool,
                input,
                call_ref,
            } => {
                // A tool call ends the attempt: a retried partial whose
                // replacement arrived as this call is discarded now.
                let index = turn.reply.message_index(&self.session);
                let previous_len = self.session.messages.len();
                turn.reply.tool_call(&mut self.session);
                turn.activity = AgentActivity::for_tool(&tool);
                self.reply_changed(index, previous_len);
                if tool == tool_render::SUBAGENT {
                    self.subagents.start(&input, call_ref.clone());
                }
                let index = self.session.messages.len();
                tool_render::record(&mut self.session.messages, tool, input, call_ref);
                self.index_message(index);
                self.tool_index
                    .add_message(index, &self.session.messages[index]);
            }
            HarnessEvent::ExternalToolUpdate {
                call_ref,
                tool,
                input,
                output,
            } => {
                if let Some(location) =
                    self.tool_index
                        .find_running(&self.session.messages, Some(&call_ref), None)
                {
                    let part = location.get_mut(&mut self.session.messages);
                    let changed_kind =
                        tool_render::is_bash(&part.tool) != tool_render::is_bash(&tool);
                    part.tool = tool;
                    if let Some(input) = input {
                        part.input = input;
                    }
                    if let Some(output) = output {
                        part.output = Some(output);
                    }
                    if changed_kind {
                        self.tool_index = super::tool_index::ToolIndex::new(&self.session.messages);
                    }
                    self.transcript.get_mut().invalidate(location.0);
                }
            }
            HarnessEvent::ToolResult { output, call_ref } => {
                turn.activity = AgentActivity::Working;
                self.complete_tool(call_ref.as_deref(), Ok(output));
            }
            HarnessEvent::ToolError { error, call_ref } => {
                turn.activity = AgentActivity::Working;
                self.complete_tool(call_ref.as_deref(), Err(error));
            }
            HarnessEvent::ToolDiagnostics { tool, notes } => {
                if let Some(location) =
                    self.tool_index
                        .find_running(&self.session.messages, None, Some(&tool))
                {
                    location.get_mut(&mut self.session.messages).lsp_notes = Some(notes);
                    self.transcript.get_mut().invalidate(location.0);
                }
            }
            event @ (HarnessEvent::ToolOutput { .. } | HarnessEvent::SubagentEvent { .. }) => {
                self.handle_tool_stream(event, true, cx);
                return false;
            }
            HarnessEvent::UserMessageInjected { text } => {
                self.finish_reply();
                if let Some(turn) = &mut self.turn {
                    turn.reply.reset();
                }
                self.acknowledge_request(&text, cx);
            }
            HarnessEvent::ContextItemRecorded {
                item_id,
                user,
                call_item_id,
                tool_name,
                compaction,
            } => {
                if !compaction {
                    let message = if let Some(call_id) = call_item_id {
                        self.session
                            .ctx_ids
                            .iter()
                            .find(|(_, ids)| ids.contains(&call_id))
                            .map(|(id, _)| id.clone())
                    } else if let Some(tool) = tool_name {
                        self.tool_index
                            .find_running(&self.session.messages, None, Some(&tool))
                            .map(|location| self.session.messages[location.0].id.clone())
                    } else if user {
                        self.session
                            .messages
                            .last()
                            .filter(|message| message.role == MessageRole::User)
                            .map(|message| message.id.clone())
                    } else {
                        turn.reply.streaming_message_id().cloned()
                    };
                    if let Some(message) = message {
                        let items = self.session.ctx_ids.entry(message).or_default();
                        if !items.contains(&item_id) {
                            items.push(item_id);
                        }
                    }
                }
                return false;
            }
            HarnessEvent::ContextSnapshot { context } => {
                self.persist(Some(context));
                return false;
            }
            HarnessEvent::ExternalPrimaryMetadata => {
                self.refresh_native_commands(cx);
            }
            HarnessEvent::ExternalPrimaryDone {
                session_id,
                harness,
                workspace,
                binding,
                output,
                stop_reason,
                model,
            } => {
                if session_id != self.session.id {
                    return false;
                }
                // The marker can be missing if a later terminal event lands
                // after a queued turn consumed it. The turn is still over:
                // finish it, or the prompt stays busy forever.
                let start = turn.external_start;
                let turn_mode = turn.mode;
                #[cfg(feature = "speak")]
                let stopping = turn.stopping;
                let coworker = turn.coworker.take();
                self.finish_reply();
                if let (Some(start), PrimaryHarness::External { agent, .. }) = (start, &harness) {
                    if stop_reason != "error"
                        && !output.trim().is_empty()
                        && !self.session.messages.iter().skip(start).any(|message| {
                            message.role == MessageRole::Assistant
                                && message
                                    .parts
                                    .iter()
                                    .any(|part| matches!(part, Part::Text(_)))
                        })
                    {
                        self.push_text(MessageRole::Assistant, output.clone());
                    }
                    for message in self.session.messages.iter_mut().skip(start) {
                        if message.role == MessageRole::Assistant {
                            message.agent = Some(agent.clone());
                            message.model.clone_from(&model);
                        }
                    }
                    #[cfg(feature = "speak")]
                    if !stopping && !matches!(stop_reason.as_str(), "error" | "cancelled") {
                        self.prepare_audio(start, None, cx);
                    }
                }
                if let Some(binding) = binding {
                    let source_changed = (self.session.execution.primary_binding(&workspace)
                        != Some(binding.as_str()))
                    .then(|| morpheus::session::native_history::Source::from_harness(&harness))
                    .flatten();
                    self.session
                        .execution
                        .bind_external(harness, workspace, binding);
                    if let Some(source) = source_changed {
                        cx.emit(super::NativeBindingChanged(source));
                    }
                }
                if let Some(coworker) = coworker {
                    use morpheus::harness::agent_coworkers::{
                        AgentCoworkerReport, AgentCoworkerTurnEnd,
                    };
                    coworker.complete(AgentCoworkerReport::new(
                        if stop_reason == "error" {
                            Err(output.clone())
                        } else {
                            Ok(output.clone())
                        },
                        AgentCoworkerTurnEnd::parse(&stop_reason),
                    ));
                }
                if !matches!(stop_reason.as_str(), "error" | "cancelled")
                    && turn_mode == Mode::Manager
                    && self.prompt.read(cx).main_mode() == Mode::Manager
                    && self
                        .external_primary
                        .as_ref()
                        .and_then(PrimaryExternalConnection::manager_discovery)
                        == Some(false)
                {
                    cx.emit(ToastRequested(
                        Toast::new(
                            "The harness did not discover the Manager tools during this turn.",
                            toast::ToastVariant::Warning,
                        )
                        .title("Primary harness"),
                    ));
                }
                if let Some(session_id) = self.background_issue_log.take() {
                    let header = match stop_reason.as_str() {
                        "error" => "Error",
                        "cancelled" => "Stopped",
                        _ => "Done",
                    };
                    let _ = morpheus::github::issues::append_background_log(
                        &session_id,
                        &format!("=== {header} ===\n{output}"),
                    );
                }
                self.finish_turn(
                    None,
                    (stop_reason == "error").then_some(output),
                    stop_reason != "error",
                    cx,
                );
                return true;
            }
            HarnessEvent::Done {
                context,
                checkup_verdict,
            } => {
                if let Some(verdict) = checkup_verdict.filter(|v| v.contains("not-terminated")) {
                    cx.emit(ToastRequested(
                        Toast::new(verdict, toast::ToastVariant::Info).title("Termination checkup"),
                    ));
                }
                let mode = turn.mode;
                let config = turn.config.clone();
                let stopping = turn.stopping;
                self.finish_reply();
                let streamed_text = self
                    .turn
                    .as_ref()
                    .and_then(|turn| turn.reply.message_index(&self.session))
                    .is_some_and(|index| {
                        self.session.messages[index]
                            .parts
                            .iter()
                            .any(|part| matches!(part, Part::Text(_)))
                    });
                if mode != Mode::Command && !streamed_text
                    && let Some(ContextItem::Closure { content, .. }) = context.items.back()
                    && !content.trim().is_empty()
                    && !self.session.messages.last().is_some_and(|message| message.role == MessageRole::Assistant
                        && matches!(message.parts.first(), Some(morpheus::types::Part::Text(part)) if part.text == *content))
                {
                    self.push_text(MessageRole::Assistant, content.clone());
                }
                if !stopping && mode != Mode::Command {
                    self.generate_title(&context, config, mode, cx);
                    #[cfg(feature = "speak")]
                    self.prepare_audio(
                        self.session.messages.len().saturating_sub(1),
                        Some(&context),
                        cx,
                    );
                }
                self.finish_turn(Some(context), None, true, cx);
                return true;
            }
            HarnessEvent::Stopped { context } => {
                if !self.is_agent_pane {
                    cx.emit(ToastRequested(
                        Toast::new("Agent loop was stopped.", toast::ToastVariant::Warning)
                            .title("Interrupted")
                            .duration(std::time::Duration::from_secs(3)),
                    ));
                }
                self.finish_turn(Some(context), None, true, cx);
                return true;
            }
            HarnessEvent::Error {
                message,
                context,
                checkup_verdict,
            } => {
                if let Some(verdict) = checkup_verdict.filter(|v| v.contains("not-terminated")) {
                    cx.emit(ToastRequested(
                        Toast::new(verdict, toast::ToastVariant::Info).title("Termination checkup"),
                    ));
                }
                self.finish_turn(context, Some(message), false, cx);
                return true;
            }
            _ => return false,
        }
        cx.notify();
        false
    }

    fn complete_tool(&mut self, call_ref: Option<&str>, result: Result<String, String>) {
        let Some(location) = self
            .tool_index
            .find_running(&self.session.messages, call_ref, None)
        else {
            return;
        };
        let part = location.get_mut(&mut self.session.messages);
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
                if tool_render::is_bash(&part.tool) {
                    tool_render::trim_output(&mut output);
                }
                if part.tool != tool_render::SUBAGENT {
                    part.output = Some(output);
                }
                part.cached_line_count = None;
            }
            Err(error) => part.status = ToolStatus::Failed(error),
        }
        self.tool_index.complete(location, part);
        self.transcript.get_mut().invalidate(location.0);
        if part.tool == tool_render::TODO && todo::is_snapshot(part) {
            let mut newest = true;
            for (index, message) in self
                .session
                .messages
                .iter_mut()
                .enumerate()
                .rev()
                .take_while(|(_, message)| message.role != MessageRole::User)
            {
                for part in &mut message.parts {
                    if let Part::Tool(part) = part
                        && part.tool == tool_render::TODO
                        && todo::is_snapshot(part)
                    {
                        if std::mem::replace(&mut newest, false) {
                            continue;
                        }
                        part.output = None;
                        self.transcript.get_mut().invalidate(index);
                    }
                }
            }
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
                tool if main_turn && tool_render::streams_output(tool) => {
                    let Some(location) = self.tool_index.find_running(
                        &self.session.messages,
                        call_ref.as_deref(),
                        Some(tool),
                    ) else {
                        return;
                    };
                    tool_render::append_output(
                        location.get_mut(&mut self.session.messages),
                        &output,
                    );
                    self.transcript.get_mut().invalidate(location.0);
                    true
                }
                _ => false,
            },
            _ => false,
        };
        if changed {
            self.stream_redraw.schedule(cx);
        }
    }

    fn finish_turn(
        &mut self,
        context: Option<ContextManagerState>,
        error: Option<String>,
        resume_queue: bool,
        cx: &mut Context<Self>,
    ) {
        let had_attention = self.attention().is_some();
        self.finish_reply();
        let stopping = self.turn.take().is_some_and(|mut turn| {
            if let Some(coworker) = turn.coworker.take() {
                coworker.complete(super::coworkers::morpheus_report(
                    context.as_ref(),
                    error.as_deref(),
                    turn.stopping,
                ));
            }
            turn.stopping
        });
        if !self.is_agent_pane && (stopping || error.is_some()) {
            self.coworkers.scope(|| {
                use morpheus::harness::agent_coworkers::{MAIN, cancel_requester};
                cancel_requester(MAIN);
            });
        }
        if had_attention {
            cx.emit(AttentionChanged);
        }
        let interrupted = error.as_deref().unwrap_or("Interrupted");
        self.subagents.interrupt(interrupted);
        for location in self.tool_index.running() {
            self.transcript.get_mut().invalidate(location.0);
        }
        self.tool_index
            .interrupt(&mut self.session.messages, interrupted);
        if let Some(session_id) = self.background_issue_log.take() {
            let body = if stopping {
                format!(
                    "=== Stopped ===\n{}",
                    context
                        .as_ref()
                        .and_then(morpheus::github::issues::final_answer_text)
                        .unwrap_or_else(|| "(stopped without a final answer)".into())
                )
            } else if let Some(error) = error.as_deref() {
                format!("=== Error ===\n{error}")
            } else {
                format!(
                    "=== Done ===\n{}",
                    context
                        .as_ref()
                        .and_then(morpheus::github::issues::final_answer_text)
                        .unwrap_or_else(|| "(no final answer)".into())
                )
            };
            let _ = morpheus::github::issues::append_background_log(&session_id, &body);
        }
        if let Some(error) = error.filter(|_| !stopping) {
            self.error(error);
        }
        self.persist(context);
        self.prompt.update(cx, |prompt, cx| {
            prompt.set_busy(false, cx);
            prompt.set_queueable(false, None, cx);
        });
        self.end_queue_turn(resume_queue && !stopping, cx);
        if !self.is_agent_pane {
            self.coworkers.wake_dispatch();
        }
        cx.notify();
    }
}
