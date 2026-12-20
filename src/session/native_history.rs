//! Provider-owned history and its local display projection.

use std::path::{Path, PathBuf};

use morpheus_agents::opencode::{Backend, api, server::Server};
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

pub async fn list(source: Source, directory: PathBuf) -> Result<Catalog, String> {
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
        .filter(|session| {
            valid_id(&session.id)
                && session.parent_id.is_none()
                && session.time.archived.is_none()
                && same_workspace(&session.directory, &directory)
        })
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
/// carry provider ids; live turns use local ids and align by role order.
fn provider_message_id(
    session: &Session,
    messages: &[api::MessageWithParts],
    local_id: &str,
) -> Result<String, String> {
    if messages.iter().any(|message| message.info.id == local_id) {
        return Ok(local_id.to_string());
    }
    let index = session
        .messages
        .iter()
        .position(|message| message.id == local_id)
        .ok_or("The message is not in this chat.")?;
    let local = &session.messages[index];
    let ordinal = session.messages[..=index]
        .iter()
        .filter(|message| message.role == local.role)
        .count()
        .saturating_sub(1);
    let role = match local.role {
        crate::types::MessageRole::User => "user",
        crate::types::MessageRole::Assistant => "assistant",
    };
    messages
        .iter()
        .filter(|message| message.info.role == role)
        .nth(ordinal)
        .map(|message| message.info.id.clone())
        .filter(|id| !id.is_empty())
        .ok_or("The message has no matching provider message.".into())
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
    let message = provider_message_id(session, &messages, local_message_id)?;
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
    let message = provider_message_id(session, &messages, local_message_id)?;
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
            Part::Tool(ToolPart {
                tool: tool.tool,
                input: tool.state.input().cloned().unwrap_or_default(),
                output: tool.state.output().map(str::to_owned),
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
}
