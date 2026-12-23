//! Mapping from OpenCode server events to the crate's typed stream.
//!
//! The server streams everything from every session on one endpoint, and its
//! event union grows with every release - so the raw frame arrives here as
//! [`serde_json::Value`] and every field is read defensively. The mapper is
//! *stateful* on purpose:
//!
//! - `message.updated` establishes each message's ROLE, which the part
//!   events do not carry; the user's own prompt echo is therefore filtered
//!   out of a live turn instead of appearing as an assistant message.
//! - text and reasoning stream as `message.part.delta` increments. The full
//!   `message.part.updated` snapshot teaches the part's kind (and ignores
//!   synthetic parts) and reconciles any growth the deltas did not cover, so
//!   the mapper remembers how much of each part it already emitted.
//! - a child session spawned by a tool (such as `task`) streams into the
//!   same timeline. Only the root session ends the turn or reports usage and
//!   fatal errors; a child's frames never enter the turn's report.
//! - a tool call is announced once (`ToolCall`) and patched afterwards
//!   (`ToolCallUpdate`), matching what the ACP path emits. File edits carry
//!   their unified diff in the tool's `metadata`, which is turned into the
//!   same [`ToolDiffSummary`] the ACP path produces.
//!
//! Signals travel separately from display content: a frame can both add
//! timeline content and end the turn (an error), refresh the title, or
//! report a retry.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::api::{self, Part, ToolState};
use crate::events::{
    AgentPermissionOption, PlanEntry, PlanEntryPriority, PlanEntryStatus, SubagentEvent,
    ToolCallProperties, ToolCallResult, ToolCallStatus, ToolDiffSummary, ToolKind, ToolOutputBlock,
};

/// A permission request the turn must answer before the agent continues.
#[derive(Debug, Clone)]
pub struct PermissionNotice {
    pub id: String,
    /// The session the request belongs to. It can be a child session that a
    /// tool (such as `task`) spawned under the turn's session.
    pub session_id: String,
    /// Human-readable summary of what is being asked.
    pub title: String,
    /// The tool category behind the request.
    pub kind: ToolKind,
    /// Raw request metadata for the TUI's detail rows.
    pub raw_input: Option<Value>,
    legacy: bool,
}

fn is_idle_event(event: &Value, session: &str) -> bool {
    let properties = &event["properties"];
    properties["sessionID"].as_str() == Some(session)
        && match event["type"].as_str() {
            Some("session.idle") => true,
            Some("session.status") => properties["status"]["type"] == "idle",
            _ => false,
        }
}

impl PermissionNotice {
    pub(super) fn reply(&self, answer: &str) -> (String, Value) {
        if self.legacy {
            (
                format!("/session/{}/permissions/{}", self.session_id, self.id),
                serde_json::json!({ "response": answer }),
            )
        } else {
            (
                format!("/permission/{}/reply", self.id),
                serde_json::json!({ "reply": answer }),
            )
        }
    }
}

/// Token accounting of one assistant message, as reported by the server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageInfo {
    pub provider: String,
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub total: u64,
}

impl UsageInfo {
    /// Tokens occupying the context window: the prompt side (uncached plus
    /// cache reads/writes) plus the completion.
    #[must_use]
    pub fn in_context(&self) -> u64 {
        self.input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
            .saturating_add(self.output)
    }
}

/// What a mapped event means for the turn loop, beyond display content.
#[derive(Debug)]
pub enum Signal {
    /// The session went idle: the turn is over.
    Idle,
    /// The server reported an error for this session.
    Error(String),
    /// A tool call awaits a permission decision.
    Permission(PermissionNotice),
    Question(super::question::Notice),
    InvalidQuestion,
    QuestionResolved(String),
    /// The assistant message reported its token accounting.
    Usage(UsageInfo),
    /// The provider is being retried after a transient failure.
    Retry {
        attempt: u64,
        message: String,
    },
    /// The session's title was set or changed.
    Title(String),
}

/// What an incremental `message.part.delta` should produce. The delta event
/// carries no part type, so it is learned from the part's snapshot.
#[derive(Debug, Clone, Copy)]
enum PartKind {
    Text,
    Reasoning,
    Ignored,
}

/// Scroll one server event into display events plus turn signals.
pub struct Mapper {
    /// Whether user message text is emitted (the history replay wants it; a
    /// live turn already shows the caller's own message).
    emit_user: bool,
    /// `messageID` → role (`user` / `assistant`).
    roles: HashMap<String, String>,
    /// `part id` → the text already emitted for it (snapshots grow).
    emitted: HashMap<String, String>,
    /// Tool call ids already announced as a `ToolCall`.
    announced_tools: HashSet<String>,
    /// Child session id → parent session id, learned from session events.
    session_parents: HashMap<String, String>,
    /// `part id` → what its stream deltas represent.
    part_kinds: HashMap<String, PartKind>,
}

impl Mapper {
    #[must_use]
    pub fn new(emit_user: bool) -> Self {
        Self {
            emit_user,
            roles: HashMap::new(),
            emitted: HashMap::new(),
            announced_tools: HashSet::new(),
            session_parents: HashMap::new(),
            part_kinds: HashMap::new(),
        }
    }

