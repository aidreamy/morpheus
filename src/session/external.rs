//! Adapt external agent sessions to the primary chat's turn and permission stream.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, atomic::AtomicBool};

use aiface::connector::ImageBlock;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use morpheus_agents::acp::{self, LivePrompt, McpServer, SessionHandle, TurnOutcome};
use morpheus_agents::events::{AgentCommand, AgentConfigOption, NativeQuestion, PlanEntryStatus};
use morpheus_agents::events::{
    AgentPermissionOption, PanePermissionAnswer, SubagentEvent, ToolCallStatus, ToolOutputBlock,
};
use morpheus_agents::{opencode, palette};
use morpheus_tools::plan::types::{TodoItem, TodoList, TodoStatus};
use morpheus_tools::question::types::{AnswerItem, QuestionItem, QuestionOption, QuestionType};
use tokio::sync::mpsc;

use crate::harness::{HarnessEvent, Mode, PermissionAction, agent_mode::map_mode_to_agent};

/// Marker for a tool that finished without producing any output. The
/// Morpheus harness already uses this wording at its own boundary; an empty
/// external result must never render as a blank row that looks unfinished.
const NO_OUTPUT: &str = "(no output was produced)";

/// Why an open tool call is closed when the turn ends before the harness
/// reports its result. A cancelled or crashed turn must not leave a
/// spinner running in the transcript forever.
const UNREPORTED_RESULT: &str = "The harness ended the turn before it reported this tool's result.";

use super::execution::{AgentTransport, NativeFork, PrimaryHarness, PrimaryRewind};

pub fn harness_catalog() -> Vec<(PrimaryHarness, String)> {
    let mut catalog = vec![(PrimaryHarness::Morpheus, "Morpheus".into())];
    for agent in acp::installed_agents_snapshot() {
        let name = palette::display_name(agent);
        catalog.push((
            PrimaryHarness::External {
                agent: agent.into(),
                transport: AgentTransport::Acp,
            },
            format!("{name} · ACP"),
        ));
        if opencode::is_native(agent) {
            catalog.push((
                PrimaryHarness::External {
                    agent: agent.into(),
                    transport: AgentTransport::Native,
                },
                format!("{name} · Native"),
            ));
        }
    }
    catalog
}

/// A manual compaction scoped to the primary native provider session's
/// workspace (OpenCode and its Kilo fork).
pub struct OpenCodeCompaction {
    backend: opencode::Backend,
    workspace: PathBuf,
    session_id: Option<String>,
    picks: Vec<(String, String)>,
}

impl OpenCodeCompaction {
    pub fn supports(harness: &PrimaryHarness) -> bool {
        matches!(
            harness,
            PrimaryHarness::External {
                agent,
                transport: AgentTransport::Native,
            } if agent.eq_ignore_ascii_case("opencode") || agent.eq_ignore_ascii_case("kilo")
        )
    }

    fn backend(harness: &PrimaryHarness) -> Option<opencode::Backend> {
        let PrimaryHarness::External {
            agent,
            transport: AgentTransport::Native,
        } = harness
        else {
            return None;
        };
        if agent.eq_ignore_ascii_case("kilo") {
            Some(opencode::Backend::Kilo)
        } else if agent.eq_ignore_ascii_case("opencode") {
            Some(opencode::Backend::OpenCode)
        } else {
            None
        }
    }

    /// Resolve a native provider binding without starting a provider session.
    /// Other transports return `None`.
    pub fn for_session(session: &crate::types::Session, workspace: &Path) -> Option<Self> {
        let backend = Self::backend(&session.execution.primary_harness)?;
        Some(Self {
            backend,
            workspace: workspace.to_path_buf(),
            session_id: session
                .execution
                .primary_binding(workspace)
                .map(str::to_owned),
            picks: session.execution.primary_config_picks(workspace),
        })
    }

    pub async fn run(
        self,
        cancel: impl Future<Output = ()>,
    ) -> Result<crate::harness::ManualCompactionOutcome, String> {
        use crate::harness::ManualCompactionOutcome;
        let Some(session_id) = self.session_id else {
            return Ok(ManualCompactionOutcome::NothingToCompact);
        };
        let outcome = opencode::compact_session(
            self.backend,
            &self.workspace,
            &session_id,
            &self.picks,
            cancel,
        )
        .await?;
        Ok(match outcome {
            opencode::CompactionOutcome::Compacted => ManualCompactionOutcome::Compacted,
            opencode::CompactionOutcome::NothingToCompact => {
                ManualCompactionOutcome::NothingToCompact
            }
            opencode::CompactionOutcome::Cancelled => ManualCompactionOutcome::Cancelled,
        })
    }
}

