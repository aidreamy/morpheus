//! Provider-owned history and its local display projection.

use std::path::{Path, PathBuf};

use morpheus_agents::opencode::{Backend, api, event::tool_content, server::Server};
use reqwest::Url;
use xxhash_rust::xxh3::xxh3_128;

use crate::types::{
    FilePart, Message, MessageRole, Part, ReasoningPart, Session, TextPart, ToolPart, ToolStatus,
};

use super::{
    execution::{AgentTransport, PrimaryHarness, SessionExecution},
    store::{SessionStore, format_session_timestamp},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    OpenCode,
    Kilo,
}

impl Source {
    pub fn from_harness(harness: &PrimaryHarness) -> Option<Self> {
        let PrimaryHarness::External {
            agent,
            transport: AgentTransport::Native,
        } = harness
        else {
            return None;
        };
        [Self::OpenCode, Self::Kilo]
            .into_iter()
            .find(|source| agent.eq_ignore_ascii_case(source.agent()))
    }

    pub fn for_session_id(id: &str) -> Option<Self> {
        [Self::OpenCode, Self::Kilo]
            .into_iter()
            .find(|source| id.starts_with(source.prefix()))
    }

    pub const fn agent(self) -> &'static str {
        match self {
            Self::OpenCode => "opencode",
            Self::Kilo => "kilo",
        }
    }

    pub fn harness(self) -> PrimaryHarness {
        PrimaryHarness::External {
            agent: self.agent().into(),
            transport: AgentTransport::Native,
        }
    }

    const fn prefix(self) -> &'static str {
        match self {
            Self::OpenCode => "native-opencode-",
            Self::Kilo => "native-kilo-",
        }
    }

    const fn backend(self) -> Backend {
        match self {
            Self::OpenCode => Backend::OpenCode,
            Self::Kilo => Backend::Kilo,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub workspace: PathBuf,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Debug)]
