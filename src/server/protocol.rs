use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use crate::session::{native_history::is_native_session, store::SessionStore};
use crate::util::rpc_error::RpcError;

use crate::harness::Mode;
use crate::session::store::SessionStore as Store;
use morpheus_tools::question::types::AnswerItem;

use super::edit::{self, DELETE_BATCH_SIZE};
use super::history::{self, SESSION_NOT_FOUND, SESSION_UNREADABLE, TranscriptCursor};
use super::native::{NativeCatalog, NativeEntry, NativeSource};
use super::remote::StationIdentity;
use super::turn::{ConnectionLifecycle, TurnAnswer, TurnPermission, TurnService};
use super::{
    CAPABILITY_HISTORY_READ as HISTORY_READ, CAPABILITY_HISTORY_WRITE as HISTORY_WRITE,
    CAPABILITY_SESSION_EXECUTE as SESSION_EXECUTE, REMOTE_CAPABILITIES,
};

pub(super) const JSON_RPC_VERSION: &str = "2.0";
pub(super) const PROTOCOL_VERSION: u32 = 1;

const NOT_INITIALIZED: i32 = -32001;
const ALREADY_INITIALIZED: i32 = -32002;
const UNSUPPORTED_VERSION: i32 = -32003;
const CAPABILITY_UNAVAILABLE: i32 = -32014;