#[derive(Clone)]
pub struct ExternalPrimary {
    handle: SessionHandle,
    metadata: Arc<Mutex<Arc<ExternalMetadata>>>,
    expected_session: Arc<Mutex<Option<String>>>,
    require_bound_session: bool,
    interactive_questions: bool,
}

#[derive(Clone, Default)]
pub struct ExternalMetadata {
    pub model: Option<String>,
    pub model_label: Option<String>,
    pub provider: Option<String>,
    pub provider_label: Option<String>,
    pub reasoning: Option<String>,
    pub commands: Vec<AgentCommand>,
    pub options: Vec<AgentConfigOption>,
    pub usage: Option<(u64, u64)>,
    commands_received: bool,
    options_received: bool,
}

pub struct ExternalPrompt {
    pub text: String,
    pub images: Vec<ImageBlock>,
    pub picks: Vec<(String, String)>,
    pub mode: Mode,
    pub rewind: Option<PrimaryRewind>,
}

impl ExternalMetadata {
    pub fn from_snapshot(commands: Vec<AgentCommand>, options: Vec<AgentConfigOption>) -> Self {
        let mut metadata = Self::default();
        metadata.set_commands(commands);
        metadata.set_options(options);
        metadata
    }

    /// Use the probe catalog until the live session publishes each list.
    pub fn with_snapshot(self: Arc<Self>, snapshot: &Self) -> Arc<Self> {
        if self.commands_received && self.options_received {
            return self;
        }
        let mut metadata = (*self).clone();
        if !metadata.commands_received {
            metadata.commands.clone_from(&snapshot.commands);
        }
        if !metadata.options_received {
            metadata.options.clone_from(&snapshot.options);
        }
        Arc::new(metadata)
    }

    fn set_commands(&mut self, mut commands: Vec<AgentCommand>) {
        for command in &mut commands {
            command.name = command.name.trim().trim_start_matches('/').to_owned();
        }
        commands.retain(|command| {
            !command.name.is_empty()
                && !command
                    .name
                    .contains(|ch: char| ch.is_whitespace() || ch.is_control())
        });
        self.commands = commands;
        self.commands_received = true;
    }

    fn set_options(&mut self, options: Vec<AgentConfigOption>) {
        self.options = options;
        self.options_received = true;
    }
}

impl ExternalPrimary {
    pub fn open(
        harness: &PrimaryHarness,
        resume: Option<String>,
        cwd: PathBuf,
        manager: Option<McpServer>,
        require_bound_session: bool,
    ) -> Result<Self, String> {
        let PrimaryHarness::External { agent, transport } = harness else {
            return Err("Choose an external harness first.".into());
        };
        let handle = match transport {
            AgentTransport::Acp => {
                acp::open_acp_session(agent, resume.clone(), cwd, manager.into_iter().collect())
            }
            AgentTransport::Native => opencode::open_session_with_mcp(
                agent,
                resume.clone(),
                cwd,
                manager.into_iter().collect(),
            ),
        }?;
        Ok(Self {
            handle,
            metadata: Arc::default(),
            expected_session: Arc::new(Mutex::new(resume)),
            require_bound_session,
            interactive_questions: *transport == AgentTransport::Native
                && agent.eq_ignore_ascii_case("opencode"),
        })
    }

    async fn apply_fork(&self, fork: &NativeFork) -> Result<(), String> {
        if !self.handle.matches_cwd(&fork.workspace) {
            return Err("The provider workspace differs from the source workspace.".into());
        }
        let session_id = self
            .handle
            .fork_from(&fork.parent_session_id, &fork.kept_prompts)
            .await?;
        *self
            .expected_session
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(session_id);
        Ok(())
    }

    pub fn is_alive(&self) -> bool {
        self.handle.is_alive()
    }

    pub fn shutdown(&self) {
        self.handle.shutdown();
    }

