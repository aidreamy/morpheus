//! One local app-server connection per workspace.

mod catalog;
mod connection;
mod editor;

pub(super) use catalog::poll_catalog;
pub(super) use connection::{CatalogRpc, Connection, decode_response};
pub use editor::LocalEditor;

use std::io;
use std::path::PathBuf;
use std::process::Stdio;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::Mutex;

use super::edit::{DELETE_BATCH_SIZE, DeleteBatch};
use super::history::{CatalogPage, CatalogSnapshot, TranscriptCursor, TranscriptPage};
use super::native::{NativeCatalog, NativeEntry, NativeSource};
use crate::session::store::SessionSummary;


#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("app server I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("app server closed the connection")]
    Disconnected,
    #[error("app server request timed out")]
    Timeout,
    #[error("app server request exceeds the STDIO size limit")]
    RequestTooLarge,
    #[error("app server rejected the WebSocket upgrade with HTTP {0}")]
    HttpStatus(u16),
    #[error("app server WebSocket failed: {0}")]
    WebSocket(#[source] Box<tokio_tungstenite::tungstenite::Error>),
    #[error("app server belongs to a different installation or workspace")]
    StationMismatch,
    #[error("app server returned an invalid response: {0}")]
    InvalidResponse(&'static str),
    #[error("app server returned RPC error {code}: {message}")]
    Rpc { code: i32, message: String },
}

/// Result counts from a catalog deletion request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeleteSummary {
    /// Sessions the server confirmed as kept.
    pub kept: usize,
    /// Sessions whose deletion outcome could not be confirmed.
    pub indeterminate: usize,
}

/// One local app-server connection for a workspace.
///
/// The process is started and initialized on the first call. The local
/// STDIO profile accepts one in-flight request at a time.
pub struct LocalClient {
    state: Mutex<ClientState>,
}

struct ClientState {
    command: Command,
    connection: Option<Connection>,
}

impl ClientState {
    async fn connect(&mut self) -> Result<Connection, ClientError> {
        match self.connection.take() {
            Some(connection) => Ok(connection),
            None => Connection::start(&mut self.command).await,
        }
    }

    fn finish<T>(
        &mut self,
        connection: Connection,
        result: Result<T, ClientError>,
    ) -> Result<T, ClientError> {
        if matches!(
            result,
            Ok(_) | Err(ClientError::Rpc { .. } | ClientError::RequestTooLarge)
        ) {
            self.connection = Some(connection);
        }
        result
    }
}

impl LocalClient {
    /// Prepare the command for the installed application binary. Its workspace
    /// and environment come from the caller. The client supplies the server
    /// arguments and pipe configuration.
    pub fn new(mut command: Command) -> Self {
        configure(&mut command);
        Self {
            state: Mutex::new(ClientState {
                command,
                connection: None,
            }),
        }
    }

    pub fn for_current_executable(workspace: impl Into<PathBuf>) -> io::Result<Self> {
        let mut command = Command::new(std::env::current_exe()?);
        command.current_dir(workspace.into());
        Ok(Self::new(command))
    }

    pub async fn latest_session(&self) -> Result<Option<SessionSummary>, ClientError> {
        self.call("session/latest", json!({})).await
    }

    pub async fn latest_session_id(&self) -> Result<Option<String>, ClientError> {
        self.call("session/latest_id", json!({})).await
    }

    pub async fn list_page(&self, before: Option<&str>) -> Result<CatalogPage, ClientError> {
        self.call("session/list_page", json!({ "before": before }))
            .await
    }

    /// Fetch a complete catalog traversal or return None if the revision is unchanged.
    /// Concurrent callers cannot replace the server-side snapshot mid-traversal.
    pub async fn poll_catalog(
        &self,
        known_revision: Option<u64>,
    ) -> Result<Option<CatalogSnapshot>, ClientError> {
        let mut state = self.state.lock().await;
        let mut connection = state.connect().await?;
        let result = poll_catalog(&mut connection, known_revision).await;
        state.finish(connection, result)
    }

    pub async fn read_page(
        &self,
        session_id: &str,
        cursor: Option<&TranscriptCursor>,
    ) -> Result<TranscriptPage, ClientError> {
        self.call(
            "session/read_page",
            json!({ "session_id": session_id, "cursor": cursor }),
        )
        .await
    }

    pub async fn native_list(
        &self,
        source: NativeSource,
        directory: Option<&str>,
    ) -> Result<NativeCatalog, ClientError> {
        self.call(
            "native/list",
            json!({ "source": source, "directory": directory }),
        )
        .await
    }

    pub async fn native_open(
        &self,
        source: NativeSource,
        entry: NativeEntry,
    ) -> Result<crate::types::Session, ClientError> {
        self.call("native/open", json!({ "source": source, "entry": entry }))
            .await
    }

    /// Delete closed local histories. Returns confirmed keeps separately from
    /// outcomes the server could not confirm. A transport failure leaves the
    /// current batch's outcome unknown.
    pub async fn delete_catalog_sessions(
        &self,
        mut ids: Vec<String>,
    ) -> Result<DeleteSummary, ClientError> {
        let mut kept = 0;
        let mut indeterminate = 0;
        while !ids.is_empty() {
            let mut linked = Vec::new();
            let mut deleted = 0;
            for batch in ids.chunks(DELETE_BATCH_SIZE) {
                let result: DeleteBatch = self
                    .call("session/delete_catalog", json!({ "session_ids": batch }))
                    .await?;
                let mut returned = std::collections::HashSet::new();
                if result.deleted > batch.len()
                    || result.kept > batch.len()
                    || result.indeterminate > batch.len()
                    || result.linked.len() > batch.len()
                    || result.deleted
                        + result.kept
                        + result.indeterminate
                        + result.linked.len()
                        != batch.len()
                    || !result
                        .linked
                        .iter()
                        .all(|id| batch.contains(id) && returned.insert(id))
                {
                    return Err(ClientError::InvalidResponse(
                        "Invalid catalog deletion receipt",
                    ));
                }
                kept += result.kept;
                indeterminate += result.indeterminate;
                deleted += result.deleted;
                linked.extend(result.linked);
            }
            if deleted == 0 {
                return Ok(DeleteSummary {
                    kept: kept + linked.len(),
                    indeterminate,
                });
            }
            ids = linked;
        }
        Ok(DeleteSummary {
            kept,
            indeterminate,
        })
    }

    /// Close stdin and reap the child. Another request can start a fresh child.
    pub async fn shutdown(&self) -> io::Result<()> {
        let mut state = self.state.lock().await;
        if let Some(connection) = state.connection.take() {
            connection.shutdown().await?;
        }
        Ok(())
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
    ) -> Result<T, ClientError> {
        let mut state = self.state.lock().await;
        // Keep ownership while awaiting I/O. Cancellation can leave a partial
        // request or a pending reply, so dropping this call must drop the child.
        let mut connection = state.connect().await?;
        let result = connection.call(method, params).await;
        state.finish(connection, result)
    }
}

pub(super) fn configure(command: &mut Command) {
    command
        .args(["server", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
}

