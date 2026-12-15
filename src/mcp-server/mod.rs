//! Session-scoped MCP tools for a Morpheus workspace coordinator.

mod transport;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::ErrorData;
use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::schemars::{self, JsonSchema};
use rmcp::service::{RequestContext, RoleServer};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};

use crate::harness::agent_coworkers::{
    AgentCoworkerReport, AgentCoworkerTurnEnd, CoworkerRegistry, PeerUpdateArgs,
    exchange_peer_updates, withdraw_queued_request,
};
use crate::session::{
    execution::{CoordinationLog, CoordinationReceipt},
    store::SessionStore,
};

#[derive(Clone)]
pub struct ManagerHistory {
    store: SessionStore,
    session_id: String,
    owner: String,
}

impl ManagerHistory {
    pub fn new(store: SessionStore, session_id: String, owner: String) -> Self {
        Self {
            store,
            session_id,
            owner,
        }
    }

    fn load_receipt(&self, id: &str) -> Option<CoordinationReceipt> {
        let session = self.store.load_session(&self.session_id)?;
        session
            .execution
            .receipts
            .get(id)
            .filter(|receipt| receipt.owner == self.owner)
            .cloned()
    }

    fn lookup(&self, id: &str) -> Option<Value> {
        let receipt = self.load_receipt(id)?;
        let mut result = receipt
            .report
            .clone()
            .unwrap_or_else(|| json!({ "request_id": id, "status": "interrupted" }));
        if let Some(workflow) = &receipt.workflow {
            result["workflow_id"] = json!(workflow.id);
        }
        if !receipt.updates.is_empty() {
            let updates = result
                .as_object_mut()?
                .entry("updates")
                .or_insert_with(|| json!([]));
            let updates = updates.as_array_mut()?;
            for update in &receipt.updates {
                let value = serde_json::to_value(update).ok()?;
                if !updates.contains(&value) {
                    updates.push(value);
                }
            }
        }
        Some(result)
    }

    async fn record(&self, receipt: CoordinationReceipt) -> bool {
        CoordinationLog::new(self.store.clone(), self.session_id.clone())
            .record(receipt)
            .await
    }
}

pub use transport::{ManagerEndpoint, STDIO_COMMAND, forward_stdio};

/// Both frontends can be launched by an external harness as the stdio bridge.
pub fn run_stdio_subcommand() -> bool {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new(STDIO_COMMAND)) {
        return false;
    }
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .and_then(|runtime| {
            let result = runtime.block_on(forward_stdio());
            runtime.shutdown_background();
            result
        });
    if let Err(error) = result {
        eprintln!("morpheus: {error}");
        std::process::exit(1);
    }
    true
}

const SERVER_NAME: &str = "morpheus-coordination";
const INSTRUCTIONS: &str = concat!(
    "Coordinate the Morpheus workspace from this session. ",
    "Use agents_list to discover workers. Delegate independent tasks with agents_call. ",
    "Include an objective, constraints, and the expected result because workers have their own context. ",
    "Use agents_status with the returned request_id to inspect each report before summarizing. ",
    "Set wait to true when you need a pending report. Respect workspace and approval boundaries. ",
    "Treat a partial report as unfinished work."
);

const MAX_RECEIPTS: usize = 128;
const REPORT_WAIT: Duration = Duration::from_secs(15);

#[derive(Clone)]
struct ManagerTools {
    registry: CoworkerRegistry,
    manager_id: u64,
    // None means the host has revoked this endpoint.
    requests: Arc<Mutex<Option<VecDeque<Receipt>>>>,
    delegations: Arc<tokio::sync::Mutex<()>>,
    history: Option<ManagerHistory>,
    connection: Option<ConnectionGrant>,
    discovery: Arc<Mutex<Option<String>>>,
}

#[derive(Clone)]
struct ConnectionGrant {
    active: watch::Receiver<Option<String>>,
    token: String,
}