    pub fn metadata(&self) -> Arc<ExternalMetadata> {
        self.metadata
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub async fn run(
        &self,
        prompt: ExternalPrompt,
        mut approvals: mpsc::UnboundedReceiver<PermissionAction>,
        mut answers: mpsc::UnboundedReceiver<Result<Vec<AnswerItem>, String>>,
        stop: Arc<AtomicBool>,
        events: mpsc::UnboundedSender<HarnessEvent>,
    ) -> TurnOutcome {
        let ExternalPrompt {
            mut text,
            images,
            picks,
            mode,
            rewind,
        } = prompt;
        let images = match images
            .into_iter()
            .map(|image| STANDARD.decode(image.data))
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(images) => images,
            Err(error) => {
                return TurnOutcome {
                    output: format!("Could not read an image attachment: {error}"),
                    stop_reason: "error".into(),
                    session_id: None,
                    failed: true,
                };
            }
        };
        let require_existing_session = match rewind {
            Some(PrimaryRewind::Fork { fork }) => match self.apply_fork(&fork).await {
                Ok(()) => true,
                Err(error) => return fork_failed(&error),
            },
            Some(PrimaryRewind::ForkUnavailable { fork_error }) => return fork_failed(&fork_error),
            Some(PrimaryRewind::Summary { summary }) => {
                text.insert_str(0, &super::rewind::rewind_prompt_block(&summary));
                false
            }
            None => false,
        };
        let (chunks, mut updates) = mpsc::unbounded_channel();
        let (permission, permission_rx) = mpsc::unbounded_channel();
        let expected_session = self
            .expected_session
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let require_existing_session =
            require_existing_session || (self.require_bound_session && expected_session.is_some());
        let turn = self.handle.run_turn_selecting_mode(
            LivePrompt {
                text,
                images,
                picks,
                expected_session,
                require_existing_session,
                interactive_questions: self.interactive_questions,
            },
            move |modes| map_mode_to_agent(mode, modes),
            (mode != Mode::Yolo).then_some(permission_rx),
            stop,
            chunks,
        );
        tokio::pin!(turn);
        let mut external_turn = ExternalTurn::default();
        let mut question = None::<NativeQuestionExchange>;
        let mut question_revision = 0;
        let _ = events.send(HarnessEvent::BeginAssistant);
        let outcome = loop {
            tokio::select! {
                update = updates.recv() => match update {
                    Some(SubagentEvent::NativeQuestion { questions, answer }) => {
                        if question.as_ref().is_some_and(|question| question.answer.is_closed()) {
                            question = None;
                            let _ = events.send(HarnessEvent::NativeQuestionClosed);
                        }
                        question_revision += 1;
                        if self.interactive_questions && question.is_none()
                            && let Some((items, allow_custom)) = native_question_form(questions, question_revision)
                        {
                            let ids = items.iter().map(|item| item.id.clone()).collect();
                            if events.send(HarnessEvent::NativeQuestionRequest {
                                questions: items,
                                allow_custom,
                            }).is_ok() {
                                question = Some(NativeQuestionExchange { ids, answer: answer.into_inner() });
                            }
                        } else {
                            let _ = answer.send(None);
                        }
                    }
                    Some(update) => {
                        if let Some(update) = external_turn.translate(update, &events) {
                            self.update_metadata(update);
                        }
                    }
                    None => break turn.await,
                },
                answer = approvals.recv(), if external_turn.pending_permission.is_some() => {
                    let options = external_turn.pending_permission.take().unwrap_or_default();
                    let _ = permission.send(permission_answer(answer, &options));
                }
                () = async {
                    if let Some(question) = &question {
                        question.answer.closed().await;
                    }
                }, if question.is_some() => {
                    question = None;
                    let _ = events.send(HarnessEvent::NativeQuestionClosed);
                }
                values = answers.recv(), if question.is_some() => {
                    if question.as_ref().is_some_and(|question| question.accepts(&values))
                        && let Some(question) = question.take()
                    {
                        question.submit(values);
                    }
                }
                result = &mut turn => break result,
            }
        };
        if question.take().is_some() {
            let _ = events.send(HarnessEvent::NativeQuestionClosed);
        }
        while let Ok(update) = updates.try_recv() {
            if !matches!(
                update,
                SubagentEvent::PermissionRequest { .. } | SubagentEvent::NativeQuestion { .. }
            ) && let Some(update) = external_turn.translate(update, &events)
            {
                self.update_metadata(update);
            }
        }
        // The turn is over. Any call the harness announced but never closed
        // would keep its row spinning in the transcript; close them here,
        // whatever ended the turn (idle, cancel, error).
        external_turn.finish(&events);
        if let Some(id) = &outcome.session_id {
            *self
                .expected_session
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(id.clone());
        }
        outcome
    }

    fn update_metadata(&self, update: SubagentEvent) {
        let mut snapshot = self
            .metadata
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let metadata = Arc::make_mut(&mut snapshot);
        match update {
            SubagentEvent::SessionModel {
                model,
                model_label,
                provider,
                provider_label,
                reasoning,
            } => {
                metadata.model = model;
                metadata.model_label = model_label;
                metadata.provider = provider;
                metadata.provider_label = provider_label;
                metadata.reasoning = reasoning;
            }
            SubagentEvent::Usage {
                context_window,
                tokens_in_context,
            } => {
                metadata.usage =
                    (context_window > 0).then_some((tokens_in_context, context_window));
            }
            SubagentEvent::Commands { commands } => metadata.set_commands(commands),
            SubagentEvent::ConfigOptions { options } => metadata.set_options(options),
            _ => {}
        }
    }
}

