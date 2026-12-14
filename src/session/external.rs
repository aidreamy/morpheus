//! Adapt external agent sessions to the primary chat's turn and permission stream.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, atomic::AtomicBool};

use aiface::connector::ImageBlock;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use morpheus_agents::acp::{self, LivePrompt, McpServer, SessionHandle, TurnOutcome};
use morpheus_agents::events::{AgentCommand, AgentConfigOption, PlanEntryStatus};
use morpheus_agents::events::{
    AgentPermissionOption, PanePermissionAnswer, SubagentEvent, ToolCallStatus, ToolOutputBlock,
};
use morpheus_agents::{opencode, palette};
use morpheus_tools::plan::types::{TodoItem, TodoList, TodoStatus};
use tokio::sync::mpsc;

use crate::harness::{HarnessEvent, Mode, PermissionAction, agent_mode::map_mode_to_agent};

use super::execution::{AgentTransport, PrimaryHarness};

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

#[derive(Clone)]
pub struct ExternalPrimary {
    handle: SessionHandle,
    metadata: Arc<Mutex<Arc<ExternalMetadata>>>,
    expected_session: Arc<Mutex<Option<String>>>,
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
}

pub struct ExternalPrompt {
    pub text: String,
    pub images: Vec<ImageBlock>,
    pub picks: Vec<(String, String)>,
    pub mode: Mode,
}

impl ExternalMetadata {
    pub fn model_option(&self) -> Option<AgentConfigOption> {
        self.options
            .iter()
            .find(|option| {
                !option.values.is_empty()
                    && (option.category.as_deref() == Some("model") || option.id == "model")
            })
            .cloned()
    }
}

impl ExternalPrimary {
    pub fn open(
        harness: &PrimaryHarness,
        resume: Option<String>,
        cwd: PathBuf,
        manager: Option<McpServer>,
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
        })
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
        stop: Arc<AtomicBool>,
        events: mpsc::UnboundedSender<HarnessEvent>,
    ) -> TurnOutcome {
        let ExternalPrompt {
            text,
            images,
            picks,
            mode,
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
        let (chunks, mut updates) = mpsc::unbounded_channel();
        let (permission, permission_rx) = mpsc::unbounded_channel();
        let expected_session = self
            .expected_session
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let turn = self.handle.run_turn_selecting_mode(
            LivePrompt {
                text,
                images,
                picks,
                expected_session,
            },
            move |modes| map_mode_to_agent(mode, modes),
            (mode != Mode::Yolo).then_some(permission_rx),
            stop,
            chunks,
        );
        tokio::pin!(turn);
        let mut pending_permission = None;
        let mut open_tools = HashSet::new();
        let mut plan_revision = 0;
        let _ = events.send(HarnessEvent::BeginAssistant);
        let outcome = loop {
            tokio::select! {
                update = updates.recv() => match update {
                    Some(update) => self.translate(update, &events, &mut open_tools, &mut pending_permission, &mut plan_revision),
                    None => break turn.await,
                },
                answer = approvals.recv(), if pending_permission.is_some() => {
                    let options = pending_permission.take().unwrap_or_default();
                    let _ = permission.send(permission_answer(answer, &options));
                }
                result = &mut turn => break result,
            }
        };
        while let Ok(update) = updates.try_recv() {
            if !matches!(update, SubagentEvent::PermissionRequest { .. }) {
                self.translate(
                    update,
                    &events,
                    &mut open_tools,
                    &mut pending_permission,
                    &mut plan_revision,
                );
            }
        }
        if let Some(id) = &outcome.session_id {
            *self
                .expected_session
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(id.clone());
        }
        outcome
    }

    fn translate(
        &self,
        event: SubagentEvent,
        events: &mpsc::UnboundedSender<HarnessEvent>,
        open_tools: &mut HashSet<String>,
        pending_permission: &mut Option<Vec<AgentPermissionOption>>,
        plan_revision: &mut usize,
    ) {
        let event = match event {
            SubagentEvent::Message { text } => HarnessEvent::Token { text },
            SubagentEvent::Thought { text } => HarnessEvent::Reasoning { text },
            SubagentEvent::ToolCall {
                id,
                title,
                tool,
                raw_input,
                ..
            } => {
                if !open_tools.insert(id.clone()) {
                    return;
                }
                HarnessEvent::ToolCall {
                    tool: tool.unwrap_or(title),
                    input: raw_input.unwrap_or(serde_json::Value::Null),
                    call_ref: Some(format!("external:{id}")),
                }
            }
            SubagentEvent::ToolCallUpdate {
                id,
                status: Some(status @ (ToolCallStatus::Completed | ToolCallStatus::Failed)),
                content,
                raw_output,
                ..
            } => {
                if !open_tools.remove(&id) {
                    return;
                }
                let call_ref = Some(format!("external:{id}"));
                let output = tool_output(content, raw_output);
                match status {
                    ToolCallStatus::Completed => HarnessEvent::ToolResult { output, call_ref },
                    _ => HarnessEvent::ToolError {
                        error: output,
                        call_ref,
                    },
                }
            }
            SubagentEvent::PermissionRequest {
                title,
                raw_input,
                options,
                ..
            } => {
                *pending_permission = Some(options);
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
                *plan_revision += 1;
                let call_ref = Some(format!("morpheus:external-plan:{plan_revision}"));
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
            | SubagentEvent::ConfigOptions { .. }) => {
                self.update_metadata(update);
                HarnessEvent::ExternalPrimaryMetadata
            }
            // The session records its own input and title. The transport uses
            // mode updates to select permissions. Tool rows stay open until
            // the final update supplies their output.
            SubagentEvent::UserMessage { .. }
            | SubagentEvent::UserImage { .. }
            | SubagentEvent::AgentMessage { .. }
            | SubagentEvent::SessionInfo { .. }
            | SubagentEvent::Mode { .. }
            | SubagentEvent::Modes { .. }
            | SubagentEvent::ToolCallUpdate { .. } => return,
            _ => {
                log::debug!("Ignoring an unsupported external primary event");
                return;
            }
        };
        let _ = events.send(event);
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
            SubagentEvent::Commands { mut commands } => {
                for command in &mut commands {
                    command.name = command.name.trim().trim_start_matches('/').to_owned();
                }
                commands.retain(|command| {
                    !command.name.is_empty()
                        && !command
                            .name
                            .contains(|ch: char| ch.is_whitespace() || ch.is_control())
                        && crate::commands::Command::from_name(&command.name.to_ascii_lowercase())
                            .is_none()
                });
                metadata.commands = commands;
            }
            SubagentEvent::ConfigOptions { options } => metadata.options = options,
            _ => {}
        }
    }
}

fn tool_output(content: ToolOutputBlock, raw_output: Option<serde_json::Value>) -> String {
    let mut text = content.text;
    if text.is_empty()
        && let Some(raw) = raw_output
    {
        text = match raw {
            serde_json::Value::String(text) => text,
            value => value.to_string(),
        };
    }
    let Some(diff) = content.diff else {
        return text;
    };
    if let Some(unified) = diff.unified {
        if text.is_empty() {
            return unified;
        }
        // Use the edit tool's existing JSON shape. Keep the additional
        // output after the same paragraph boundary used by post-tool hooks.
        let result = serde_json::json!({"diff": unified});
        return format!("{result}\n\n{text}");
    }
    let summary = format!("{}  +{}  −{}", diff.path, diff.added, diff.removed);
    if text.is_empty() {
        summary
    } else {
        format!("{text}\n\n{summary}")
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