    /// Map one event of the turn's session tree.
    ///
    /// The stream is server-wide: unrelated sessions are dropped without
    /// touching the mapper's state, while child sessions spawned under
    /// `session` are mapped into the same timeline.
    pub fn map(&mut self, event: &Value, session: &str) -> (Vec<SubagentEvent>, Vec<Signal>) {
        if is_idle_event(event, session) {
            return (Vec::new(), vec![Signal::Idle]);
        }
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let properties = event.get("properties").cloned().unwrap_or(Value::Null);
        match kind {
            "message.updated" => {
                let Some(info) = decode::<api::MessageInfo>(&properties, "info") else {
                    return (Vec::new(), Vec::new());
                };
                if !self.session_allowed(&info.session_id, session) {
                    return (Vec::new(), Vec::new());
                }
                let signals = self.observe_message(&info);
                // A child session's usage and errors are display-only: the
                // root turn continues and keeps its own model accounting.
                if !self.belongs_session(&info.session_id, session) {
                    return (Vec::new(), Vec::new());
                }
                (Vec::new(), signals)
            }
            "message.part.updated" => {
                let Some(part) = properties.get("part") else {
                    return (Vec::new(), Vec::new());
                };
                let Ok(part) = serde_json::from_value::<Part>(part.clone()) else {
                    return (Vec::new(), Vec::new());
                };
                if !self.session_allowed(part.session_id(), session) {
                    return (Vec::new(), Vec::new());
                }
                (self.observe_part(&part), Vec::new())
            }
            "message.part.delta" => {
                if !self.session_allowed(frame_session(&properties), session) {
                    return (Vec::new(), Vec::new());
                }
                (self.observe_delta(&properties), Vec::new())
            }
            "todo.updated" => {
                if !self.belongs(&properties, session) {
                    return (Vec::new(), Vec::new());
                }
                let entries = plan_entries(&properties);
                let events = if entries.is_empty() {
                    Vec::new()
                } else {
                    vec![SubagentEvent::Plan { entries }]
                };
                (events, Vec::new())
            }
            "permission.asked" | "permission.updated" => {
                let Some(permission) = decode::<api::Permission>(&properties, "") else {
                    return (Vec::new(), Vec::new());
                };
                if permission.id.is_empty() {
                    return (Vec::new(), Vec::new());
                }
                // A tool such as `task` runs in a child session under ours;
                // its permission request carries the child's session id.
                if !session.is_empty()
                    && (permission.session_id.is_empty()
                        || !self.session_allowed(&permission.session_id, session))
                {
                    return (Vec::new(), Vec::new());
                }
                let title = if !permission.title.is_empty() {
                    permission.title
                } else if permission.patterns.is_empty() {
                    permission.kind.clone()
                } else {
                    format!("{}: {}", permission.kind, permission.patterns.join(", "))
                };
                let notice = PermissionNotice {
                    id: permission.id,
                    session_id: permission.session_id,
                    title,
                    kind: kind_from_tool(&permission.kind),
                    raw_input: Some(permission.metadata).filter(|value| !value.is_null()),
                    legacy: kind == "permission.updated",
                };
                (Vec::new(), vec![Signal::Permission(notice)])
            }
            "question.asked" | "question.replied" | "question.rejected" => {
                let owner = frame_session(&properties);
                if !api::is_session_id(owner) || !self.session_allowed(owner, session) {
                    return (Vec::new(), Vec::new());
                }
                let signal = if kind == "question.asked" {
                    Some(match super::question::Notice::from_frame(&properties) {
                        Some(notice) => Signal::Question(notice),
                        None => Signal::InvalidQuestion,
                    })
                } else {
                    properties
                        .get("requestID")
                        .or_else(|| properties.get("id"))
                        .and_then(Value::as_str)
                        .filter(|id| api::is_session_id(id))
                        .map(|id| Signal::QuestionResolved(id.to_owned()))
                };
                (Vec::new(), signal.into_iter().collect())
            }
            "session.created" | "session.updated" => {
                let Some(info) = decode::<api::Session>(&properties, "info") else {
                    return (Vec::new(), Vec::new());
                };
                if !info.id.is_empty()
                    && let Some(parent) = info.parent_id.as_deref().filter(|id| !id.is_empty())
                {
                    self.session_parents
                        .insert(info.id.clone(), parent.to_string());
                }
                if kind != "session.updated"
                    || !self.belongs_session(&info.id, session)
                    || info.title.is_empty()
                {
                    return (Vec::new(), Vec::new());
                }
                (Vec::new(), vec![Signal::Title(info.title)])
            }
            "session.status" => {
                if !self.belongs(&properties, session) {
                    return (Vec::new(), Vec::new());
                }
                let status = properties.get("status").cloned().unwrap_or(Value::Null);
                match status.get("type").and_then(Value::as_str) {
                    Some("retry") => {
                        let attempt = status.get("attempt").and_then(Value::as_u64).unwrap_or(0);
                        let message = status
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("the provider failed")
                            .to_string();
                        (Vec::new(), vec![Signal::Retry { attempt, message }])
                    }
                    _ => (Vec::new(), Vec::new()),
                }
            }
            "session.error" => {
                // Child-session errors surface on their parent's tool call;
                // they must not end the root turn.
                if !self.belongs_session(frame_session(&properties), session) {
                    return (Vec::new(), Vec::new());
                }
                let message = properties
                    .get("error")
                    .and_then(|error| {
                        serde_json::from_value::<api::MessageError>(error.clone()).ok()
                    })
                    .map_or_else(
                        || "the OpenCode session failed".to_string(),
                        |error| error.message(),
                    );
                (Vec::new(), vec![Signal::Error(message)])
            }
            _ => (Vec::new(), Vec::new()),
        }
    }

    /// Register a message's role and surface what it reports: a provider
    /// error (assistant messages) and the token accounting of a REAL
    /// assistant turn (the pre-turn placeholder reports all zeros).
    ///
    /// Used by the live event path and by the history replay, which reads
    /// messages from the REST endpoint instead of the stream.
    pub fn observe_message(&mut self, info: &api::MessageInfo) -> Vec<Signal> {
        if !info.id.is_empty() {
            self.roles.insert(info.id.clone(), info.role.clone());
        }
        let mut signals = Vec::new();
        if info.is_assistant() {
            if let Some(error) = &info.error {
                signals.push(Signal::Error(error.message()));
            }
            if let Some(tokens) = &info.tokens
                && tokens.reported()
            {
                signals.push(Signal::Usage(UsageInfo {
                    provider: info.provider_id.clone(),
                    model: info.model_id.clone(),
                    input: tokens.input,
                    output: tokens.output,
                    reasoning: tokens.reasoning,
                    cache_read: tokens.cache.read,
                    cache_write: tokens.cache.write,
                    total: tokens.total,
                }));
            }
        }
        signals
    }