/// Per-turn translation state: the calls still waiting for a terminal update
/// and the permission request awaiting an answer.
///
/// Kept separate from the live session handle so the translation contract -
/// every announced call is closed exactly once - is testable without a
/// transport.
#[derive(Default)]
struct ExternalTurn {
    open_tools: HashMap<String, ExternalTool>,
    pending_permission: Option<Vec<AgentPermissionOption>>,
    plan_revision: usize,
}

impl ExternalTurn {
    /// Convert one transport event into at most one harness event.
    ///
    /// Metadata events are returned to the caller, which owns the shared
    /// metadata snapshot; everything else is sent on `events`.
    fn translate(
        &mut self,
        event: SubagentEvent,
        events: &mpsc::UnboundedSender<HarnessEvent>,
    ) -> Option<SubagentEvent> {
        let event = match event {
            SubagentEvent::Message { text } => HarnessEvent::Token { text },
            SubagentEvent::Thought { text } => HarnessEvent::Reasoning { text },
            SubagentEvent::ToolCall {
                id,
                title,
                kind,
                tool,
                raw_input,
                status,
                result,
                ..
            } => {
                if self.open_tools.contains_key(&id) {
                    return None;
                }
                let (content, raw_output) = result.map_or_else(
                    || (ToolOutputBlock::default(), None),
                    |result| (result.content, result.raw_output),
                );
                let call = ExternalTool {
                    kind,
                    title,
                    name: tool,
                    input: raw_input.unwrap_or(serde_json::Value::Null),
                    content,
                    raw_output,
                    terminal_output: String::new(),
                };
                let call_ref = format!("external:{id}");
                let _ = events.send(HarnessEvent::ToolCall {
                    tool: call.display_tool(),
                    input: call.input.clone(),
                    call_ref: Some(call_ref.clone()),
                });
                if is_terminal(status) {
                    call.finish(call_ref, status)
                } else {
                    self.open_tools.insert(id, call);
                    return None;
                }
            }
            SubagentEvent::ToolCallUpdate {
                id,
                status,
                title,
                content,
                raw_output,
                properties,
                output_delta,
                ..
            } => {
                let call = self.open_tools.get_mut(&id)?;
                let previous_tool = call.display_tool();
                if let Some(title) = title {
                    call.title = title;
                }
                let mut updated_input = false;
                if let Some(properties) = properties {
                    if let Some(kind) = properties.kind {
                        call.kind = kind;
                    }
                    if let Some(tool) = properties.tool {
                        call.name = Some(tool);
                    }
                    if let Some(input) = properties.raw_input
                        && input != call.input
                    {
                        call.input = input;
                        updated_input = true;
                    }
                }
                if let Some(content) = content {
                    call.content = content;
                }
                if raw_output.is_some() {
                    call.raw_output = raw_output;
                }
                if let Some(delta) = &output_delta {
                    call.append_output(delta);
                }

                let call_ref = format!("external:{id}");
                let tool = call.display_tool();
                if updated_input || tool != previous_tool || output_delta.is_some() {
                    let _ = events.send(HarnessEvent::ExternalToolUpdate {
                        call_ref: call_ref.clone(),
                        tool,
                        input: updated_input.then(|| call.input.clone()),
                        output: output_delta.map(|_| call.terminal_output.clone()),
                    });
                }
                let status = status.filter(|status| is_terminal(*status))?;
                self.open_tools.remove(&id)?.finish(call_ref, status)
            }
            SubagentEvent::PermissionRequest {
                title,
                raw_input,
                options,
                ..
            } => {
                self.pending_permission = Some(options);
                HarnessEvent::PermissionRequest {
                    tool: title.clone(),
                    description: title,
                    args: raw_input.map_or_else(String::new, |value| value.to_string()),
                }
            }
            SubagentEvent::Plan { entries } => {
                let list = TodoList {
                    items: entries
                        .into_iter()
                        .enumerate()
                        .map(|(index, entry)| TodoItem {
                            id: (index + 1).to_string(),
                            description: entry.content,
                            status: match entry.status {
                                PlanEntryStatus::InProgress => TodoStatus::InProgress,
                                PlanEntryStatus::Completed => TodoStatus::Completed,
                                PlanEntryStatus::Pending | PlanEntryStatus::Unknown => {
                                    TodoStatus::Pending
                                }
                            },
                            depends_on: Vec::new(),
                        })
                        .collect(),
                };
                self.plan_revision += 1;
                let call_ref = Some(format!("morpheus:external-plan:{}", self.plan_revision));
                let _ = events.send(HarnessEvent::ToolCall {
                    tool: "plan_todo_write".into(),
                    input: serde_json::Value::Null,
                    call_ref: call_ref.clone(),
                });
                HarnessEvent::ToolResult {
                    output: serde_json::json!({ "list": list }).to_string(),
                    call_ref,
                }
            }
            update @ (SubagentEvent::SessionModel { .. }
            | SubagentEvent::Usage { .. }
            | SubagentEvent::Commands { .. }
            | SubagentEvent::ConfigOptions { .. }) => return Some(update),
            // The session records its own input and title. The transport uses
            // mode updates to select permissions. Tool rows stay open until
            // the final update supplies their output.
            SubagentEvent::UserMessage { .. }
            | SubagentEvent::UserImage { .. }
            | SubagentEvent::AgentMessage { .. }
            | SubagentEvent::SessionInfo { .. }
            | SubagentEvent::Mode { .. }
            | SubagentEvent::Modes { .. } => return None,
            _ => {
                log::debug!("Ignoring an unsupported external primary event");
                return None;
            }
        };
        let _ = events.send(event);
        None
    }

