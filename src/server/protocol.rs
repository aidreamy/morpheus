use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use crate::session::{native_history::is_native_session, store::SessionStore};
use crate::util::rpc_error::RpcError;

use super::edit::{self, DELETE_BATCH_SIZE};
use super::history::{self, SESSION_NOT_FOUND, SESSION_UNREADABLE, TranscriptCursor};
use super::remote::StationIdentity;

pub(super) const JSON_RPC_VERSION: &str = "2.0";
pub(super) const PROTOCOL_VERSION: u32 = 1;

const NOT_INITIALIZED: i32 = -32001;
const ALREADY_INITIALIZED: i32 = -32002;
const UNSUPPORTED_VERSION: i32 = -32003;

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

/// Methods that change durable state. A caller can repeat one with the same
/// operation ID and receive the first result instead of a second effect.
const MUTATING_METHODS: [&str; 5] = [
    "session/delete_catalog",
    "session/edit_create",
    "session/edit_open",
    "session/edit_rename",
    "session/edit_close",
];
const MAX_OPERATION_ID_BYTES: usize = 128;
const MAX_REMEMBERED_OPERATIONS: usize = 64;

/// Results of recent mutations, keyed by the caller's operation ID.
///
/// A client that loses a reply can resend the same request on the same
/// connection and receive the stored result instead of repeating the effect.
/// The cache is bounded and belongs to one connection.
#[derive(Default)]
struct Operations {
    accepted: HashMap<String, (String, Value)>,
    order: VecDeque<String>,
}

impl Operations {
    fn replay(&self, id: &str, method: &str) -> Result<Option<Value>, RpcError> {
        match self.accepted.get(id) {
            None => Ok(None),
            Some((first, result)) if first == method => Ok(Some(result.clone())),
            Some(_) => Err(RpcError::new(
                RpcError::INVALID_PARAMS,
                "Operation ID was already used for another request",
            )),
        }
    }

    fn remember(&mut self, id: String, method: &str, result: &Value) {
        if self.accepted.contains_key(&id) {
            return;
        }
        if self.order.len() >= MAX_REMEMBERED_OPERATIONS
            && let Some(oldest) = self.order.pop_front()
        {
            self.accepted.remove(&oldest);
        }
        self.order.push_back(id.clone());
        self.accepted.insert(id, (method.to_owned(), result.clone()));
    }
}

pub(super) struct Connection {
    store: SessionStore,
    remote_identity: Option<StationIdentity>,
    initialized: bool,
    catalog: Option<(String, Arc<history::Catalog>)>,
    catalog_index: history::CatalogIndex,
    editor: edit::Editor,
    operations: Operations,
}

impl Connection {
    pub(super) fn new(store: &SessionStore) -> Self {
        Self {
            store: store.clone(),
            remote_identity: None,
            initialized: false,
            catalog: None,
            catalog_index: history::CatalogIndex::default(),
            editor: edit::Editor::new(store),
            operations: Operations::default(),
        }
    }

    pub(super) fn remote(store: &SessionStore, identity: StationIdentity) -> Self {
        Self {
            remote_identity: Some(identity),
            ..Self::new(store)
        }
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
        if self.remote_identity.is_some()
            && !matches!(
                method,
                "session/poll_catalog" | "session/list_page" | "session/read_page"
            )
        {
            return Err(RpcError::new(
                RpcError::METHOD_NOT_FOUND,
                "Method not available on this transport",
            ));
        }
        let mut params = params;
        let operation = operation_id(method, &params)?;
        if operation.is_some()
            && let Some(object) = params.as_object_mut()
        {
            object.remove("operation_id");
        }
        if let Some(id) = operation.as_deref()
            && let Some(result) = self.operations.replay(id, method)?
        {
            return Ok(result);
        }
        let result = self.execute(method, params)?;
        if let Some(id) = operation {
            self.operations.remember(id, method, &result);
        }
        Ok(result)
    }

    fn execute(&mut self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "session/list" => {
                let _: ListParams = decode(params)?;
                encode(self.store.list_sessions())
            }
            "session/latest" => {
                let _: ListParams = decode(params)?;
                let latest = self.store.last_active_session().map(|mut row| {
                    history::bound_display_title(&mut row.title);
                    row
                });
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
                validate_session_id(&session_id)?;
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
                self.editor.rename(&session_id, title)?;
                Ok(Value::Null)
            }
            "session/edit_close" => {
                let GetParams { session_id } = decode(params)?;
                self.editor.close(&session_id)?;
                Ok(Value::Null)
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
                if self.remote_identity.is_some() {
                    let catalog = self.catalog_index.refresh(&self.store)?;
                    if !catalog.contains(&session_id) {
                        return Err(if catalog.incomplete() {
                            RpcError::new(
                                SESSION_UNREADABLE,
                                "Could not verify session in an incomplete catalog",
                            )
                        } else {
                            RpcError::new(
                                SESSION_NOT_FOUND,
                                "Session is unavailable in this workspace",
                            )
                        });
                    }
                }
                encode(history::transcript(&self.store, &session_id, cursor, None)?)
            }
            _ => Err(RpcError::new(
                RpcError::METHOD_NOT_FOUND,
                "Method not found",
            )),
        }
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
            initialized["capabilities"] = json!(["history.read"]);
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
    if !MUTATING_METHODS.contains(&method) {
        return Err(RpcError::new(
            RpcError::INVALID_PARAMS,
            "Operation IDs are accepted for mutations only",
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

fn validate_session_id(session_id: &str) -> Result<(), RpcError> {
    if session_id.is_empty()
        || !session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(RpcError::new(
            RpcError::INVALID_PARAMS,
            "Invalid session ID",
        ));
    }
    Ok(())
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

fn error_response(id: Value, error: RpcError) -> Value {
    json!({ "jsonrpc": JSON_RPC_VERSION, "id": id, "error": error })
}