    /// Scroll one message part snapshot into display events.
    ///
    /// The live turn also receives the incremental `message.part.delta`
    /// frames; this snapshot reconciles them and is the only source for the
    /// REST history replay.
    pub fn observe_part(&mut self, part: &Part) -> Vec<SubagentEvent> {
        match part {
            Part::Text(text) => {
                // Synthetic and ignored parts are server-injected progress
                // (Kilo's "Initializing snapshot…" spinner is a synthetic
                // part replaced on every tick) or context-only material.
                // They are not conversation content: emitting them would
                // leak the spinner into the transcript and, because each
                // replacement is emitted whole, repeat it in a loop.
                let ignored = text.synthetic || text.ignored;
                self.part_kinds.insert(
                    text.id.clone(),
                    if ignored {
                        PartKind::Ignored
                    } else {
                        PartKind::Text
                    },
                );
                if ignored {
                    return Vec::new();
                }
                let role = self
                    .roles
                    .get(&text.message_id)
                    .map(String::as_str)
                    .unwrap_or("assistant");
                if role == "user" {
                    if !self.emit_user {
                        return Vec::new();
                    }
                    return vec![SubagentEvent::UserMessage {
                        text: text.text.clone(),
                    }];
                }
                self.growth(&text.id, &text.text)
                    .map(|text| vec![SubagentEvent::Message { text }])
                    .unwrap_or_default()
            }
            Part::Reasoning(reasoning) => {
                self.part_kinds
                    .insert(reasoning.id.clone(), PartKind::Reasoning);
                self.growth(&reasoning.id, &reasoning.text)
                    .map(|text| vec![SubagentEvent::Thought { text }])
                    .unwrap_or_default()
            }
            Part::Tool(tool) => {
                let state = &tool.state;
                let id = if tool.call_id.is_empty() {
                    tool.id.clone()
                } else {
                    tool.call_id.clone()
                };
                let status = tool_status(state);
                let content = tool_content(tool);
                let raw_input = state.input().filter(|input| !input.is_null()).cloned();
                if self.announced_tools.insert(id.clone()) {
                    let title = state
                        .title()
                        .filter(|title| !title.is_empty())
                        .map_or_else(|| tool.tool.clone(), str::to_string);
                    return vec![SubagentEvent::ToolCall {
                        id,
                        title,
                        kind: kind_from_tool(&tool.tool),
                        status,
                        raw_input,
                        tool: Some(tool.tool.clone()).filter(|tool| !tool.is_empty()),
                        result: content.map(|content| {
                            Box::new(ToolCallResult {
                                content,
                                raw_output: None,
                            })
                        }),
                    }];
                }
                vec![SubagentEvent::ToolCallUpdate {
                    id,
                    status: Some(status),
                    title: state.title().map(str::to_string),
                    raw_output: state
                        .output()
                        .map(|output| Value::String(output.to_string())),
                    content,
                    properties: raw_input.map(|raw_input| {
                        Box::new(ToolCallProperties {
                            raw_input: Some(raw_input),
                            ..ToolCallProperties::default()
                        })
                    }),
                    output_delta: None,
                }]
            }
            Part::File(file)
                if self.emit_user
                    && self
                        .roles
                        .get(&file.message_id)
                        .is_some_and(|role| role == "user") =>
            {
                SubagentEvent::user_image_data_url(&file.url)
                    .into_iter()
                    .collect()
            }
            Part::File(_) | Part::Other => Vec::new(),
        }
    }

    /// Scroll one `message.part.delta` frame into display events.
    ///
    /// Deltas of synthetic/ignored parts and of the user's own message are
    /// dropped. The emitted text is accumulated so the final snapshot only
    /// adds what the deltas missed.
    fn observe_delta(&mut self, properties: &Value) -> Vec<SubagentEvent> {
        let part_id = properties
            .get("partID")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let message_id = properties
            .get("messageID")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let delta = properties
            .get("delta")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if part_id.is_empty()
            || delta.is_empty()
            || properties.get("field").and_then(Value::as_str) != Some("text")
        {
            return Vec::new();
        }
        let kind = self.part_kinds.get(part_id).copied();
        if matches!(kind, Some(PartKind::Ignored)) {
            return Vec::new();
        }
        if self
            .roles
            .get(message_id)
            .is_some_and(|role| role != "assistant")
        {
            return Vec::new();
        }
        self.emitted
            .entry(part_id.to_string())
            .or_default()
            .push_str(delta);
        let event = match kind {
            Some(PartKind::Reasoning) => SubagentEvent::Thought {
                text: delta.to_string(),
            },
            _ => SubagentEvent::Message {
                text: delta.to_string(),
            },
        };
        vec![event]
    }

    /// The not-yet-emitted growth of a snapshot-style part.
    ///
    /// Diffs the snapshot against the text already emitted (from deltas or
    /// an earlier snapshot). A snapshot that does not extend what was
    /// already emitted is treated as a replacement and emitted whole.
    fn growth(&mut self, part_id: &str, full: &str) -> Option<String> {
        let previous = self.emitted.insert(part_id.to_string(), full.to_string());
        let text = match previous {
            Some(previous) if full.starts_with(&previous) => full[previous.len()..].to_string(),
            Some(_) => full.to_string(),
            None => full.to_string(),
        };
        (!text.is_empty()).then_some(text)
    }

    /// Whether the frame belongs to the turn's root session. Child-session
    /// work shows in the pane but never enters the turn's report.
    #[must_use]
    pub fn is_root_event(&self, event: &Value, session: &str) -> bool {
        let properties = event.get("properties").unwrap_or(&Value::Null);
        self.belongs_session(frame_session(properties), session)
    }

    fn belongs(&self, properties: &Value, session: &str) -> bool {
        match properties.get("sessionID").and_then(Value::as_str) {
            Some(id) => self.session_allowed(id, session),
            None => true,
        }
    }

    fn belongs_session(&self, id: &str, session: &str) -> bool {
        session.is_empty() || id.is_empty() || id == session
    }

    /// Whether a frame's session belongs to this turn: the root session, a
    /// child session spawned under it, or an omitted id.
    fn session_allowed(&self, id: &str, root: &str) -> bool {
        self.belongs_session(id, root) || self.is_descendant(id, root)
    }

    /// Whether `session` is a child (or deeper descendant) of `root`.
    fn is_descendant(&self, session: &str, root: &str) -> bool {
        let mut current = session;
        let mut seen = HashSet::new();
        while let Some(parent) = self.session_parents.get(current) {
            if parent == root {
                return true;
            }
            if !seen.insert(current) {
                return false;
            }
            current = parent;
        }
        false
    }
}

/// The session id a frame addresses, from the known wire paths.
fn frame_session(properties: &Value) -> &str {
    properties
        .get("sessionID")
        .and_then(Value::as_str)
        .or_else(|| {
            properties
                .get("info")
                .and_then(|info| info.get("sessionID"))
                .and_then(Value::as_str)
        })
        .or_else(|| {
            properties
                .get("part")
                .and_then(|part| part.get("sessionID"))
                .and_then(Value::as_str)
        })
        .unwrap_or_default()
}