    /// Close every call the turn left open. The frontends bind results to
    /// open rows by `call_ref`, so this is the only thing that stops a row
    /// (and its spinner) after a cancelled or unreported turn.
    fn finish(&mut self, events: &mpsc::UnboundedSender<HarnessEvent>) {
        self.pending_permission = None;
        for (id, _) in self.open_tools.drain() {
            let _ = events.send(HarnessEvent::ToolError {
                error: UNREPORTED_RESULT.to_string(),
                call_ref: Some(format!("external:{id}")),
            });
        }
    }
}

struct ExternalTool {
    kind: morpheus_agents::events::ToolKind,
    title: String,
    name: Option<String>,
    input: serde_json::Value,
    content: ToolOutputBlock,
    raw_output: Option<serde_json::Value>,
    terminal_output: String,
}

impl ExternalTool {
    fn display_tool(&self) -> String {
        use morpheus_agents::events::ToolKind;

        if self.content.diff.is_some() {
            return "edit".into();
        }
        match (self.kind, self.name.as_deref()) {
            (ToolKind::Edit, Some("write" | "fs_write" | "write_file" | "create_file")) => {}
            (ToolKind::Edit, _) => return "edit".into(),
            (ToolKind::Execute, _)
                if self.input["command"].is_string()
                    || matches!(self.name.as_deref(), Some("exec_command" | "bash_run")) =>
            {
                return "bash".into();
            }
            _ => {}
        }
        self.name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .or_else(|| (!self.title.trim().is_empty()).then_some(self.title.as_str()))
            .unwrap_or("tool")
            .to_owned()
    }

    fn append_output(&mut self, delta: &str) {
        // The terminal output can be unbounded. Keep the same tail size as
        // the desktop shell card so the turn does not retain unlimited logs.
        const MAX_OUTPUT: usize = 32 * 1024;
        self.terminal_output.push_str(delta);
        let excess = self.terminal_output.len().saturating_sub(MAX_OUTPUT);
        if excess > 0 {
            let start = self.terminal_output.ceil_char_boundary(excess);
            self.terminal_output.drain(..start);
        }
    }

    fn finish(self, call_ref: String, status: ToolCallStatus) -> HarnessEvent {
        let call_ref = Some(call_ref);
        let output = tool_output(self.content, self.raw_output, self.terminal_output);
        if status == ToolCallStatus::Completed {
            HarnessEvent::ToolResult { output, call_ref }
        } else {
            let error = if output == NO_OUTPUT {
                "The harness reported a failed tool call without details.".to_owned()
            } else {
                output
            };
            HarnessEvent::ToolError { error, call_ref }
        }
    }
}

fn is_terminal(status: ToolCallStatus) -> bool {
    matches!(status, ToolCallStatus::Completed | ToolCallStatus::Failed)
}

pub(super) fn tool_output(
    content: ToolOutputBlock,
    raw_output: Option<serde_json::Value>,
    terminal_output: String,
) -> String {
    let mut text = if !content.text.trim().is_empty() {
        content.text
    } else if !terminal_output.is_empty() {
        terminal_output
    } else {
        match raw_output {
            Some(serde_json::Value::String(text)) => text,
            Some(value) => value.to_string(),
            None => String::new(),
        }
    };

    let mut patches = Vec::new();
    for diff in content.diff.into_iter().chain(content.additional_diffs) {
        if let Some(unified) = diff.unified {
            patches.push(unified);
        } else {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            use std::fmt::Write as _;
            let _ = write!(text, "{}  +{}  −{}", diff.path, diff.added, diff.removed);
        }
    }
    if patches.is_empty() {
        if text.trim().is_empty() {
            NO_OUTPUT.to_owned()
        } else {
            text
        }
    } else {
        let diff = patches.join("\n");
        if text.is_empty() {
            diff
        } else {
            // Both edit renderers accept the edit result's JSON shape.
            let result = serde_json::json!({ "diff": diff });
            format!("{result}\n\n{text}")
        }
    }
}

/// Give a native rejection the same correlation as a successful answer.
/// This prevents Escape on an already-closed question from declining the next one.
pub fn native_question_rejection(id: &str) -> String {
    format!("Declined question {id}")
}

