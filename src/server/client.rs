use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

use super::edit::{DELETE_BATCH_SIZE, DeleteBatch, SessionDraft};
use super::history::{
    CatalogPage, CatalogSnapshot, CatalogUpdate, TranscriptCursor, TranscriptPage,
};
use super::protocol::{JSON_RPC_VERSION, PROTOCOL_VERSION};
use super::{MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES};
use crate::session::store::SessionSummary;
use crate::util::rpc_error::RpcError;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const EXIT_TIMEOUT: Duration = Duration::from_secs(2);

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

    /// Delete closed local histories. Returns the number kept by the server.
    /// A transport failure leaves the current batch's outcome unknown.
    pub async fn delete_catalog_sessions(
        &self,
        mut ids: Vec<String>,
    ) -> Result<usize, ClientError> {
        let mut kept = 0;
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
                    || result.linked.len() > batch.len()
                    || result.deleted + result.kept + result.linked.len() != batch.len()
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
                deleted += result.deleted;
                linked.extend(result.linked);
            }
            if deleted == 0 {
                return Ok(kept + linked.len());
            }
            ids = linked;
        }
        Ok(kept)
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

/// A dedicated connection for edit claims. A failed or cancelled exchange
/// drops the child and ends its claims. Opening a new editor is explicit.
pub struct LocalEditor {
    connection: Option<Connection>,
}

impl LocalEditor {
    pub async fn connect(mut command: Command) -> Result<Self, ClientError> {
        configure(&mut command);
        let connection = Connection::start(&mut command).await?;
        Ok(Self {
            connection: Some(connection),
        })
    }

    pub async fn create(&mut self) -> Result<SessionDraft, ClientError> {
        self.call("session/edit_create", json!({})).await
    }

    pub async fn open(&mut self, id: &str) -> Result<(), ClientError> {
        self.call("session/edit_open", json!({ "session_id": id }))
            .await
    }

    pub async fn rename(&mut self, id: &str, title: &str) -> Result<(), ClientError> {
        self.call(
            "session/edit_rename",
            json!({ "session_id": id, "title": title }),
        )
        .await
    }

    pub async fn close(&mut self, id: &str) -> Result<(), ClientError> {
        self.call("session/edit_close", json!({ "session_id": id }))
            .await
    }

    pub async fn read_page(
        &mut self,
        id: &str,
        cursor: Option<&TranscriptCursor>,
    ) -> Result<TranscriptPage, ClientError> {
        self.call(
            "session/edit_read_page",
            json!({ "session_id": id, "cursor": cursor }),
        )
        .await
    }

    pub async fn shutdown(mut self) -> io::Result<()> {
        if let Some(connection) = self.connection.take() {
            connection.shutdown().await?;
        }
        Ok(())
    }

    async fn call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, ClientError> {
        let mut connection = self.connection.take().ok_or(ClientError::Disconnected)?;
        let result = connection.call(method, params).await;
        if matches!(
            result,
            Ok(_) | Err(ClientError::Rpc { .. } | ClientError::RequestTooLarge)
        ) {
            self.connection = Some(connection);
        }
        result
    }
}