pub struct Catalog {
    pub entries: Vec<Entry>,
    pub diagnostics: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestoreTarget {
    session_id: String,
    message_ids: Vec<String>,
}

impl RestoreTarget {
    pub fn new(session: &Session) -> Self {
        Self {
            session_id: session.id.clone(),
            message_ids: session
                .messages
                .iter()
                .map(|message| message.id.clone())
                .collect(),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn matches(&self, session: &Session) -> bool {
        self.session_id == session.id
            && self.message_ids.len() == session.messages.len()
            && self
                .message_ids
                .iter()
                .zip(&session.messages)
                .all(|(id, message)| id == &message.id)
    }
}

pub fn is_native_session(session: &Session) -> bool {
    session.execution.native_workspace().is_some() || Source::for_session_id(&session.id).is_some()
}

fn workspace(path: &Path) -> Result<PathBuf, String> {
    let resolved = path
        .canonicalize()
        .map_err(|error| format!("Could not open the native session workspace: {error}"))?;
    if !resolved.is_dir() {
        return Err("The native session workspace is not a directory.".into());
    }
    Ok(resolved)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn scoped_path(path: &str, workspace: &Path) -> Result<String, String> {
    scoped_query(path, workspace, &[])
}

fn scoped_query(
    path: &str,
    workspace: &Path,
    extra: &[(&str, &str)],
) -> Result<String, String> {
    let mut url = Url::parse("http://localhost").map_err(|error| error.to_string())?;
    url.set_path(path);
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("directory", &workspace.to_string_lossy());
        for (key, value) in extra {
            query.append_pair(key, value);
        }
    }
    Ok(format!(
        "{}?{}",
        url.path(),
        url.query().unwrap_or_default()
    ))
}

pub async fn list(
    store: &SessionStore,
    source: Source,
    directory: PathBuf,
) -> Result<Catalog, String> {
    let directory = workspace(&directory)?;
    let server = Server::start(&directory, source.backend())?;
    server.ensure_ready().await?;
    let path = scoped_path("/session", &directory)?;
    let mcp_path = scoped_path("/mcp", &directory)?;
    let lsp_path = scoped_path("/lsp", &directory)?;
    let formatter_path = scoped_path("/formatter", &directory)?;
    let http = server.http();
    let (sessions, mcp, lsp, formatters) = tokio::join!(
        http.get::<Vec<api::Session>>(&path),
        http.get::<std::collections::BTreeMap<String, serde_json::Value>>(&mcp_path),
        http.get::<Vec<serde_json::Value>>(&lsp_path),
        http.get::<Vec<serde_json::Value>>(&formatter_path),
    );
    let mut entries: Vec<_> = sessions?
        .into_iter()
        .filter(|session| listable(store, source, &directory, session))
        .map(|session| Entry {
            id: session.id,
            title: session.title,
            workspace: directory.clone(),
            created_at: session.time.created,
            updated_at: session.time.updated,
        })
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.updated_at));
    let mut diagnostics = Vec::new();
    if let Ok(servers) = mcp {
        let connected = servers
            .values()
            .filter(|status| status["status"] == "connected")
            .count();
        diagnostics.push(format!("MCP {connected}/{}", servers.len()));
    }
    if let Ok(servers) = lsp {
        diagnostics.push(format!("LSP {}", servers.len()));
    }
    if let Ok(formatters) = formatters {
        let enabled = formatters
            .iter()
            .filter(|formatter| formatter["enabled"] == true)
            .count();
        diagnostics.push(format!("Fmt {enabled}/{}", formatters.len()));
    }
    Ok(Catalog {
        entries,
        diagnostics: (!diagnostics.is_empty()).then(|| diagnostics.join(" · ")),
    })
}

fn listable(
    store: &SessionStore,
    source: Source,
    directory: &Path,
    session: &api::Session,
) -> bool {
    if !valid_id(&session.id)
        || session.time.archived.is_some()
        || !same_workspace(&session.directory, directory)
    {
        return false;
    }
    match session.parent_id.as_deref() {
        None | Some("") => true,
        Some(_) => store
            .native_projection_id(&source.harness(), directory, &session.id)
            .is_some(),
    }
}

fn same_workspace(directory: &str, expected: &Path) -> bool {
    Path::new(directory)
        .canonicalize()
        .is_ok_and(|actual| actual == expected)
}

/// Resolve the provider session and workspace bound to a native chat.
fn binding(session: &Session) -> Result<(Source, PathBuf, String), String> {
    let source = Source::from_harness(&session.execution.primary_harness)
        .ok_or("This chat does not use a native provider session.")?;
    let workspace = session
        .execution
        .native_workspace()
        .ok_or("The native chat has no workspace.")?
        .to_path_buf();
    let provider = session
        .execution
        .primary_binding(&workspace)
        .filter(|id| valid_id(id))
        .ok_or("The native chat has no provider session bound.")?
        .to_string();
    Ok((source, workspace, provider))
}

/// Map a local message to its provider message id. Projected chats already
/// carry provider ids; live turns use local ids and align by visible content.
fn provider_message_id(
    source: Source,
    session: &Session,
    messages: &[api::MessageWithParts],
    local_id: &str,
) -> Result<String, String> {
    let projected: Vec<_> = messages
        .iter()
        .filter_map(|message| project(source, message.clone()))
        .collect();
    if projected.iter().any(|message| message.id == local_id) {
        return Ok(local_id.to_string());
    }
    let index = session
        .messages
        .iter()
        .position(|message| message.id == local_id)
        .ok_or("The message is not in this chat.")?;
    let local = &session.messages[index];
    let Some(local_content) = message_content(local) else {
        return Err("The message has no provider transcript representation.".into());
    };
    let ordinal = session.messages[..=index]
        .iter()
        .filter(|message| message.role == local.role && message_content(message).is_some())
        .count()
        .saturating_sub(1);
    let candidate = projected
        .iter()
        .filter(|message| message.role == local.role)
        .nth(ordinal)
        .ok_or("The message has no matching provider message.")?;
    let candidate_content = message_content(candidate)
        .ok_or("The matching provider message has no projectable content.")?;
    if !same_message_content(&local_content, &candidate_content) {
        return Err(
            "The provider transcript no longer matches this message; reload the session before rewinding."
                .into(),
        );
    }
    Ok(candidate.id.clone())
}

#[derive(PartialEq, Eq)]
struct MessageContent {
    role: MessageRole,
    texts: Vec<String>,
    reasonings: Vec<String>,
    tools: Vec<(String, String)>,
    files: Vec<(String, Option<String>)>,
}

fn message_content(message: &Message) -> Option<MessageContent> {
    let mut content = MessageContent {
        role: message.role.clone(),
        texts: Vec::new(),
        reasonings: Vec::new(),
        tools: Vec::new(),
        files: Vec::new(),
    };
    for part in &message.parts {
        match part {
            Part::Text(part) if !part.synthetic && !part.text.is_empty() => {
                content.texts.push(part.text.clone())
            }
            Part::Reasoning(part) if !part.text.is_empty() => {
                content.reasonings.push(part.text.clone())
            }
            Part::Tool(tool) => content.tools.push((
                tool.tool.clone(),
                serde_json::to_string(&tool.input).unwrap_or_default(),
            )),
            Part::File(file) => content.files.push((
                file.mime.clone(),
                file.image_data.as_deref().map(str::to_owned),
            )),
            _ => {}
        }
    }
    (!content.texts.is_empty()
        || !content.reasonings.is_empty()
        || !content.tools.is_empty()
        || !content.files.is_empty())
    .then_some(content)
}

fn same_message_content(local: &MessageContent, candidate: &MessageContent) -> bool {
    if local.role != candidate.role
        || local.reasonings != candidate.reasonings
        || local.tools != candidate.tools
        || local.files != candidate.files
    {
        return false;
    }
    match local.role {
        MessageRole::User => {
            let local_text = local.texts.join("\n");
            let candidate_text = candidate.texts.join("\n");
            candidate_text == local_text
                || (candidate_text.starts_with("[conversation rewound]")
                    && candidate_text.ends_with(&local_text))
        }
        MessageRole::Assistant => local.texts == candidate.texts,
    }
}

/// Fetch the native file diff for one local message.
pub async fn message_diff(
    session: &Session,
    local_message_id: &str,
) -> Result<Vec<api::FileDiff>, String> {
    let (source, workspace, provider) = binding(session)?;
    let server = Server::start(&workspace, source.backend())?;
    server.ensure_ready().await?;
    let http = server.http();
    let path = scoped_path(&format!("/session/{provider}/message"), &workspace)?;
    let messages = http.get::<Vec<api::MessageWithParts>>(&path).await?;
    let message = provider_message_id(source, session, &messages, local_message_id)?;
    let path = scoped_query(
        &format!("/session/{provider}/diff"),
        &workspace,
        &[("messageID", &message)],
    )?;
    http.get::<Vec<api::FileDiff>>(&path).await
}

/// Restore the provider snapshot before one local message and return the
/// provider's remaining projected history.
pub async fn restore_snapshot(
    session: &Session,
    local_message_id: &str,
) -> Result<Vec<Message>, String> {
    let (source, workspace, provider) = binding(session)?;
    let server = Server::start(&workspace, source.backend())?;
    server.ensure_ready().await?;
    let http = server.http();
    let messages_path = scoped_path(&format!("/session/{provider}/message"), &workspace)?;
    let messages = http.get::<Vec<api::MessageWithParts>>(&messages_path).await?;
    let message = provider_message_id(source, session, &messages, local_message_id)?;
    let revert_path = scoped_path(&format!("/session/{provider}/revert"), &workspace)?;
    http.post_ack(&revert_path, &serde_json::json!({ "messageID": message }))
        .await?;
    let messages = http.get::<Vec<api::MessageWithParts>>(&messages_path).await?;
    Ok(messages
        .into_iter()
        .filter_map(|message| project(source, message))
        .collect())
}

pub fn local_id(source: Source, entry: &Entry) -> String {
    let mut key = entry.workspace.as_os_str().as_encoded_bytes().to_vec();
    key.push(0);
    key.extend(entry.id.as_bytes());
    format!("{}{:032x}", source.prefix(), xxh3_128(&key))
}

pub fn claim_draft_id(store: &SessionStore, source: Source) -> Option<(String, u64)> {
    store.claim_fresh_session_id_with_prefix(source.prefix())
}

pub fn draft(store: &SessionStore, source: Source, directory: &Path) -> Result<Session, String> {
    let directory = workspace(directory)?;
    let (id, created_at) =
        claim_draft_id(store, source).ok_or("Could not create a native chat draft.")?;
    Ok(new_session(
        source,
        directory,
        id,
        format_session_timestamp(created_at),
        created_at,
    ))
}

pub async fn open(
    store: &SessionStore,
    source: Source,
    mut entry: Entry,
) -> Result<Session, String> {
    if !valid_id(&entry.id) {
        return Err("The provider session id is invalid.".into());
    }
    entry.workspace = workspace(&entry.workspace)?;
    let server = Server::start(&entry.workspace, source.backend())?;
    server.ensure_ready().await?;
    let path = scoped_path(&format!("/session/{}", entry.id), &entry.workspace)?;
    let remote = server.http().get::<api::Session>(&path).await?;
    if remote.id != entry.id || !same_workspace(&remote.directory, &entry.workspace) {
        return Err("The provider session does not belong to this workspace.".into());
    }
    let path = scoped_path(&format!("/session/{}/message", entry.id), &entry.workspace)?;
    let messages = server
        .http()
        .get::<Vec<api::MessageWithParts>>(&path)
        .await?;
    drop(server);

    let projected_id = local_id(source, &entry);
    let harness = source.harness();
    let known_id = store.native_projection_id(&harness, &entry.workspace, &entry.id);
    let id = match known_id {
        Some(id) => id,
        None if store.load_session(&projected_id).is_some() => {
            // A local rewind may have rebound this projection to a newly
            // created provider history. Preserve that history if the user
            // opens the original provider session again.
            claim_draft_id(store, source)
                .ok_or("Could not claim a native projection.")?
                .0
        }
        None => projected_id,
    };
    if !store.try_lock_session(&id) {
        return Err("This native session is already open in another Morpheus window.".into());
    }
    let mut session = store.load_session(&id).unwrap_or_else(|| {
        new_session(
            source,
            entry.workspace.clone(),
            id.clone(),
            remote.title.clone(),
            remote.time.created,
        )
    });
    if session.execution.native_workspace() != Some(entry.workspace.as_path())
        || session.execution.primary_harness != harness
        || session
            .execution
            .primary_binding(&entry.workspace)
            .is_some_and(|bound| bound != entry.id)
    {
        store.release_session_lock(&id);
        return Err("The native session conflicts with an existing local projection.".into());
    }
    session.title = remote.title;
    session.title_generated = true;
    session.messages = messages
        .into_iter()
        .filter_map(|message| project(source, message))
        .collect();
    session
        .execution
        .bind_external(harness, entry.workspace, entry.id);
    store.save_session(&session);
    if store.load_session(&id).is_none() {
        store.release_session_lock(&id);
        return Err("The native chat could not be saved.".into());
    }
    Ok(session)
}

fn new_session(
    source: Source,
    cwd: PathBuf,
    id: String,
    title: String,
    created_at: u64,
) -> Session {
    let mut execution = SessionExecution::default();
    execution.primary_harness = source.harness();
    execution.primary_mode = Some(crate::harness::Mode::Build);
    execution.set_native_workspace(cwd);
    Session {
        id,
        title,
        messages: Vec::new(),
        created_at,
        title_generated: false,
        provider: None,
        model: None,
        reasoning: None,
        agents_panes: None,
        agents_mode_open: false,
        agents_hidden: Vec::new(),
        input_history: Vec::new(),
        ctx_ids: Default::default(),
        main_agent_worktree: None,
        execution,
    }
}

fn project(source: Source, message: api::MessageWithParts) -> Option<Message> {
    let role = match message.info.role.as_str() {
        "user" => MessageRole::User,
        "assistant" => MessageRole::Assistant,
        _ => return None,
    };
    let mut parts: Vec<_> = message.parts.into_iter().filter_map(project_part).collect();
    if let Some(error) = &message.info.error {
        parts.push(Part::Text(TextPart {
            text: error.message(),
            synthetic: false,
        }));
    }
    if parts.is_empty() || message.info.id.is_empty() {
        return None;
    }
    let agent = (role == MessageRole::Assistant).then(|| source.agent().into());
    Some(Message {
        id: message.info.id,
        role,
        parts,
        created_at: message.info.time.created,
        agent,
        model: (!message.info.model_id.is_empty()).then_some(message.info.model_id),
    })
}

fn project_part(part: api::Part) -> Option<Part> {
    Some(match part {
        api::Part::Text(text) if !text.ignored && !text.synthetic => Part::Text(TextPart {
            text: text.text,
            synthetic: false,
        }),
        api::Part::Reasoning(reasoning) => Part::Reasoning(ReasoningPart {
            text: reasoning.text,
            collapsed: true,
        }),
        api::Part::Tool(tool) => {
            let status = match tool.state.status() {
                "completed" => ToolStatus::Completed,
                "error" => ToolStatus::Failed(tool.state.output().unwrap_or("Tool failed").into()),
                _ => ToolStatus::Failed("Interrupted".into()),
            };
            let content = tool_content(&tool);
            let name = if content
                .as_ref()
                .is_some_and(|content| content.diff.is_some())
            {
                "edit".to_owned()
            } else {
                tool.tool
            };
            Part::Tool(ToolPart {
                tool: name,
                input: tool.state.input().cloned().unwrap_or_default(),
                output: content
                    .map(|content| super::external::tool_output(content, None, String::new())),
                status,
                tool_call_id: Some(format!("external:{}", tool.call_id)),
                is_start: false,
                is_streaming: false,
                cached_line_count: None,
                lsp_notes: None,
            })
        }
        api::Part::File(file) => Part::File(FilePart {
            filename: file.filename,
            mime: file.mime,
            image_data: file
                .url
                .strip_prefix("data:image/")
                .and_then(|value| value.split_once(";base64,"))
                .map(|(_, encoded)| encoded.into()),
        }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopened_native_patch_restores_diffs_for_every_file() {
        let part = serde_json::from_value(serde_json::json!({
            "type": "tool", "id": "part", "sessionID": "session", "messageID": "message",
            "callID": "call", "tool": "apply_patch",
            "state": {
                "status": "completed", "title": "Patch", "output": "Applied patch",
                "metadata": { "files": [
                    { "filePath": "/tmp/a", "patch": "--- /tmp/a\n+++ /tmp/a\n@@ -1 +1 @@\n-old\n+new\n" },
                    { "filePath": "/tmp/b", "patch": "--- /tmp/b\n+++ /tmp/b\n@@ -1 +1 @@\n-before\n+after\n" }
                ]}
            }
        })).unwrap();
        let Some(Part::Tool(tool)) = project_part(part) else {
            panic!("missing tool")
        };
        assert_eq!(tool.tool, "edit");
        let output = tool.output.unwrap();
        assert!(output.contains("+new"));
        assert!(output.contains("+after"));
        assert!(output.ends_with("Applied patch"));
    }

    #[test]
    fn history_keys_include_the_transport_and_workspace() {
        let entry = Entry {
            id: "ses_a".into(),
            title: "History".into(),
            workspace: PathBuf::from("/work/tree with spaces"),
            created_at: 1,
            updated_at: 2,
        };
        assert_eq!(
            Source::for_session_id(&local_id(Source::OpenCode, &entry)),
            Some(Source::OpenCode)
        );
        assert_ne!(
            local_id(Source::OpenCode, &entry),
            local_id(Source::Kilo, &entry)
        );
        let other = Entry {
            workspace: "/work/somewhere else".into(),
            ..entry.clone()
        };
        assert_ne!(
            local_id(Source::OpenCode, &entry),
            local_id(Source::OpenCode, &other)
        );
        assert_eq!(
            scoped_path("/session", &entry.workspace).unwrap(),
            "/session?directory=%2Fwork%2Ftree+with+spaces"
        );
        assert_eq!(
            scoped_query(
                "/session/ses_1/diff",
                &entry.workspace,
                &[("messageID", "msg_1")]
            )
            .unwrap(),
            "/session/ses_1/diff?directory=%2Fwork%2Ftree+with+spaces&messageID=msg_1"
        );
    }

    #[test]
    fn a_bound_native_draft_stays_out_of_local_history_and_can_be_found_by_binding() {
        let directory = tempfile::tempdir().unwrap();
        let store = SessionStore::with_dir(directory.path().into(), "fixture".into());
        let mut draft = draft(&store, Source::OpenCode, directory.path()).unwrap();
        let harness = Source::OpenCode.harness();
        let directory = directory.path().canonicalize().unwrap();
        draft
            .execution
            .bind_external(harness.clone(), directory.clone(), "ses_parent".into());
        store.save_session(&draft);
        assert_eq!(
            store.native_projection_id(&harness, &directory, "ses_parent"),
            Some(draft.id.clone())
        );
        assert!(store.list_sessions().is_empty());
        assert!(store.last_active_session().is_none());
        assert!(store.load_session(&draft.id).is_some());
    }

    fn wire_message(
        id: &str,
        role: &str,
        text: Option<&str>,
    ) -> api::MessageWithParts {
        let parts = text
            .map(|text| {
                vec![api::Part::Text(api::TextPart {
                    id: String::new(),
                    session_id: String::new(),
                    message_id: id.to_string(),
                    text: text.to_string(),
                    synthetic: false,
                    ignored: false,
                })]
            })
            .unwrap_or_default();
        api::MessageWithParts {
            info: api::MessageInfo {
                id: id.to_string(),
                role: role.to_string(),
                ..Default::default()
            },
            parts,
        }
    }

    fn local_message(id: &str, role: MessageRole, text: &str) -> Message {
        Message {
            id: id.to_string(),
            role,
            parts: vec![Part::Text(TextPart {
                text: text.to_string(),
                synthetic: false,
            })],
            created_at: 0,
            agent: None,
            model: None,
        }
    }

    fn provider_session(messages: Vec<Message>) -> Session {
        let mut session = new_session(
            Source::OpenCode,
            PathBuf::from("/work"),
            "local".into(),
            "Local".into(),
            0,
        );
        session.messages = messages;
        session
    }

    fn api_session(id: &str, parent_id: Option<&str>, directory: &Path) -> api::Session {
        api::Session {
            time: api::SessionTime::default(),
            revert: None,
            id: id.to_string(),
            title: id.to_string(),
            directory: directory.to_string_lossy().into_owned(),
            agent: None,
            parent_id: parent_id.map(str::to_owned),
            model: None,
        }
    }

    #[test]
    fn provider_message_id_skips_dropped_provider_messages() {
        let session = provider_session(vec![
            local_message("msg-local-1", MessageRole::User, "first"),
            local_message("msg-local-2", MessageRole::User, "second"),
        ]);
        let provider = vec![
            wire_message("msg_compaction", "user", None),
            wire_message("msg_1", "user", Some("first")),
            wire_message("msg_2", "user", Some("second")),
        ];
        assert_eq!(
            provider_message_id(Source::OpenCode, &session, &provider, "msg-local-2"),
            Ok("msg_2".to_string())
        );
    }

    #[test]
    fn provider_message_id_rejects_mismatched_local_content() {
        let session = provider_session(vec![local_message(
            "msg-local-1",
            MessageRole::User,
            "first",
        )]);
        let provider = vec![wire_message("msg_other", "user", Some("other"))];
        assert!(
            provider_message_id(Source::OpenCode, &session, &provider, "msg-local-1").is_err()
        );
    }

    #[test]
    fn restore_target_detects_session_changes() {
        let session = provider_session(vec![local_message(
            "msg-local-1",
            MessageRole::User,
            "first",
        )]);
        let target = RestoreTarget::new(&session);
        assert!(target.matches(&session));

        let mut changed = session.clone();
        changed.messages.push(local_message(
            "msg-local-2",
            MessageRole::User,
            "second",
        ));
        assert!(!target.matches(&changed));

        let mut other = session;
        other.id = "other".into();
        assert!(!target.matches(&other));
    }

    #[test]
    fn listable_includes_bound_native_forks_but_not_task_children() {
        let directory = tempfile::tempdir().unwrap();
        let store = SessionStore::with_dir(directory.path().into(), "fixture".into());
        let directory = directory.path().canonicalize().unwrap();
        let mut draft = draft(&store, Source::OpenCode, &directory).unwrap();
        draft.execution.bind_external(
            Source::OpenCode.harness(),
            directory.clone(),
            "ses_fork".into(),
        );
        store.save_session(&draft);

        let root = api_session("ses_parent", None, &directory);
        let fork = api_session("ses_fork", Some("ses_parent"), &directory);
        let task = api_session("ses_task", Some("ses_parent"), &directory);
        assert!(listable(&store, Source::OpenCode, &directory, &root));
        assert!(listable(&store, Source::OpenCode, &directory, &fork));
        assert!(!listable(&store, Source::OpenCode, &directory, &task));
    }
}