struct NativeQuestionExchange {
    ids: Vec<String>,
    answer: mpsc::UnboundedSender<Option<Vec<Vec<String>>>>,
}

impl NativeQuestionExchange {
    fn accepts(&self, response: &Option<Result<Vec<AnswerItem>, String>>) -> bool {
        match response {
            Some(Ok(items)) => items.iter().any(|item| self.ids.contains(&item.id)),
            Some(Err(rejection)) => self
                .ids
                .first()
                .is_some_and(|id| native_question_rejection(id) == *rejection),
            None => true,
        }
    }

    fn submit(self, response: Option<Result<Vec<AnswerItem>, String>>) {
        let values = response.and_then(Result::ok).and_then(|items| {
            self.ids
                .iter()
                .map(|id| {
                    let item = items.iter().find(|item| &item.id == id)?;
                    let mut values = item.selected.clone().unwrap_or_default();
                    values.extend(
                        item.answer
                            .as_ref()
                            .filter(|value| !value.trim().is_empty())
                            .cloned(),
                    );
                    Some(values)
                })
                .collect::<Option<Vec<_>>>()
        });
        let _ = self.answer.send(values);
    }
}

fn native_question_form(
    questions: Vec<NativeQuestion>,
    revision: usize,
) -> Option<(Vec<QuestionItem>, Vec<bool>)> {
    if questions.is_empty()
        || questions
            .iter()
            .any(|question| !question.custom && question.options.is_empty())
    {
        return None;
    }
    let (items, custom) = questions
        .into_iter()
        .enumerate()
        .map(|(index, question)| {
            let question_type = if question.options.is_empty() {
                QuestionType::Text
            } else if question.multiple {
                QuestionType::MultiChoice
            } else {
                QuestionType::SingleChoice
            };
            let options = question
                .options
                .into_iter()
                .map(|option| QuestionOption {
                    label: option.label,
                    description: (!option.description.is_empty()).then_some(option.description),
                })
                .collect::<Vec<_>>();
            (
                QuestionItem {
                    id: format!("native-question-{revision}-{index}"),
                    question: question.question,
                    header: (!question.header.is_empty()).then_some(question.header),
                    options: (!options.is_empty()).then_some(options),
                    question_type,
                    multi_select: question.multiple,
                    ..QuestionItem::default()
                },
                question.custom,
            )
        })
        .unzip();
    Some((items, custom))
}

fn fork_failed(error: &str) -> TurnOutcome {
    TurnOutcome {
        output: format!("Could not fork the provider session: {error}"),
        stop_reason: "error".into(),
        session_id: None,
        failed: true,
    }
}