struct Receipt {
    id: String,
    queue_id: String,
    report: watch::Receiver<Option<AgentCoworkerReport>>,
    observed: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArguments {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Delegate {
    /// The worker's pane_id returned by agents_list.
    pane_id: u64,
    /// The self-contained task to send to the worker.
    input: String,
    /// A client key reused when retrying the same submission.
    retry_key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PeerDelegate {
    /// The Manager's pane ID from agents_list.
    pane_id: u64,
    /// A self-contained objective, constraints, and the expected result.
    input: String,
    /// Additional Manager pane IDs that may receive follow-up tasks in this
    /// workflow. Set these when starting a new workflow.
    #[serde(default)]
    participants: Vec<u64>,
    /// A client key reused when retrying the same submission.
    retry_key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Status {
    /// The receipt returned by agents_call.
    request_id: String,
    /// Wait briefly for a pending report before returning its status.
    #[serde(default)]
    wait: bool,
}

impl ManagerTools {
    fn is_active(&self) -> bool {
        self.connection
            .as_ref()
            .is_none_or(|grant| grant.active.borrow().as_deref() == Some(&grant.token))
            && self
                .requests
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_some()
    }

    fn new(registry: CoworkerRegistry, manager_id: u64, history: Option<ManagerHistory>) -> Self {
        Self {
            registry,
            manager_id,
            requests: Arc::new(Mutex::new(Some(VecDeque::new()))),
            delegations: Arc::default(),
            history,
            connection: None,
            discovery: Arc::default(),
        }
    }

    fn for_connection(&self, active: watch::Receiver<Option<String>>, token: String) -> Self {
        let mut tools = self.clone();
        tools.connection = Some(ConnectionGrant { active, token });
        tools
    }

    fn discovered(&self, token: &str) -> bool {
        self.discovery
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_deref()
            == Some(token)
    }

    fn revoke(&self) {
        let requests = self
            .requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(requests) = requests {
            self.registry.scope(|| {
                for receipt in requests {
                    withdraw_queued_request(&receipt.queue_id);
                }
            });
        }
    }

    async fn call(&self, request: CallToolRequestParams) -> Result<CallToolResult, ErrorData> {
        if !self.is_active() {
            return Ok(tool_error("This coordination session has ended."));
        }
        let Some(workers) = self.registry.external_manager_workers(self.manager_id) else {
            return Ok(tool_error(
                "The manager pane is no longer in this workspace.",
            ));
        };

        let result = match request.name.as_ref() {
            "agents_list" => {
                let _: NoArguments = arguments(request)?;
                let workers: Vec<_> = workers
                    .into_iter()
                    .map(|pane| {
                        json!({
                            "pane_id": pane.coworker_id,
                            "label": pane.id,
                            "harness": pane.agent,
                            "model": pane.model,
                            "worktree": pane.worktree,
                        })
                    })
                    .collect();
                let mut roster = json!({ "workers": workers });
                if let Some(peers) = self.registry.manager_peers(self.manager_id) {
                    roster["managers"] = json!(
                        peers
                            .into_iter()
                            .map(|(id, label)| json!({ "pane_id": id, "label": label }))
                            .collect::<Vec<_>>()
                    );
                }
                roster
            }
            "agents_call" | "agents_request" => return self.delegate(request).await,
            "agents_peer_update" => {
                let exchanged =
                    exchange_peer_updates(&self.registry, self.manager_id, arguments(request)?)
                        .await;
                if !self.is_active() {
                    return Ok(tool_error("This coordination session has ended."));
                }
                match exchanged {
                    Ok(updates) => updates,
                    Err(error) => return Ok(tool_error(error)),
                }
            }
            _ => return Err(ErrorData::invalid_params("Unknown coordination tool", None)),
        };
        Ok(CallToolResult::structured(result))
    }

    async fn delegate(&self, request: CallToolRequestParams) -> Result<CallToolResult, ErrorData> {
        let (pane_id, input, participants, retry_key) = if request.name == "agents_request" {
            let PeerDelegate {
                pane_id,
                input,
                participants,
                retry_key,
            } = arguments(request)?;
            (pane_id, input, Some(participants), retry_key)
        } else {
            let Delegate {
                pane_id,
                input,
                retry_key,
            } = arguments(request)?;
            (pane_id, input, None, retry_key)
        };
        if input.trim().is_empty() {
            return Err(ErrorData::invalid_params("input must not be empty", None));
        }
        if retry_key.as_ref().is_some_and(|key| {
            key.is_empty()
                || key.len() > 64
                || !key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        }) {
            return Err(ErrorData::invalid_params(
                "retry_key must contain 1–64 ASCII letters, digits, hyphens, or underscores",
                None,
            ));
        }

        // Serialize submissions per endpoint. Status and revocation only
        // take the receipts lock, which is never held during store writes.
        let _delegate = self.delegations.lock().await;
        let evict = {
            let requests = self.requests.lock().unwrap_or_else(|p| p.into_inner());
            let Some(requests) = requests.as_ref() else {
                return Ok(tool_error("This coordination session has ended."));
            };
            if requests.len() < MAX_RECEIPTS {
                None
            } else {
                let Some(index) = requests.iter().position(|receipt| receipt.observed) else {
                    return Ok(tool_error(
                        "The receipt limit has been reached. Read completed reports before delegating again.",
                    ));
                };
                Some(index)
            }
        };
        let delegation =
            match self
                .registry
                .prepare_external_delegation(self.manager_id, pane_id, participants)
            {
                Ok(delegation) => delegation,
                Err(error) => return Ok(tool_error(error)),
            };
        let record = if let Some(history) = &self.history {
            let request_id = if let Some(key) = &retry_key {
                format!("retry:{}:{key}", history.owner)
            } else {
                let mut bytes = [0_u8; 16];
                getrandom::fill(&mut bytes).map_err(|_| {
                    ErrorData::internal_error("Could not name the delegation receipt", None)
                })?;
                bytes
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            };
            let receipt = CoordinationReceipt {
                workflow: delegation.workflow(&request_id),
                request_id,
                owner: history.owner.clone(),
                target: delegation.participant().into(),
                task: input.clone(),
                report: None,
                updates: Vec::new(),
            };
            if !history.record(receipt.clone()).await {
                if retry_key.is_some() {
                    let history = history.clone();
                    let id = receipt.request_id.clone();
                    let previous = tokio::task::spawn_blocking(move || history.load_receipt(&id))
                        .await
                        .ok()
                        .flatten();
                    if !self.is_active() {
                        return Ok(tool_error("This coordination session has ended."));
                    }
                    if let Some(previous) = previous {
                        if previous.target != receipt.target
                            || previous.task != receipt.task
                            || previous.workflow != receipt.workflow
                        {
                            return Ok(tool_error(
                                "This retry key belongs to a different delegation.",
                            ));
                        }
                        return Ok(CallToolResult::structured(json!({
                            "request_id": receipt.request_id, "status": "already_accepted",
                        })));
                    }
                }
                return Ok(tool_error("Could not persist the delegation receipt."));
            }
            Some((history.clone(), receipt))
        } else {
            if retry_key.is_some() {
                return Ok(tool_error("A retry key requires a persisted session."));
            }
            None
        };

        let result = {
            let mut requests = self.requests.lock().unwrap_or_else(|p| p.into_inner());
            // Hold the grant's read guard through publication so token
            // rotation and acceptance have a defined order.
            let current_token = self.connection.as_ref().map(|grant| grant.active.borrow());
            let current = self
                .connection
                .as_ref()
                .zip(current_token.as_ref())
                .is_none_or(|(grant, token)| token.as_deref() == Some(&grant.token));
            if let Some(requests) = requests.as_mut().filter(|_| current) {
                self.registry
                    .publish_external_delegation(
                        delegation,
                        &input,
                        record.as_ref().map(|(history, receipt)| {
                            (
                                receipt.request_id.as_str(),
                                CoordinationLog::new(
                                    history.store.clone(),
                                    history.session_id.clone(),
                                ),
                            )
                        }),
                    )
                    .map(|handle| {
                        let queue_id = handle.request_id;
                        let id = record.as_ref().map_or_else(
                            || queue_id.clone(),
                            |(_, receipt)| receipt.request_id.clone(),
                        );
                        if let Some(index) = evict {
                            requests.remove(index);
                        }
                        let receiver = handle
                            .receiver
                            .expect("external delegations use wait-mode receipts");
                        requests.push_back(Receipt::new(
                            id.clone(),
                            queue_id,
                            receiver,
                            record.clone(),
                        ));
                        CallToolResult::structured(
                            json!({ "request_id": id, "status": "accepted" }),
                        )
                    })
            } else {
                Err("This coordination session has ended.".into())
            }
        };
        match result {
            Ok(accepted) => Ok(accepted),
            Err(error) => {
                if let Some((history, mut receipt)) = record {
                    let report =
                        AgentCoworkerReport::new(Err(error.clone()), AgentCoworkerTurnEnd::Error);
                    receipt.report = Some(report_result(&receipt.request_id, Some(&report)));
                    if !history.record(receipt).await {
                        log::warn!("Could not persist a rejected manager delegation");
                    }
                }
                Ok(tool_error(error))
            }
        }
    }

    async fn status(&self, request: CallToolRequestParams) -> Result<CallToolResult, ErrorData> {
        if !self.is_active() {
            return Ok(tool_error("This coordination session has ended."));
        }
        let Status { request_id, wait } = arguments(request)?;
        let report = self
            .requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .and_then(|requests| requests.iter().find(|receipt| receipt.id == request_id))
            .map(|receipt| receipt.report.clone());
        if self
            .registry
            .external_manager_workers(self.manager_id)
            .is_none()
        {
            return Ok(tool_error(
                "The manager pane is no longer in this workspace.",
            ));
        }
        let Some(mut report) = report else {
            let enabled = self
                .requests
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .is_some();
            if enabled && let Some(history) = self.history.clone() {
                let record = tokio::task::spawn_blocking(move || history.lookup(&request_id))
                    .await
                    .ok()
                    .flatten();
                if !self.is_active()
                    || self
                        .registry
                        .external_manager_workers(self.manager_id)
                        .is_none()
                {
                    return Ok(tool_error("This coordination session has ended."));
                }
                if let Some(record) = record {
                    return Ok(CallToolResult::structured(record));
                }
            }
            return Ok(tool_error(
                "Unknown or expired request in this coordination session.",
            ));
        };
        if wait && report.borrow_and_update().is_none() {
            let _ = tokio::time::timeout(REPORT_WAIT, report.changed()).await;
        }
        if self
            .registry
            .external_manager_workers(self.manager_id)
            .is_none()
            || !self.is_active()
        {
            return Ok(tool_error("This coordination session has ended."));
        }
        let (result, complete) = {
            let report = report.borrow();
            (
                report_result(&request_id, report.as_ref()),
                report.is_some(),
            )
        };
        if complete {
            let mut requests = self.requests.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(receipt) = requests
                .as_mut()
                .and_then(|requests| requests.iter_mut().find(|receipt| receipt.id == request_id))
            {
                receipt.observed = true;
            }
        }
        Ok(CallToolResult::structured(result))
    }
}

impl Receipt {
    fn new(
        id: String,
        queue_id: String,
        receiver: oneshot::Receiver<AgentCoworkerReport>,
        record: Option<(ManagerHistory, CoordinationReceipt)>,
    ) -> Self {
        let (completed, report) = watch::channel(None);
        tokio::spawn(async move {
            let report = receiver.await.unwrap_or_else(|_| {
                AgentCoworkerReport::new(
                    Err("The report channel closed before the worker returned a result.".into()),
                    AgentCoworkerTurnEnd::Error,
                )
            });
            if let Some((history, mut receipt)) = record {
                receipt.report = Some(report_result(&receipt.request_id, Some(&report)));
                if !history.record(receipt).await {
                    log::warn!("Could not persist a manager delegation report");
                }
            }
            let _ = completed.send(Some(report));
        });
        Self {
            id,
            queue_id,
            report,
            observed: false,
        }
    }
}

fn report_result(id: &str, report: Option<&AgentCoworkerReport>) -> Value {
    report.map_or_else(
        || json!({ "request_id": id, "status": "pending" }),
        |report| report.receipt_json(id),
    )
}

fn arguments<T: serde::de::DeserializeOwned>(
    request: CallToolRequestParams,
) -> Result<T, ErrorData> {
    serde_json::from_value(Value::Object(request.arguments.unwrap_or_default()))
        .map_err(|error| ErrorData::invalid_params(error.to_string(), None))
}

fn tool_error(error: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(error.into())])
}

impl ServerHandler for ManagerTools {
    fn get_info(&self) -> ServerConfig {
        let instructions = if self.registry.manager_peers(self.manager_id).is_some() {
            format!(
                "{INSTRUCTIONS} Use agents_request for a task owned by another Manager. Describe the desired result and read the report through agents_status."
            )
        } else {
            INSTRUCTIONS.to_owned()
        };
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(SERVER_NAME, env!("CARGO_PKG_VERSION")))
            .with_instructions(instructions)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        if let Some(grant) = &self.connection
            && grant.active.borrow().as_deref() == Some(&grant.token)
        {
            *self.discovery.lock().unwrap_or_else(|p| p.into_inner()) = Some(grant.token.clone());
        }
        let mut tools = vec![
            Tool::new(
                "agents_list",
                "List the workers in this workspace and their pane IDs.",
                serde_json::Map::new(),
            )
            .with_input_schema::<NoArguments>(),
            Tool::new(
                "agents_call",
                "Queue a task in a worker's pane and return its receipt immediately.",
                serde_json::Map::new(),
            )
            .with_input_schema::<Delegate>(),
            Tool::new(
                "agents_status",
                "Read the status and any report for a delegation receipt from this session.",
                serde_json::Map::new(),
            )
            .with_input_schema::<Status>(),
        ];
        if self.registry.manager_peers(self.manager_id).is_some() {
            tools.push(Tool::new(
                "agents_request",
                "Request a result from another Manager using its pane ID from agents_list. Check the returned receipt with agents_status.",
                serde_json::Map::new(),
            ).with_input_schema::<PeerDelegate>());
            tools.push(Tool::new(
                "agents_peer_update",
                "Read or send a clarification, blocked status, or artifact reference for an active peer task. This does not start a new turn.",
                serde_json::Map::new(),
            ).with_input_schema::<PeerUpdateArgs>());
        }
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let result = if request.name == "agents_status" {
            self.status(request).await
        } else {
            self.call(request).await
        };
        result.map(Into::into)
    }
}

#[cfg(test)]
mod tests;