enum MethodAccess {
    Capability(&'static str),
    LocalOnly,
}

fn method_access(method: &str) -> Option<MethodAccess> {
    match method {
        "session/list"
        | "session/latest"
        | "session/latest_id"
        | "session/get"
        | "session/list_page"
        | "session/poll_catalog"
        | "session/read_page" => Some(MethodAccess::Capability(HISTORY_READ)),
        "session/delete_catalog"
        | "session/edit_create"
        | "session/edit_open"
        | "session/edit_rename"
        | "session/edit_close"
        | "session/edit_read_page" => Some(MethodAccess::Capability(HISTORY_WRITE)),
        "session/turn_start"
        | "session/turn_input"
        | "session/turn_cancel"
        | "session/turn_events"
        | "session/turn_permission"
        | "session/turn_answer" => Some(MethodAccess::Capability(SESSION_EXECUTE)),
        "native/list" | "native/open" => Some(MethodAccess::LocalOnly),
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InitializeParams {
    protocol_version: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetParams {
    session_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogParams {
    before: Option<String>,
    revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PollCatalogParams {
    known_revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TranscriptParams {
    session_id: String,
    cursor: Option<TranscriptCursor>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteParams {
    session_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameParams {
    session_id: String,
    title: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnStartParams {
    session_id: String,
    prompt: String,
    mode: Option<Mode>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnInputParams {
    turn_id: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnIdParams {
    turn_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnEventsParams {
    turn_id: String,
    after: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnPermissionParams {
    turn_id: String,
    request_id: u64,
    action: TurnPermission,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnAnswerParams {
    turn_id: String,
    request_id: u64,
    answers: Option<Vec<AnswerItem>>,
    error: Option<String>,
}

const SESSION_BUSY: i32 = -32020;
const NATIVE_UNAVAILABLE: i32 = -32030;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeListParams {
    source: NativeSource,
    directory: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeOpenParams {
    source: NativeSource,
    entry: NativeEntry,
}
/// Methods that change durable state. A caller can repeat one with the same
/// operation ID and receive the first result instead of a second effect.
const REPLAYABLE_MUTATIONS: [&str; 2] = ["session/delete_catalog", "session/edit_rename"];
const MAX_OPERATION_ID_BYTES: usize = 128;
const MAX_REMEMBERED_OPERATIONS: usize = 64;

struct AcceptedOperation {
    method: String,
    params: Value,
    result: Value,
}

/// Results of recent durable mutations, keyed by the caller's operation ID.
///
/// A client that loses a reply can resend the same request on the same
/// connection and receive the stored result instead of repeating the effect.
/// The cache is bounded and belongs to one connection.
#[derive(Default)]
struct Operations {
    accepted: HashMap<String, AcceptedOperation>,
    order: VecDeque<String>,
}

impl Operations {
    fn replay(&self, id: &str, method: &str, params: &Value) -> Result<Option<Value>, RpcError> {
        match self.accepted.get(id) {
            None => Ok(None),
            Some(operation) if operation.method == method && operation.params == *params => {
                Ok(Some(operation.result.clone()))
            }
            Some(_) => Err(RpcError::new(
                RpcError::INVALID_PARAMS,
                "Operation ID was already used for another request",
            )),
        }
    }

    fn remember(&mut self, id: String, method: &str, params: &Value, result: &Value) {
        if self.accepted.contains_key(&id) {
            return;
        }
        if self.order.len() >= MAX_REMEMBERED_OPERATIONS
            && let Some(oldest) = self.order.pop_front()
        {
            self.accepted.remove(&oldest);
        }
        self.order.push_back(id.clone());
        self.accepted.insert(
            id,
            AcceptedOperation {
                method: method.to_owned(),
                params: params.clone(),
                result: result.clone(),
            },
        );
    }
}

pub(super) struct Connection {
    store: SessionStore,
    workspace: std::path::PathBuf,
    remote_identity: Option<StationIdentity>,
    initialized: bool,
    catalog: Option<(String, Arc<history::Catalog>)>,
    catalog_index: history::CatalogIndex,
    editor: edit::Editor,
    turns: TurnService,
    operations: Operations,
}

impl Connection {
    pub(super) fn new(store: &SessionStore) -> Self {
        Self::with_workspace(
            store,
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::new()),
        )
    }

    pub(super) fn with_workspace(store: &Store, workspace: std::path::PathBuf) -> Self {
        Self {
            store: store.clone(),
            workspace: workspace.clone(),
            remote_identity: None,
            initialized: false,
            catalog: None,
            catalog_index: history::CatalogIndex::default(),
            editor: edit::Editor::new(store),
            turns: TurnService::with_lifecycle(workspace, ConnectionLifecycle::new()),
            operations: Operations::default(),
        }
    }

    pub(super) fn remote_in(
        store: &Store,
        identity: StationIdentity,
        workspace: std::path::PathBuf,
    ) -> Self {
        Self {
            remote_identity: Some(identity),
            ..Self::with_workspace(store, workspace)
        }
    }

    pub(super) fn lifecycle(&self) -> Arc<ConnectionLifecycle> {
        self.turns.lifecycle()
    }

    /// Stop accepting work and wait for active turns to persist their final state
    /// until `deadline`. Returns `false` if work remains at the deadline.
    pub(super) async fn shutdown_until(&mut self, deadline: tokio::time::Instant) -> bool {
        self.turns.shutdown_until(deadline).await
    }

    pub(super) fn receive(&mut self, frame: &[u8]) -> Option<Value> {
        let request: Value = match serde_json::from_slice(frame) {
            Ok(request) => request,
            Err(_) => {
                return Some(error_response(
                    Value::Null,
                    RpcError::new(RpcError::PARSE, "Parse error"),
                ));
            }
        };
        let id = request.get("id");
        let method = request.get("method").and_then(Value::as_str);
        let params = request.get("params");
        let valid = request.get("jsonrpc").and_then(Value::as_str) == Some(JSON_RPC_VERSION)
            && id.is_none_or(|id| id.is_string() || id.is_number() || id.is_null())
            && params.is_none_or(|params| params.is_object() || params.is_array())
            && request.get("result").is_none()
            && request.get("error").is_none();

        let Some(method) = method.filter(|_| valid) else {
            return Some(error_response(
                Value::Null,
                RpcError::new(RpcError::INVALID_REQUEST, "Invalid Request"),
            ));
        };

        // The initial API has only request methods. Ignore client notifications,
        // including initialize without an ID, without emitting a response.
        let id = id?.clone();
        let params = params.cloned().unwrap_or_else(|| json!({}));
        Some(match self.dispatch(method, params) {
            Ok(result) => json!({ "jsonrpc": JSON_RPC_VERSION, "id": id, "result": result }),
            Err(error) => error_response(id, error),
        })
    }

    fn dispatch(&mut self, method: &str, params: Value) -> Result<Value, RpcError> {
        if method == "initialize" {
            return self.initialize(decode(params)?);
        }
        if !self.initialized {
            return Err(RpcError::new(
                NOT_INITIALIZED,
                "Initialize the connection first",
            ));
        }
        self.authorize_method(method)?;
        if method_access(method).is_none() {
            return Err(RpcError::new(
                RpcError::METHOD_NOT_FOUND,
                "Method not found",
            ));
        }
        for session_id in self.turns.poll_completed() {
            self.editor.after_turn(&session_id);
        }
        let mut params = params;
        let operation = operation_id(method, &params)?;
        if let Some(object) = params.as_object_mut() {
            object.remove("operation_id");
        }
        if let Some(id) = operation.as_deref()
            && let Some(result) = self.operations.replay(id, method, &params)?
        {
            return Ok(result);
        }
        if let Some(id) = operation {
            let result = self.execute(method, params.clone())?;
            self.operations.remember(id, method, &params, &result);
            Ok(result)
        } else {
            self.execute(method, params)
        }
    }

    /// Reject known methods outside the capabilities of a remote connection.
    /// Local STDIO keeps the full method surface. Unknown methods fall through
    /// to the dispatcher's method-not-found error.
    fn authorize_method(&self, method: &str) -> Result<(), RpcError> {
        if self.remote_identity.is_none() {
            return Ok(());
        }
        match method_access(method) {
            Some(MethodAccess::Capability(capability)) => {
                if REMOTE_CAPABILITIES.contains(&capability) {
                    Ok(())
                } else {
                    Err(RpcError::new(
                        CAPABILITY_UNAVAILABLE,
                        format!("Capability {capability} is not available on this connection"),
                    ))
                }
            }
            Some(MethodAccess::LocalOnly) => Err(RpcError::new(
                CAPABILITY_UNAVAILABLE,
                "Method is available on the local STDIO connection only",
            )),
            None => Ok(()),
        }
    }

    fn execute(&mut self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "session/list" => {
                let _: ListParams = decode(params)?;
                encode(self.store.list_sessions())
            }
            "session/latest" => {
                let _: ListParams = decode(params)?;
                let latest = match self.store.last_active_session() {
                    Some(mut row) => {
                        history::bound_summary(&mut row)?;
                        Some(row)
                    }
                    None => None,
                };
                encode(latest)
            }
            "session/latest_id" => {
                let _: ListParams = decode(params)?;
                encode(
                    self.store
                        .last_active_session()
                        .map(|summary| summary.session_id),
                )
            }
            "session/get" => {
                let GetParams { session_id } = decode(params)?;
                edit::validate_id(&session_id)?;
                let session = self
                    .store
                    .load_session(&session_id)
                    .filter(|session| !is_native_session(session))
                    .ok_or_else(|| {
                        RpcError::new(
                            SESSION_NOT_FOUND,
                            "Session is unavailable in this workspace",
                        )
                    })?;
                encode(session)
            }
            "session/list_page" => {
                let CatalogParams { before, revision } = decode(params)?;
                let continuing = self.catalog.as_ref().is_some_and(|(expected, catalog)| {
                    before.as_ref() == Some(expected)
                        && revision.is_none_or(|revision| revision == catalog.revision)
                });
                let catalog = if continuing {
                    self.catalog
                        .take()
                        .expect("validated catalog continuation")
                        .1
                } else if revision.is_some() {
                    return Err(RpcError::new(
                        -32009,
                        "Catalog traversal is no longer available",
                    ));
                } else {
                    self.catalog = None;
                    self.catalog_index.refresh(&self.store)?
                };
                encode(self.catalog_page(catalog, before.as_deref())?)
            }
            "session/poll_catalog" => {
                let PollCatalogParams { known_revision } = decode(params)?;
                let catalog = self.catalog_index.refresh(&self.store)?;
                let revision = catalog.revision;
                if Some(revision) == known_revision {
                    return Ok(Value::Null);
                }
                let first = self.catalog_page(catalog, None)?;
                encode(history::CatalogUpdate { revision, first })
            }
            "session/delete_catalog" => {
                let DeleteParams { session_ids } = decode(params)?;
                if session_ids.is_empty() || session_ids.len() > DELETE_BATCH_SIZE {
                    return Err(RpcError::new(
                        RpcError::INVALID_PARAMS,
                        "Invalid deletion batch size",
                    ));
                }
                let mut seen = std::collections::HashSet::new();
                for id in &session_ids {
                    edit::validate_id(id)?;
                    if !seen.insert(id) {
                        return Err(RpcError::new(
                            RpcError::INVALID_PARAMS,
                            "Invalid deletion batch IDs",
                        ));
                    }
                }
                let catalog = self.catalog_index.refresh(&self.store)?;
                encode(edit::delete_batch(&self.store, &catalog, session_ids))
            }
            "session/edit_create" => {
                let _: ListParams = decode(params)?;
                encode(self.editor.create()?)
            }
            "session/edit_open" => {
                let GetParams { session_id } = decode(params)?;
                edit::validate_id(&session_id)?;
                let catalog = self.catalog_index.refresh(&self.store)?;
                self.editor.open(session_id, &catalog)?;
                Ok(Value::Null)
            }
            "session/edit_rename" => {
                let RenameParams { session_id, title } = decode(params)?;
                if self.turns.active_session(&session_id) {
                    return Err(RpcError::new(
                        SESSION_BUSY,
                        "Session has an active turn",
                    ));
                }
                self.editor.rename(&session_id, title)?;
                Ok(Value::Null)
            }
            "session/edit_close" => {
                let GetParams { session_id } = decode(params)?;
                if self.turns.active_session(&session_id) {
                    return Err(RpcError::new(
                        SESSION_BUSY,
                        "Session has an active turn",
                    ));
                }
                self.editor.close(&session_id)?;
                Ok(Value::Null)
            }
            "session/turn_start" => {
                let TurnStartParams {
                    session_id,
                    prompt,
                    mode,
                } = decode(params)?;
                let target = self.editor.turn_target(&session_id)?;
                encode(self.turns.start(session_id, prompt, mode, target)?)
            }
            "session/turn_input" => {
                let TurnInputParams { turn_id, text } = decode(params)?;
                self.turns.input(&turn_id, text)?;
                Ok(Value::Null)
            }
            "session/turn_cancel" => {
                let TurnIdParams { turn_id } = decode(params)?;
                self.turns.cancel(&turn_id)?;
                Ok(Value::Null)
            }
            "session/turn_events" => {
                let TurnEventsParams { turn_id, after } = decode(params)?;
                encode(self.turns.events(&turn_id, after)?)
            }
            "session/turn_permission" => {
                let TurnPermissionParams {
                    turn_id,
                    request_id,
                    action,
                } = decode(params)?;
                self.turns.permission(&turn_id, request_id, action)?;
                Ok(Value::Null)
            }
            "session/turn_answer" => {
                let TurnAnswerParams {
                    turn_id,
                    request_id,
                    answers,
                    error,
                } = decode(params)?;
                self.turns
                    .answer(&turn_id, request_id, TurnAnswer { answers, error })?;
                Ok(Value::Null)
            }
            "native/list" => {
                let NativeListParams { source, directory } = decode(params)?;
                let directory = self.native_directory(directory.as_deref())?;
                let catalog = crate::assembly::agent_runtime()
                    .block_on(crate::session::native_history::list(
                        &self.store,
                        source.source(),
                        directory,
                    ))
                    .map_err(native_error)?;
                encode(NativeCatalog {
                    entries: catalog.entries.into_iter().map(NativeEntry::from).collect(),
                    diagnostics: catalog.diagnostics,
                })
            }
            "native/open" => {
                let NativeOpenParams { source, entry } = decode(params)?;
                let mut entry = entry.into_entry();
                let directory = self
                    .native_directory(Some(&entry.workspace.to_string_lossy()))?;
                entry.workspace = directory;
                let session = crate::assembly::agent_runtime()
                    .block_on(crate::session::native_history::open(
                        &self.store,
                        source.source(),
                        entry,
                    ))
                    .map_err(native_error)?;
                // The opening RPC reports the projected session; editable
                // ownership is acquired separately through edit_open.
                self.store.release_session_lock(&session.id);
                encode(session)
            }
            "session/edit_read_page" => {
                let TranscriptParams { session_id, cursor } = decode(params)?;
                let Some(revision) = self.editor.revision(&session_id)? else {
                    if cursor.is_some() {
                        return Err(RpcError::new(
                            RpcError::INVALID_PARAMS,
                            "A draft has no transcript cursor",
                        ));
                    }
                    return encode(history::TranscriptPage {
                        messages: Vec::new(),
                        next: None,
                    });
                };
                encode(history::transcript(
                    &self.store,
                    &session_id,
                    cursor,
                    Some(revision),
                )?)
            }
            "session/read_page" => {
                let TranscriptParams { session_id, cursor } = decode(params)?;
                edit::validate_id(&session_id)?;
                self.require_catalog_session(&session_id)?;
                encode(history::transcript(&self.store, &session_id, cursor, None)?)
            }
            _ => Err(RpcError::new(
                RpcError::METHOD_NOT_FOUND,
                "Method not found",
            )),
        }
    }

    /// Resolve a native directory under the station workspace. The server is
    /// bound to one workspace, so a request can never escape it.
    fn native_directory(&self, requested: Option<&str>) -> Result<std::path::PathBuf, RpcError> {
        let root = self
            .workspace
            .canonicalize()
            .map_err(|_| RpcError::new(NATIVE_UNAVAILABLE, "Workspace is unavailable"))?;
        let directory = match requested {
            Some(directory) => std::path::PathBuf::from(directory),
            None => root.clone(),
        };
        let resolved = directory
            .canonicalize()
            .map_err(|_| RpcError::new(RpcError::INVALID_PARAMS, "Invalid native workspace"))?;
        if !resolved.is_dir() || !resolved.starts_with(&root) {
            return Err(RpcError::new(
                RpcError::INVALID_PARAMS,
                "Native workspace is outside this station workspace",
            ));
        }
        Ok(resolved)
    }

    fn require_catalog_session(&mut self, session_id: &str) -> Result<(), RpcError> {
        let catalog = self.catalog_index.refresh(&self.store)?;
        if catalog.contains(session_id) {
            return Ok(());
        }
        Err(if catalog.incomplete() {
            RpcError::new(
                SESSION_UNREADABLE,
                "Could not verify session in an incomplete catalog",
            )
        } else {
            RpcError::new(
                SESSION_NOT_FOUND,
                "Session is unavailable in this workspace",
            )
        })
    }

    fn catalog_page(
        &mut self,
        catalog: Arc<history::Catalog>,
        before: Option<&str>,
    ) -> Result<history::CatalogPage, RpcError> {
        let page = catalog.page(before)?;
        self.catalog = page.next.clone().map(|next| (next, catalog));
        Ok(page)
    }

    fn initialize(&mut self, params: InitializeParams) -> Result<Value, RpcError> {
        if self.initialized {
            return Err(RpcError::new(
                ALREADY_INITIALIZED,
                "Connection already initialized",
            ));
        }
        if params.protocol_version != PROTOCOL_VERSION {
            let mut error = RpcError::new(UNSUPPORTED_VERSION, "Unsupported protocol version");
            error.data = Some(json!({ "protocol_version": PROTOCOL_VERSION }));
            return Err(error);
        }
        self.initialized = true;
        let mut initialized = json!({
            "protocol_version": PROTOCOL_VERSION,
            "server_version": env!("CARGO_PKG_VERSION"),
        });
        if let Some(identity) = &self.remote_identity {
            initialized["installation_id"] = json!(identity.installation_id);
            initialized["workspace_id"] = json!(identity.workspace_id);
            initialized["capabilities"] = json!(REMOTE_CAPABILITIES);
        }
        Ok(initialized)
    }
}

/// Read the optional retry key of a mutation and check its shape.
fn operation_id(method: &str, params: &Value) -> Result<Option<String>, RpcError> {
    let Some(id) = params.get("operation_id") else {
        return Ok(None);
    };
    if id.is_null() {
        return Ok(None);
    }
    if !REPLAYABLE_MUTATIONS.contains(&method) {
        return Err(RpcError::new(
            RpcError::INVALID_PARAMS,
            "Operation IDs are accepted for durable mutations only",
        ));
    }
    let Some(id) = id.as_str() else {
        return Err(RpcError::new(
            RpcError::INVALID_PARAMS,
            "Invalid operation ID",
        ));
    };
    if id.is_empty()
        || id.len() > MAX_OPERATION_ID_BYTES
        || !id.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(RpcError::new(
            RpcError::INVALID_PARAMS,
            "Invalid operation ID",
        ));
    }
    Ok(Some(id.to_owned()))
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, RpcError> {
    if value.is_object() {
        return serde_json::from_value(value)
            .map_err(|_| RpcError::new(RpcError::INVALID_PARAMS, "Invalid params"));
    }
    Err(RpcError::new(
        RpcError::INVALID_PARAMS,
        "Expected named params",
    ))
}

fn encode<T: Serialize>(value: T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|error| {
        log::error!("Failed to serialize app server response: {error}");
        RpcError::new(RpcError::INTERNAL, "Internal error")
    })
}

fn native_error(message: String) -> RpcError {
    RpcError::new(NATIVE_UNAVAILABLE, message)
}

fn error_response(id: Value, error: RpcError) -> Value {
    json!({ "jsonrpc": JSON_RPC_VERSION, "id": id, "error": error })
}