/// One todo item as a plan entry (shared by the live `todo.updated` frame
/// and the REST todo endpoint that seeds a resumed session).
#[must_use]
pub fn plan_entry(todo: &api::Todo) -> PlanEntry {
    PlanEntry {
        content: todo.content.clone(),
        priority: plan_priority(&todo.priority),
        status: plan_status(&todo.status),
    }
}

/// The plan a `todo.updated` frame carries.
#[must_use]
pub fn plan_entries(properties: &Value) -> Vec<PlanEntry> {
    properties
        .get("todos")
        .and_then(Value::as_array)
        .map(|todos| {
            todos
                .iter()
                .filter_map(|todo| serde_json::from_value::<api::Todo>(todo.clone()).ok())
                .map(|todo| plan_entry(&todo))
                .collect()
        })
        .unwrap_or_default()
}

/// The unified diff a file-editing tool reported in its metadata.
///
/// OpenCode's edit/write tools publish `metadata.filediff` (path, patch,
/// additions, deletions) plus `metadata.diff` with the same patch wrapped in
/// a `git diff`-style header. The panel only renders a diff that starts at
/// `--- ` (or `diff --git `), so the header is normalized here.
pub fn tool_content(tool: &api::ToolPart) -> Option<ToolOutputBlock> {
    let state = &tool.state;
    let mut diffs = Vec::new();
    if let Some(metadata) = state.metadata() {
        if let Some(files) = metadata.get("files").and_then(Value::as_array) {
            diffs.extend(files.iter().filter_map(|file| {
                let path = file.get("filePath").and_then(Value::as_str)?;
                native_diff(path, file.get("patch").and_then(Value::as_str), Some(file))
            }));
        }
        if diffs.is_empty() {
            let filediff = metadata
                .get("filediff")
                .or_else(|| metadata.get("fileDiff"));
            let path = filediff
                .and_then(|file| file.get("file"))
                .or_else(|| state.input().and_then(|input| input.get("filePath")))
                .and_then(Value::as_str);
            let patch = metadata.get("diff").and_then(Value::as_str).or_else(|| {
                filediff
                    .and_then(|file| file.get("patch"))
                    .and_then(Value::as_str)
            });
            if let Some(path) = path
                && let Some(diff) = native_diff(path, patch, filediff)
            {
                diffs.push(diff);
            }
        }
    }
    let mut diffs = diffs.into_iter();
    let content = ToolOutputBlock {
        text: state.output().unwrap_or_default().to_owned(),
        diff: diffs.next(),
        additional_diffs: diffs.collect(),
        ..ToolOutputBlock::default()
    };
    (!content.text.is_empty() || content.diff.is_some()).then_some(content)
}

fn native_diff(path: &str, patch: Option<&str>, counts: Option<&Value>) -> Option<ToolDiffSummary> {
    let unified = patch.map(normalize_unified).filter(|diff| !diff.is_empty());
    let (counted_added, counted_removed) = unified.as_deref().map_or((0, 0), diff_counts);
    let count = |key, fallback| {
        counts
            .and_then(|file| file.get(key))
            .and_then(Value::as_u64)
            .map_or(fallback, |value| u32::try_from(value).unwrap_or(u32::MAX))
    };
    let added = count("additions", counted_added);
    let removed = count("deletions", counted_removed);
    if unified.is_none() && added == 0 && removed == 0 {
        return None;
    }
    Some(ToolDiffSummary {
        path: path.to_owned(),
        added,
        removed,
        unified,
    })
}