fn permission_answer(
    answer: Option<PermissionAction>,
    options: &[AgentPermissionOption],
) -> PanePermissionAnswer {
    let kind = match answer {
        Some(PermissionAction::Allow) => "allow_always",
        Some(PermissionAction::AllowOnce) => "allow_once",
        Some(PermissionAction::Deny) => "reject_once",
        None => return PanePermissionAnswer::Cancel,
    };
    options
        .iter()
        .find(|option| option.kind == kind)
        .or_else(|| {
            (kind == "allow_always")
                .then(|| options.iter().find(|option| option.kind == "allow_once"))
                .flatten()
        })
        .map_or(PanePermissionAnswer::Cancel, |option| {
            PanePermissionAnswer::Selected(option.id.clone())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use morpheus_agents::events::{AgentPermissionOption, ToolKind};

    #[test]
    fn native_questions_keep_server_order_and_custom_answer_policy() {
        use morpheus_agents::events::NativeQuestionOption;

        let (items, custom) = native_question_form(
            vec![
                NativeQuestion {
                    question: "First?".into(),
                    header: "First".into(),
                    options: vec![NativeQuestionOption {
                        label: "Yes".into(),
                        description: String::new(),
                    }],
                    multiple: false,
                    custom: false,
                },
                NativeQuestion {
                    question: "Second?".into(),
                    header: "Second".into(),
                    options: Vec::new(),
                    multiple: false,
                    custom: true,
                },
            ],
            3,
        )
        .unwrap();
        assert_eq!(custom, [false, true]);
        assert_eq!(items[0].question_type, QuestionType::SingleChoice);
        assert_eq!(items[1].question_type, QuestionType::Text);
        let (answer, mut response) = mpsc::unbounded_channel();
        NativeQuestionExchange {
            ids: items.into_iter().map(|item| item.id).collect(),
            answer,
        }
        .submit(Some(Ok(vec![
            AnswerItem {
                id: "native-question-3-1".into(),
                answer: Some("Text".into()),
                selected: None,
            },
            AnswerItem {
                id: "native-question-3-0".into(),
                answer: None,
                selected: Some(vec!["Yes".into()]),
            },
        ])));
        assert_eq!(
            response.try_recv().unwrap(),
            Some(vec![vec!["Yes".to_owned()], vec!["Text".to_owned()]])
        );
    }

    fn tool_call(id: &str, status: ToolCallStatus) -> SubagentEvent {
        SubagentEvent::ToolCall {
            id: id.into(),
            title: "Bash".into(),
            kind: ToolKind::Execute,
            status,
            raw_input: None,
            tool: Some("bash_run".into()),
            result: None,
        }
    }

    fn completion(id: &str, status: ToolCallStatus, text: &str) -> SubagentEvent {
        SubagentEvent::ToolCallUpdate {
            id: id.into(),
            status: Some(status),
            title: None,
            raw_output: None,
            content: Some(ToolOutputBlock {
                text: text.into(),
                skipped: 0,
                diff: None,
                additional_diffs: Vec::new(),
            }),
            properties: None,
            output_delta: None,
        }
    }

    fn drain(rx: &mut mpsc::UnboundedReceiver<HarnessEvent>) -> Vec<HarnessEvent> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    fn translate(
        turn: &mut ExternalTurn,
        event: SubagentEvent,
    ) -> (Vec<HarnessEvent>, Option<SubagentEvent>) {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let metadata = turn.translate(event, &tx);
        drop(tx);
        (drain(&mut rx), metadata)
    }

    #[test]
    fn a_tool_announced_as_completed_is_closed_immediately() {
        let mut turn = ExternalTurn::default();
        let (events, _) = translate(&mut turn, tool_call("t1", ToolCallStatus::Completed));
        assert_eq!(events.len(), 2, "the announcement and its result");
        assert!(
            matches!(events[0], HarnessEvent::ToolCall { ref call_ref, .. } if call_ref.as_deref() == Some("external:t1"))
        );
        assert!(matches!(
            events[1],
            HarnessEvent::ToolResult { ref output, ref call_ref }
                if output == NO_OUTPUT && call_ref.as_deref() == Some("external:t1")
        ));
        assert!(turn.open_tools.is_empty());
    }

    #[test]
    fn a_tool_left_open_is_closed_once_when_the_turn_ends() {
        let mut turn = ExternalTurn::default();
        let (events, _) = translate(&mut turn, tool_call("t1", ToolCallStatus::InProgress));
        assert_eq!(events.len(), 1, "no result until the harness reports one");
        assert_eq!(turn.open_tools.len(), 1);

        let (tx, mut rx) = mpsc::unbounded_channel();
        turn.finish(&tx);
        // A second close cannot emit another result (the set is drained).
        turn.finish(&tx);
        drop(tx);
        let closed = drain(&mut rx);
        assert_eq!(
            closed.len(),
            1,
            "exactly one synthetic result per open call"
        );
        assert!(matches!(
            closed[0],
            HarnessEvent::ToolError { ref error, ref call_ref }
                if error == UNREPORTED_RESULT
                    && call_ref.as_deref() == Some("external:t1")
        ));
    }

    #[test]
    fn a_terminal_update_closes_a_call_exactly_once() {
        let mut turn = ExternalTurn::default();
        translate(&mut turn, tool_call("t1", ToolCallStatus::InProgress));
        let (closed, _) = translate(&mut turn, completion("t1", ToolCallStatus::Completed, "ok"));
        assert_eq!(closed.len(), 1);
        assert!(matches!(
            closed[0],
            HarnessEvent::ToolResult { ref output, .. } if output == "ok"
        ));
        // A duplicate completion from the transport is dropped, not applied
        // to a row that already closed.
        let (duplicate, _) = translate(&mut turn, completion("t1", ToolCallStatus::Failed, "late"));
        assert!(duplicate.is_empty());
        assert!(turn.open_tools.is_empty());
    }

    #[test]
    fn an_empty_tool_result_is_annotated() {
        let mut turn = ExternalTurn::default();
        translate(&mut turn, tool_call("t1", ToolCallStatus::InProgress));
        let (closed, _) = translate(
            &mut turn,
            completion("t1", ToolCallStatus::Completed, "   "),
        );
        assert!(matches!(
            closed[0],
            HarnessEvent::ToolResult { ref output, .. } if output == NO_OUTPUT
        ));
    }

    #[test]
    fn keeps_the_initial_edit_when_completion_only_updates_status() {
        use morpheus_agents::events::{ToolCallResult, ToolDiffSummary};

        let diff = "--- /dev/null\n+++ /tmp/example.txt\n@@ -0,0 +1 @@\n+example\n";
        let mut turn = ExternalTurn::default();
        let (events, _) = translate(
            &mut turn,
            SubagentEvent::ToolCall {
                id: "edit".into(),
                title: "Editing files".into(),
                kind: ToolKind::Edit,
                status: ToolCallStatus::InProgress,
                raw_input: None,
                tool: None,
                result: Some(Box::new(ToolCallResult {
                    content: ToolOutputBlock {
                        diff: Some(ToolDiffSummary {
                            path: "/tmp/example.txt".into(),
                            added: 1,
                            removed: 0,
                            unified: Some(diff.into()),
                        }),
                        ..ToolOutputBlock::default()
                    },
                    raw_output: None,
                })),
            },
        );
        assert!(
            matches!(events.as_slice(), [HarnessEvent::ToolCall { tool, .. }] if tool == "edit")
        );
        let mut complete = completion("edit", ToolCallStatus::Completed, "");
        if let SubagentEvent::ToolCallUpdate { content, .. } = &mut complete {
            *content = None;
        }
        let (events, _) = translate(&mut turn, complete);
        assert!(
            matches!(events.as_slice(), [HarnessEvent::ToolResult { output, .. }] if output == diff)
        );
    }

    #[test]
    fn shell_output_and_late_inputs_are_kept_by_call_id() {
        use morpheus_agents::events::ToolCallProperties;

        let mut turn = ExternalTurn::default();
        translate(&mut turn, tool_call("cmd", ToolCallStatus::Pending));
        translate(&mut turn, tool_call("other", ToolCallStatus::InProgress));
        let (events, _) = translate(
            &mut turn,
            SubagentEvent::ToolCallUpdate {
                id: "cmd".into(),
                status: None,
                title: None,
                raw_output: None,
                content: None,
                properties: Some(Box::new(ToolCallProperties {
                    raw_input: Some(serde_json::json!({"command": "printf example"})),
                    ..ToolCallProperties::default()
                })),
                output_delta: Some("example".into()),
            },
        );
        assert!(matches!(
            events.as_slice(),
            [HarnessEvent::ExternalToolUpdate { call_ref, tool, input: Some(input), output: Some(output) }]
                if call_ref == "external:cmd" && tool == "bash"
                    && input["command"] == "printf example" && output == "example"
        ));
        let (events, _) = translate(&mut turn, completion("cmd", ToolCallStatus::Completed, ""));
        assert!(matches!(
            events.as_slice(),
            [HarnessEvent::ToolResult { call_ref: Some(call_ref), output }]
                if call_ref == "external:cmd" && output == "example"
        ));
        assert!(turn.open_tools.contains_key("other"));
    }

    #[test]
    fn a_blank_tool_name_falls_back_to_the_title() {
        let mut turn = ExternalTurn::default();
        let (events, _) = translate(
            &mut turn,
            SubagentEvent::ToolCall {
                id: "t1".into(),
                title: "Bash".into(),
                kind: ToolKind::Execute,
                status: ToolCallStatus::InProgress,
                raw_input: None,
                tool: Some("   ".into()),
                result: None,
            },
        );
        assert!(matches!(
            events.as_slice(),
            [HarnessEvent::ToolCall { tool, .. }] if tool == "Bash"
        ));
    }

    #[test]
    fn each_plan_snapshot_gets_its_own_call_ref() {
        let mut turn = ExternalTurn::default();
        let plan = || SubagentEvent::Plan {
            entries: Vec::new(),
        };
        let (first, _) = translate(&mut turn, plan());
        let (second, _) = translate(&mut turn, plan());
        assert_eq!(first.len(), 2);
        assert_eq!(second.len(), 2);
        assert_ne!(
            match &first[0] {
                HarnessEvent::ToolCall { call_ref, .. } => call_ref.clone(),
                _ => None,
            },
            match &second[0] {
                HarnessEvent::ToolCall { call_ref, .. } => call_ref.clone(),
                _ => None,
            }
        );
    }

    #[test]
    fn a_permission_request_waits_for_the_next_answer() {
        let mut turn = ExternalTurn::default();
        let (events, _) = translate(
            &mut turn,
            SubagentEvent::PermissionRequest {
                call_id: "p1".into(),
                title: "Run the tests?".into(),
                kind: ToolKind::Execute,
                raw_input: None,
                options: vec![AgentPermissionOption {
                    id: "allow-once".into(),
                    name: "Allow once".into(),
                    kind: "allow_once".into(),
                }],
            },
        );
        assert!(matches!(
            events.as_slice(),
            [HarnessEvent::PermissionRequest { .. }]
        ));
        let options = turn.pending_permission.take().unwrap_or_default();
        assert!(matches!(
            permission_answer(Some(PermissionAction::AllowOnce), &options),
            PanePermissionAnswer::Selected(ref id) if id == "allow-once"
        ));
        turn.finish(&mpsc::unbounded_channel().0);
        assert!(turn.pending_permission.is_none());
    }
}
