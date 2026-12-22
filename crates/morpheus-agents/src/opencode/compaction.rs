//! Manual compaction of an existing native OpenCode conversation.

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use super::api::{self, MessageInfo, ModelRef, Part};
use super::http::Http;
use super::server::Server;
use super::{Backend, turn};
use crate::acp::{CwdStrictness, prepare_session_cwd};

const COMPACTION_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Deserialize)]
struct CompactionMessage {
    info: CompactionMessageInfo,
    #[serde(default)]
    parts: Vec<Part>,
}

#[derive(Deserialize)]
struct CompactionMessageInfo {
    #[serde(flatten)]
    message: MessageInfo,
    #[serde(default)]
    model: Option<ModelRef>,
    /// User messages carry a diff-summary object here; assistant compaction
    /// messages carry `true`. Only the boolean flag marks a compaction summary.
    #[serde(default)]
    summary: Option<serde_json::Value>,
}

impl CompactionMessageInfo {
    fn is_summary(&self) -> bool {
        self.summary.as_ref().and_then(serde_json::Value::as_bool) == Some(true)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompactionOutcome {
    Compacted,
    NothingToCompact,
    Cancelled,
}

/// Compact the given OpenCode session on its own headless server.
///
/// This operation owns its server process. Dropping it on cancellation stops
/// its work without shutting down the connection used by chat turns.
///
/// # Errors
///
/// Returns the server error, a missing session or model, or an unconfirmed
/// summary. A staged provider revert must be resolved before compaction.
pub async fn compact_session(
    backend: Backend,
    workspace: &Path,
    session_id: &str,
    picks: &[(String, String)],
    cancel: impl Future<Output = ()>,
) -> Result<CompactionOutcome, String> {
    if !api::is_session_id(session_id) {
        return Err("The OpenCode session id is invalid.".into());
    }
    let cwd = prepare_session_cwd(workspace, CwdStrictness::Strict);
    tokio::select! {
        biased;
        () = cancel => Ok(CompactionOutcome::Cancelled),
        result = async {
            let server = Server::start(&cwd, backend)?;
            server.ensure_ready().await?;
            tokio::time::timeout(COMPACTION_TIMEOUT, compact_with(server.http(), session_id, turn::model_from_picks(picks)))
                .await
                .map_err(|_| "OpenCode compaction timed out.")?
        } => result,
    }
}

pub(super) async fn compact_with(
    http: &Http,
    id: &str,
    picked_model: Option<ModelRef>,
) -> Result<CompactionOutcome, String> {
    let session_path = format!("/session/{id}");
    let session = http
        .get_optional::<api::Session>(&session_path)
        .await?
        .filter(|session| session.id == id)
        .ok_or("The bound OpenCode session is unavailable.")?;
    if session.revert.is_some() {
        return Err("Resolve the pending revert in OpenCode before compacting.".into());
    }

    let messages_path = format!("{session_path}/message");
    let history = http.get::<Vec<CompactionMessage>>(&messages_path).await?;
    if !history.iter().any(|message| {
        message.info.message.is_assistant()
            && !message.info.is_summary()
            && message.info.message.error.is_none()
            && !message.parts.is_empty()
    }) {
        return Ok(CompactionOutcome::NothingToCompact);
    }
    let model = picked_model
        .or_else(|| {
            history
                .iter()
                .rev()
                .filter(|message| message.info.message.role == "user")
                .find_map(|message| message.info.model.clone())
        })
        .ok_or("OpenCode did not report a model for this session.")?;
    let last_id = &history
        .last()
        .expect("history has an assistant message")
        .info
        .message
        .id;
    http.post_operation(
        &format!("{session_path}/summarize"),
        &serde_json::json!({
            "providerID": model.provider,
            "modelID": model.model,
            "auto": false,
        }),
    )
    .await?;

    // The endpoint also returns HTTP 200 after a model error. Check the
    // persisted result, excluding any summary from before this request.
    let updated = http.get::<Vec<CompactionMessage>>(&messages_path).await?;
    let previous_end = updated
        .iter()
        .position(|message| &message.info.message.id == last_id)
        .ok_or("OpenCode did not retain the source history during compaction.")?;
    let summary = updated[previous_end + 1..]
        .iter()
        .rev()
        .find(|message| message.info.message.is_assistant() && message.info.is_summary())
        .ok_or("OpenCode did not record a new summary.")?;
    if let Some(error) = &summary.info.message.error {
        return Err(error.message());
    }
    if !summary.parts.iter().any(
        |part| matches!(part, Part::Text(text) if !text.text.trim().is_empty() && !text.ignored),
    ) {
        return Err("OpenCode recorded an empty summary.".into());
    }
    Ok(CompactionOutcome::Compacted)
}