/// Drop the `Index:`/`====` preamble a `git diff`-style patch carries, so
/// the panel sees the `--- ` header it requires.
fn normalize_unified(raw: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    let mut started = false;
    for line in raw.lines() {
        if !started {
            if line.starts_with("--- ") || line.starts_with("diff --git ") {
                started = true;
            } else {
                continue;
            }
        }
        lines.push(line);
    }
    if lines.is_empty() {
        return String::new();
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// Added/removed line counts from a unified diff (headers excluded).
fn diff_counts(diff: &str) -> (u32, u32) {
    let mut added = 0_u32;
    let mut removed = 0_u32;
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line.starts_with('+') {
            added = added.saturating_add(1);
        } else if line.starts_with('-') {
            removed = removed.saturating_add(1);
        }
    }
    (added, removed)
}

fn decode<T: serde::de::DeserializeOwned>(properties: &Value, key: &str) -> Option<T> {
    let value = if key.is_empty() {
        properties.clone()
    } else {
        properties.get(key)?.clone()
    };
    serde_json::from_value(value).ok()
}

fn tool_status(state: &ToolState) -> ToolCallStatus {
    match state.status() {
        "pending" => ToolCallStatus::Pending,
        "running" => ToolCallStatus::InProgress,
        "completed" => ToolCallStatus::Completed,
        "error" => ToolCallStatus::Failed,
        _ => ToolCallStatus::Unknown,
    }
}

/// OpenCode tool names are its own (`bash`, `edit`, `grep`, `webfetch`, …);
/// map the families onto the protocol's tool kinds the TUI already paints.
fn kind_from_tool(tool: &str) -> ToolKind {
    let tool = tool.to_ascii_lowercase();
    if tool.contains("edit") || tool.contains("write") || tool.contains("patch") {
        ToolKind::Edit
    } else if tool.contains("read") || tool == "cat" {
        ToolKind::Read
    } else if tool.contains("grep")
        || tool.contains("glob")
        || tool.contains("list")
        || tool.contains("search")
        || tool.contains("find")
    {
        ToolKind::Search
    } else if tool.contains("bash") || tool.contains("shell") || tool.contains("exec") {
        ToolKind::Execute
    } else if tool.contains("fetch") || tool.contains("http") {
        ToolKind::Fetch
    } else if tool.contains("todo") || tool.contains("think") || tool.contains("task") {
        ToolKind::Think
    } else {
        ToolKind::Unknown
    }
}

fn plan_status(status: &str) -> PlanEntryStatus {
    match status {
        "pending" => PlanEntryStatus::Pending,
        "in_progress" | "in-progress" => PlanEntryStatus::InProgress,
        "completed" => PlanEntryStatus::Completed,
        _ => PlanEntryStatus::Unknown,
    }
}

fn plan_priority(priority: &str) -> PlanEntryPriority {
    match priority {
        "high" => PlanEntryPriority::High,
        "medium" => PlanEntryPriority::Medium,
        "low" => PlanEntryPriority::Low,
        _ => PlanEntryPriority::Unknown,
    }
}

/// The options a permission request offers, in the server's own answer
/// vocabulary: allow once, allow always, reject.
#[must_use]
pub fn permission_options() -> Vec<AgentPermissionOption> {
    vec![
        AgentPermissionOption {
            id: api::answer::ONCE.to_string(),
            name: "Allow once".to_string(),
            kind: "allow_once".to_string(),
        },
        AgentPermissionOption {
            id: api::answer::ALWAYS.to_string(),
            name: "Allow always".to_string(),
            kind: "allow_always".to_string(),
        },
        AgentPermissionOption {
            id: api::answer::REJECT.to_string(),
            name: "Reject".to_string(),
            kind: "reject_once".to_string(),
        },
    ]
}

/// Normalize a pane answer into one of the server's answer values.
///
/// The pane sends back the option id this module published; the ACP-style
/// spellings (`allow_once`, …) are accepted too, and a dismissed box becomes
/// a rejection.
#[must_use]
pub fn permission_answer(answer: Option<&crate::events::PanePermissionAnswer>) -> &'static str {
    match answer {
        Some(crate::events::PanePermissionAnswer::Selected(id)) => match id.as_str() {
            api::answer::ONCE | "allow_once" => api::answer::ONCE,
            api::answer::ALWAYS | "allow_always" => api::answer::ALWAYS,
            _ => api::answer::REJECT,
        },
        Some(crate::events::PanePermissionAnswer::Cancel) | None => api::answer::REJECT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn update(part: Value) -> Value {
        json!({ "type": "message.part.updated", "properties": { "part": part } })
    }

    fn delta(part_id: &str, field: &str, delta: &str) -> Value {
        json!({
            "type": "message.part.delta",
            "properties": {
                "sessionID": "ses_1",
                "messageID": "msg_a",
                "partID": part_id,
                "field": field,
                "delta": delta
            }
        })
    }

    fn text_part(id: &str, text: &str) -> Value {
        json!({
            "type": "text",
            "id": id,
            "sessionID": "ses_1",
            "messageID": "msg_a",
            "text": text
        })
    }

    fn assistant_message(id: &str) -> Value {
        json!({
            "type": "message.updated",
            "properties": { "info": { "id": id, "role": "assistant", "sessionID": "ses_1" } }
        })
    }

    fn register_assistant(mapper: &mut Mapper) {
        mapper.map(&assistant_message("msg_a"), "ses_1");
    }

    #[test]
    fn only_the_growth_of_a_text_snapshot_is_emitted() {
        let mut mapper = Mapper::new(false);
        register_assistant(&mut mapper);
        let (events, _) = mapper.map(&update(text_part("prt_1", "Hello")), "ses_1");
        assert_eq!(
            events,
            vec![SubagentEvent::Message {
                text: "Hello".to_string()
            }]
        );
        let (events, _) = mapper.map(&update(text_part("prt_1", "Hello world")), "ses_1");
        assert_eq!(
            events,
            vec![SubagentEvent::Message {
                text: " world".to_string()
            }]
        );
        // A repeated full snapshot adds nothing.
        let (events, _) = mapper.map(&update(text_part("prt_1", "Hello world")), "ses_1");
        assert!(events.is_empty());
    }

    #[test]
    fn synthetic_assistant_text_is_not_emitted() {
        let mut mapper = Mapper::new(false);
        register_assistant(&mut mapper);
        // Kilo injects a synthetic progress part while a snapshot runs and
        // replaces its text with a new spinner frame on every tick.
        let mut progress = text_part("prt_progress", "⠋ Initializing snapshot…");
        progress["synthetic"] = json!(true);
        let (events, _) = mapper.map(&update(progress), "ses_1");
        assert!(events.is_empty(), "{events:?}");

        let mut next = text_part("prt_progress", "⠙ Initializing snapshot…");
        next["synthetic"] = json!(true);
        let (events, _) = mapper.map(&update(next), "ses_1");
        assert!(events.is_empty(), "{events:?}");

        // The real answer that follows still streams normally.
        let (events, _) = mapper.map(&update(text_part("prt_answer", "Olá!")), "ses_1");
        assert_eq!(
            events,
            vec![SubagentEvent::Message {
                text: "Olá!".to_string()
            }]
        );
    }

    #[test]
    fn ignored_assistant_text_is_not_emitted() {
        let mut mapper = Mapper::new(false);
        register_assistant(&mut mapper);
        let mut ignored = text_part("prt_ignored", "internal note");
        ignored["ignored"] = json!(true);
        let (events, _) = mapper.map(&update(ignored), "ses_1");
        assert!(events.is_empty(), "{events:?}");
    }

    #[test]
    fn text_deltas_stream_and_the_final_snapshot_does_not_repeat_them() {
        let mut mapper = Mapper::new(false);
        register_assistant(&mut mapper);
        // The part is created empty, then grows by deltas.
        let (events, _) = mapper.map(&update(text_part("prt_1", "")), "ses_1");
        assert!(events.is_empty());
        let (events, _) = mapper.map(&delta("prt_1", "text", "Hel"), "ses_1");
        assert_eq!(
            events,
            vec![SubagentEvent::Message {
                text: "Hel".to_string()
            }]
        );
        let (events, _) = mapper.map(&delta("prt_1", "text", "lo"), "ses_1");
        assert_eq!(
            events,
            vec![SubagentEvent::Message {
                text: "lo".to_string()
            }]
        );
        // The final snapshot carries the whole text: it adds nothing.
        let (events, _) = mapper.map(&update(text_part("prt_1", "Hello")), "ses_1");
        assert!(events.is_empty(), "{events:?}");
        // A delta that follows a snapshot still streams.
        let (events, _) = mapper.map(&delta("prt_1", "text", " world"), "ses_1");
        assert_eq!(
            events,
            vec![SubagentEvent::Message {
                text: " world".to_string()
            }]
        );
        let (events, _) = mapper.map(&update(text_part("prt_1", "Hello world")), "ses_1");
        assert!(events.is_empty(), "{events:?}");
    }

    #[test]
    fn reasoning_deltas_become_thoughts() {
        let mut mapper = Mapper::new(false);
        register_assistant(&mut mapper);
        let reasoning = |text: &str| {
            json!({
                "type": "reasoning", "id": "prt_r", "sessionID": "ses_1",
                "messageID": "msg_a", "text": text
            })
        };
        mapper.map(&update(reasoning("")), "ses_1");
        let (events, _) = mapper.map(&delta("prt_r", "text", "pon"), "ses_1");
        assert_eq!(
            events,
            vec![SubagentEvent::Thought {
                text: "pon".to_string()
            }]
        );
        let (events, _) = mapper.map(&delta("prt_r", "text", "der"), "ses_1");
        assert_eq!(
            events,
            vec![SubagentEvent::Thought {
                text: "der".to_string()
            }]
        );
        let (events, _) = mapper.map(&update(reasoning("ponder")), "ses_1");
        assert!(events.is_empty(), "{events:?}");
    }

    #[test]
    fn synthetic_and_ignored_parts_drop_their_deltas() {
        let mut mapper = Mapper::new(false);
        register_assistant(&mut mapper);
        let mut progress = text_part("prt_progress", "");
        progress["synthetic"] = json!(true);
        assert!(mapper.map(&update(progress), "ses_1").0.is_empty());
        let (events, _) = mapper.map(&delta("prt_progress", "text", "⠋"), "ses_1");
        assert!(events.is_empty(), "{events:?}");
        let mut ignored = text_part("prt_ignored", "");
        ignored["ignored"] = json!(true);
        mapper.map(&update(ignored), "ses_1");
        let (events, _) = mapper.map(&delta("prt_ignored", "text", "internal"), "ses_1");
        assert!(events.is_empty(), "{events:?}");
    }

    #[test]
    fn child_sessions_stream_in_the_pane_without_signal_to_the_turn() {
        let mut mapper = Mapper::new(false);
        let created = json!({
            "type": "session.created",
            "properties": { "sessionID": "ses_child",
                            "info": { "id": "ses_child", "parentID": "ses_1" } }
        });
        mapper.map(&created, "ses_1");

        // The child's message roles are learned (its user prompt stays hidden).
        let user = json!({
            "type": "message.updated",
            "properties": { "sessionID": "ses_child",
                            "info": { "id": "msg_u", "sessionID": "ses_child", "role": "user" } }
        });
        mapper.map(&user, "ses_1");
        let prompt = json!({
            "type": "text", "id": "prt_u", "sessionID": "ses_child",
            "messageID": "msg_u", "text": "child prompt"
        });
        assert!(mapper.map(&update(prompt), "ses_1").0.is_empty());

        // Its assistant text streams; its usage and errors never signal the root.
        let assistant = json!({
            "type": "message.updated",
            "properties": { "sessionID": "ses_child",
                            "info": { "id": "msg_c", "sessionID": "ses_child", "role": "assistant",
                                      "tokens": { "input": 10, "output": 5, "reasoning": 0,
                                                  "cache": { "read": 0, "write": 0 } } } }
        });
        assert!(mapper.map(&assistant, "ses_1").1.is_empty());
        let text_delta = json!({
            "type": "message.part.delta",
            "properties": { "sessionID": "ses_child", "messageID": "msg_c",
                            "partID": "prt_c", "field": "text", "delta": "child work" }
        });
        let (events, _) = mapper.map(&text_delta, "ses_1");
        assert_eq!(
            events,
            vec![SubagentEvent::Message {
                text: "child work".to_string()
            }]
        );

        // Its idle and error must not finish or fail the root turn.
        let idle = json!({
            "type": "session.idle", "properties": { "sessionID": "ses_child" }
        });
        assert!(mapper.map(&idle, "ses_1").1.is_empty());
        let idle_status = json!({
            "type": "session.status",
            "properties": { "sessionID": "ses_child", "status": { "type": "idle" } }
        });
        assert!(mapper.map(&idle_status, "ses_1").1.is_empty());
        let error = json!({
            "type": "session.error",
            "properties": { "sessionID": "ses_child",
                            "error": { "name": "APIError", "data": { "message": "boom" } } }
        });
        assert!(mapper.map(&error, "ses_1").1.is_empty());

        // An unrelated session is still dropped.
        let unrelated = json!({
            "type": "message.part.updated",
            "properties": { "part": {
                "type": "text", "id": "prt_x", "sessionID": "ses_other",
                "messageID": "msg_x", "text": "no"
            } }
        });
        assert!(mapper.map(&unrelated, "ses_1").0.is_empty());
        // Child frames are not part of the turn's report.
        assert!(!mapper.is_root_event(&text_delta, "ses_1"));
        assert!(mapper.is_root_event(&update(text_part("prt_1", "root")), "ses_1"));
    }

    #[test]
    fn a_live_turn_filters_the_users_own_prompt_echo() {
        let mut mapper = Mapper::new(false);
        let event = json!({
            "type": "message.updated",
            "properties": { "info": { "id": "msg_u", "role": "user" } }
        });
        mapper.map(&event, "ses_1");
        let part = json!({
            "type": "text", "id": "prt_u", "sessionID": "ses_1",
            "messageID": "msg_u", "text": "do the thing"
        });
        let (events, _) = mapper.map(&update(part), "ses_1");
        assert!(events.is_empty());
    }

    #[test]
    fn the_replay_pass_keeps_the_user_side() {
        let mut mapper = Mapper::new(true);
        let event = json!({
            "type": "message.updated",
            "properties": { "info": { "id": "msg_u", "role": "user" } }
        });
        mapper.map(&event, "ses_1");
        let part = json!({
            "type": "text", "id": "prt_u", "sessionID": "ses_1",
            "messageID": "msg_u", "text": "do the thing"
        });
        let (events, _) = mapper.map(&update(part), "ses_1");
        assert_eq!(
            events,
            vec![SubagentEvent::UserMessage {
                text: "do the thing".to_string()
            }]
        );
        let part = json!({
            "type": "file", "sessionID": "ses_1", "messageID": "msg_u",
            "url": "data:image/png;base64,AQID"
        });
        let (events, _) = mapper.map(&update(part), "ses_1");
        assert_eq!(
            events,
            vec![SubagentEvent::UserImage {
                mime_type: "image/png".to_string(),
                data: "AQID".to_string(),
            }]
        );
    }

    #[test]
    fn a_tool_call_is_announced_once_and_then_patched() {
        let mut mapper = Mapper::new(false);
        register_assistant(&mut mapper);
        let running = json!({
            "type": "tool", "id": "prt_t", "sessionID": "ses_1", "messageID": "msg_a",
            "callID": "call_1", "tool": "bash",
            "state": { "status": "running", "input": { "command": "ls" }, "title": "ls" }
        });
        let (events, _) = mapper.map(&update(running), "ses_1");
        assert!(matches!(
            &events[0],
            SubagentEvent::ToolCall { id, kind: ToolKind::Execute, status: ToolCallStatus::InProgress, tool: Some(tool), .. }
                if id == "call_1" && tool == "bash"
        ));

        let completed = json!({
            "type": "tool", "id": "prt_t", "sessionID": "ses_1", "messageID": "msg_a",
            "callID": "call_1", "tool": "bash",
            "state": { "status": "completed", "input": { "command": "ls" }, "output": "a.txt", "title": "ls" }
        });
        let (events, _) = mapper.map(&update(completed), "ses_1");
        let SubagentEvent::ToolCallUpdate {
            status, content, ..
        } = &events[0]
        else {
            panic!("expected a tool update");
        };
        assert_eq!(*status, Some(ToolCallStatus::Completed));
        let content = content.as_ref().unwrap();
        assert_eq!(content.text, "a.txt");
        assert!(content.diff.is_none());
    }

    /// The real shape measured on OpenCode 1.19.6: `metadata.diff` wrapped in
    /// a `git diff`-style header, `metadata.filediff` with the counts.
    #[test]
    fn an_edit_tool_carries_its_diff() {
        let mut mapper = Mapper::new(false);
        register_assistant(&mut mapper);
        let part = json!({
            "type": "tool", "id": "prt_e", "sessionID": "ses_1", "messageID": "msg_a",
            "callID": "call_e", "tool": "edit",
            "state": {
                "status": "completed",
                "input": { "filePath": "/w/hello.txt" },
                "output": "Edit applied successfully.",
                "title": "hello.txt",
                "metadata": {
                    "diff": "Index: /w/hello.txt\n===================================================================\n--- /w/hello.txt\n+++ /w/hello.txt\n@@ -1,2 +1,2 @@\n alpha\n-beta\n+gamma\n",
                    "filediff": {
                        "file": "/w/hello.txt",
                        "patch": "--- /w/hello.txt\n+++ /w/hello.txt\n@@ -1,2 +1,2 @@\n alpha\n-beta\n+gamma\n",
                        "additions": 1,
                        "deletions": 1
                    }
                }
            }
        });
        let (events, _) = mapper.map(&update(part), "ses_1");
        let SubagentEvent::ToolCall {
            kind,
            status,
            result: Some(result),
            ..
        } = &events[0]
        else {
            panic!("expected a tool call");
        };
        assert_eq!(*kind, ToolKind::Edit);
        assert_eq!(*status, ToolCallStatus::Completed);
        assert_eq!(result.content.text, "Edit applied successfully.");
        assert!(result.content.diff.is_some());

        let part = json!({
            "type": "tool", "id": "prt_e", "sessionID": "ses_1", "messageID": "msg_a",
            "callID": "call_e", "tool": "edit",
            "state": {
                "status": "completed",
                "input": { "filePath": "/w/hello.txt" },
                "output": "Edit applied successfully.",
                "title": "hello.txt",
                "metadata": {
                    "diff": "Index: /w/hello.txt\n===================================================================\n--- /w/hello.txt\n+++ /w/hello.txt\n@@ -1,2 +1,2 @@\n alpha\n-beta\n+gamma\n",
                    "filediff": {
                        "file": "/w/hello.txt",
                        "patch": "--- /w/hello.txt\n+++ /w/hello.txt\n@@ -1,2 +1,2 @@\n alpha\n-beta\n+gamma\n",
                        "additions": 1,
                        "deletions": 1
                    }
                }
            }
        });
        let (events, _) = mapper.map(&update(part), "ses_1");
        let SubagentEvent::ToolCallUpdate { content, .. } = &events[0] else {
            panic!("expected a tool update");
        };
        let diff = content
            .as_ref()
            .and_then(|content| content.diff.as_ref())
            .expect("a diff summary");
        assert_eq!(diff.path, "/w/hello.txt");
        assert_eq!(diff.added, 1);
        assert_eq!(diff.removed, 1);
        let unified = diff.unified.as_deref().expect("a unified diff");
        assert!(unified.starts_with("--- "), "{unified}");
        assert!(unified.contains("-beta"));
        assert!(unified.contains("+gamma"));
    }

    #[test]
    fn events_from_other_sessions_are_dropped() {
        let mut mapper = Mapper::new(true);
        let mut event = update(text_part("prt_1", "other"));
        event["properties"]["part"]["sessionID"] = json!("ses_2");
        let (events, signals) = mapper.map(&event, "ses_1");
        assert!(events.is_empty());
        assert!(signals.is_empty());

        let idle = json!({
            "type": "session.idle",
            "properties": { "sessionID": "ses_2" }
        });
        let (_, signals) = mapper.map(&idle, "ses_1");
        assert!(signals.is_empty());
    }

    #[test]
    fn idle_and_errors_are_signalled_for_this_session() {
        let mut mapper = Mapper::new(false);
        let idle = json!({ "type": "session.idle", "properties": { "sessionID": "ses_1" } });
        assert!(matches!(
            mapper.map(&idle, "ses_1").1.as_slice(),
            [Signal::Idle]
        ));

        let error = json!({
            "type": "session.error",
            "properties": {
                "sessionID": "ses_1",
                "error": { "name": "ProviderAuthError", "data": { "message": "missing key" } }
            }
        });
        match mapper.map(&error, "ses_1").1.as_slice() {
            [Signal::Error(message)] => {
                assert_eq!(message, "ProviderAuthError: missing key");
            }
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[test]
    fn token_accounting_and_retries_are_signalled() {
        let mut mapper = Mapper::new(false);
        let usage = json!({
            "type": "message.updated",
            "properties": { "info": {
                "id": "msg_a", "role": "assistant", "sessionID": "ses_1",
                "providerID": "opencode", "modelID": "iceman-free",
                "tokens": { "total": 7504, "input": 7359, "output": 52, "reasoning": 93,
                            "cache": { "read": 0, "write": 0 } }
            } }
        });
        match mapper.map(&usage, "ses_1").1.as_slice() {
            [Signal::Usage(info)] => {
                assert_eq!(info.provider, "opencode");
                assert_eq!(info.model, "iceman-free");
                assert_eq!(info.in_context(), 7411);
            }
            other => panic!("expected usage, got {other:?}"),
        }

        // The pre-turn placeholder (all zeros) reports nothing.
        let placeholder = json!({
            "type": "message.updated",
            "properties": { "info": {
                "id": "msg_b", "role": "assistant", "sessionID": "ses_1",
                "tokens": { "input": 0, "output": 0, "reasoning": 0,
                            "cache": { "read": 0, "write": 0 } }
            } }
        });
        assert!(mapper.map(&placeholder, "ses_1").1.is_empty());

        let retry = json!({
            "type": "session.status",
            "properties": {
                "sessionID": "ses_1",
                "status": { "type": "retry", "attempt": 2, "message": "rate limited", "next": 1 }
            }
        });
        match mapper.map(&retry, "ses_1").1.as_slice() {
            [Signal::Retry { attempt, message }] => {
                assert_eq!(*attempt, 2);
                assert_eq!(message, "rate limited");
            }
            other => panic!("expected a retry, got {other:?}"),
        }
    }

    #[test]
    fn the_session_title_is_signalled() {
        let mut mapper = Mapper::new(false);
        let event = json!({
            "type": "session.updated",
            "properties": { "info": { "id": "ses_1", "title": "diff-probe" } }
        });
        assert!(matches!(
            mapper.map(&event, "ses_1").1.as_slice(),
            [Signal::Title(title)] if title == "diff-probe"
        ));
        let other = json!({
            "type": "session.updated",
            "properties": { "info": { "id": "ses_2", "title": "other" } }
        });
        assert!(mapper.map(&other, "ses_1").1.is_empty());
    }

    #[test]
    fn a_dropped_header_still_normalizes_to_a_panel_diff() {
        assert_eq!(
            normalize_unified("Index: x\n===\n--- a\n+++ b\n"),
            "--- a\n+++ b\n"
        );
        assert_eq!(normalize_unified("no diff here"), "");
        assert_eq!(diff_counts("--- a\n+++ b\n-old\n+new\n+more\n"), (2, 1));
    }

    #[test]
    fn the_todo_list_becomes_the_session_plan() {
        let mut mapper = Mapper::new(false);
        let event = json!({
            "type": "todo.updated",
            "properties": {
                "sessionID": "ses_1",
                "todos": [
                    { "content": "read the crate", "status": "completed", "priority": "high" },
                    { "content": "port the mapper", "status": "in_progress", "priority": "medium" }
                ]
            }
        });
        let (events, _) = mapper.map(&event, "ses_1");
        let SubagentEvent::Plan { entries } = &events[0] else {
            panic!("expected a plan");
        };
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].content, "read the crate");
        assert_eq!(entries[0].status, PlanEntryStatus::Completed);
        assert_eq!(entries[0].priority, PlanEntryPriority::High);
        assert_eq!(entries[1].status, PlanEntryStatus::InProgress);
        assert_eq!(entries[1].priority, PlanEntryPriority::Medium);
    }

    #[test]
    fn permissions_from_child_sessions_are_accepted() {
        let mut mapper = Mapper::new(false);
        // The `task` tool runs a child session under the turn's session.
        let created = json!({
            "type": "session.created",
            "properties": { "info": { "id": "ses_child", "parentID": "ses_1" } }
        });
        mapper.map(&created, "ses_1");
        // A deeper descendant (child of the child) is accepted too.
        let nested = json!({
            "type": "session.updated",
            "properties": { "info": { "id": "ses_grandchild", "parentID": "ses_child" } }
        });
        mapper.map(&nested, "ses_1");

        let child = json!({
            "type": "permission.asked",
            "properties": {
                "id": "per_child", "permission": "bash", "sessionID": "ses_child",
                "patterns": ["cargo test"]
            }
        });
        let (_, signals) = mapper.map(&child, "ses_1");
        let [Signal::Permission(notice)] = signals.as_slice() else {
            panic!("expected the child permission, got {signals:?}");
        };
        assert_eq!(notice.id, "per_child");
        assert_eq!(notice.session_id, "ses_child");
        assert_eq!(
            notice.reply("once"),
            (
                "/permission/per_child/reply".into(),
                json!({ "reply": "once" })
            )
        );

        let mut legacy = child.clone();
        legacy["type"] = json!("permission.updated");
        legacy["properties"]["id"] = json!("per_grandchild");
        legacy["properties"]["sessionID"] = json!("ses_grandchild");
        let (_, signals) = mapper.map(&legacy, "ses_1");
        let [Signal::Permission(notice)] = signals.as_slice() else {
            panic!("expected the descendant permission, got {signals:?}");
        };
        // The legacy endpoint is session-scoped: it must use the child id.
        assert_eq!(
            notice.reply("always"),
            (
                "/session/ses_grandchild/permissions/per_grandchild".into(),
                json!({ "response": "always" })
            )
        );

        // An unrelated session is still dropped.
        let other = json!({
            "type": "permission.asked",
            "properties": {
                "id": "per_other", "permission": "bash", "sessionID": "ses_other"
            }
        });
        assert!(mapper.map(&other, "ses_1").1.is_empty());
    }

    #[test]
    fn permissions_carry_their_own_answer_vocabulary() {
        let mut mapper = Mapper::new(false);
        let event = json!({
            "type": "permission.updated",
            "properties": {
                "id": "per_1", "type": "bash", "sessionID": "ses_1",
                "title": "Run `rm -rf build`", "metadata": { "command": "rm -rf build" }
            }
        });
        let (_, signals) = mapper.map(&event, "ses_1");
        let [Signal::Permission(notice)] = signals.as_slice() else {
            panic!("expected a permission request");
        };
        assert_eq!(notice.id, "per_1");
        assert_eq!(notice.kind, ToolKind::Execute);
        assert_eq!(
            notice.reply("always"),
            (
                "/session/ses_1/permissions/per_1".into(),
                json!({ "response": "always" })
            )
        );
        assert_eq!(
            permission_options()
                .iter()
                .map(|option| option.id.as_str())
                .collect::<Vec<_>>(),
            vec!["once", "always", "reject"]
        );

        use crate::events::PanePermissionAnswer;
        assert_eq!(
            permission_answer(Some(&PanePermissionAnswer::Selected("always".into()))),
            "always"
        );
        assert_eq!(
            permission_answer(Some(&PanePermissionAnswer::Cancel)),
            "reject"
        );
        assert_eq!(permission_answer(None), "reject");
    }
}