fn configure(command: &mut Command) {
    command
        .args(["server", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
}

struct Connection {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    next_id: u64,
}

impl Connection {
    async fn shutdown(self) -> io::Result<()> {
        let Self {
            mut child,
            input,
            output,
            ..
        } = self;
        drop(input);
        drop(output);
        match timeout(EXIT_TIMEOUT, child.wait()).await {
            Ok(result) => {
                result?;
            }
            Err(_) => child.kill().await?,
        }
        Ok(())
    }

    async fn start(command: &mut Command) -> Result<Self, ClientError> {
        let mut child = command.spawn()?;
        let input = child.stdin.take().expect("piped app server stdin");
        let output = BufReader::new(child.stdout.take().expect("piped app server stdout"));
        let mut connection = Self {
            child,
            input,
            output,
            next_id: 1,
        };
        let result: Value = connection
            .call(
                "initialize",
                json!({ "protocol_version": PROTOCOL_VERSION }),
            )
            .await?;
        if result["protocol_version"].as_u64() != Some(u64::from(PROTOCOL_VERSION)) {
            return Err(ClientError::InvalidResponse("wrong protocol version"));
        }
        Ok(connection)
    }

    async fn call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, ClientError> {
        timeout(REQUEST_TIMEOUT, self.exchange(method, params))
            .await
            .map_err(|_| ClientError::Timeout)?
    }

    async fn exchange<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut request = json!({
            "jsonrpc": JSON_RPC_VERSION,
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string()
        .into_bytes();
        request.push(b'\n');
        if request.len() as u64 > MAX_REQUEST_BYTES {
            return Err(ClientError::RequestTooLarge);
        }
        self.input.write_all(&request).await?;
        self.input.flush().await?;

        let mut response = Vec::new();
        let len = (&mut self.output)
            .take(MAX_RESPONSE_BYTES + 1)
            .read_until(b'\n', &mut response)
            .await?;
        if len == 0 || (response.last() != Some(&b'\n') && len as u64 <= MAX_RESPONSE_BYTES) {
            return Err(ClientError::Disconnected);
        }
        if len as u64 > MAX_RESPONSE_BYTES {
            return Err(ClientError::InvalidResponse(
                "response exceeds the STDIO size limit",
            ));
        }

        decode_response(id, &response)
    }
}

pub(super) trait CatalogRpc {
    async fn catalog_call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, ClientError>;
}

impl CatalogRpc for Connection {
    async fn catalog_call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, ClientError> {
        self.call(method, params).await
    }
}

pub(super) async fn poll_catalog(
    connection: &mut impl CatalogRpc,
    known_revision: Option<u64>,
) -> Result<Option<CatalogSnapshot>, ClientError> {
    let Some(update) = connection
        .catalog_call::<Option<CatalogUpdate>>(
            "session/poll_catalog",
            json!({ "known_revision": known_revision }),
        )
        .await?
    else {
        return Ok(None);
    };
    let CatalogUpdate { revision, first } = update;
    validate_catalog_page(&first, None)?;
    let mut snapshot = CatalogSnapshot {
        revision,
        rows: first.rows,
        unreadable_files: first.unreadable_files,
    };
    let mut cursor = first.next;
    while let Some(before) = cursor {
        let page: CatalogPage = connection
            .catalog_call(
                "session/list_page",
                json!({ "before": before, "revision": revision }),
            )
            .await?;
        validate_catalog_page(&page, Some(&before))?;
        snapshot.rows.extend(page.rows);
        snapshot.unreadable_files = snapshot.unreadable_files.max(page.unreadable_files);
        cursor = page.next;
    }
    Ok(Some(snapshot))
}

fn validate_catalog_page(page: &CatalogPage, before: Option<&str>) -> Result<(), ClientError> {
    let descending = page
        .rows
        .windows(2)
        .all(|rows| rows[0].session_id > rows[1].session_id);
    let advances = before.is_none_or(|cursor| {
        page.rows
            .first()
            .is_none_or(|row| row.session_id.as_str() < cursor)
    });
    let next_matches = page
        .next
        .as_ref()
        .is_none_or(|next| page.rows.last().is_some_and(|row| row.session_id == *next));
    if !descending || !advances || !next_matches {
        return Err(ClientError::InvalidResponse("invalid catalog pagination"));
    }
    Ok(())
}

pub(super) fn decode_response<T: DeserializeOwned>(
    id: u64,
    response: &[u8],
) -> Result<T, ClientError> {
    let mut response: Value = serde_json::from_slice(response)
        .map_err(|_| ClientError::InvalidResponse("malformed JSON"))?;
    if response["jsonrpc"].as_str() != Some(JSON_RPC_VERSION) || response["id"].as_u64() != Some(id)
    {
        return Err(ClientError::InvalidResponse(
            "unexpected version or request ID",
        ));
    }
    let object = response.as_object_mut().expect("validated response object");
    match (object.remove("result"), object.remove("error")) {
        (Some(result), None) => serde_json::from_value(result)
            .map_err(|_| ClientError::InvalidResponse("unexpected result")),
        (None, Some(error)) => {
            let error: RpcError = serde_json::from_value(error)
                .map_err(|_| ClientError::InvalidResponse("malformed error object"))?;
            Err(ClientError::Rpc {
                code: error.code,
                message: error.message,
            })
        }
        _ => Err(ClientError::InvalidResponse(
            "expected a result or an error",
        )),
    }
}
