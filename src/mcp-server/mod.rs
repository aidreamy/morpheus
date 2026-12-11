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
    AgentCoworkerReport, AgentCoworkerTurnEnd, CoworkerRegistry, cancel_wait, list_coworkers,
};

pub use transport::{ManagerEndpoint, STDIO_COMMAND, forward_stdio};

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
}

struct Receipt {
    id: String,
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
    fn new(registry: CoworkerRegistry, manager_id: u64) -> Self {
        Self {
            registry,
            manager_id,
            requests: Arc::new(Mutex::new(Some(VecDeque::new()))),
        }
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
                    cancel_wait(&receipt.id);
                }
            });
        }
    }

    fn call(&self, request: CallToolRequestParams) -> Result<CallToolResult, ErrorData> {
        let mut requests = self.requests.lock().unwrap_or_else(|p| p.into_inner());
        let Some(requests) = requests.as_mut() else {
            return Ok(tool_error("This coordination session has ended."));
        };
        let roster = self.registry.scope(list_coworkers);
        if roster
            .iter()
            .all(|pane| pane.coworker_id != self.manager_id)
        {
            return Ok(tool_error(
                "The manager pane is no longer in this workspace.",
            ));
        }

        let result = match request.name.as_ref() {
            "agents_list" => {
                let _: NoArguments = arguments(request)?;
                let workers: Vec<_> = roster
                    .into_iter()
                    .filter(|pane| pane.coworker_id != self.manager_id)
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
                json!({ "workers": workers })
            }
            "agents_call" => {
                let Delegate { pane_id, input } = arguments(request)?;
                if input.trim().is_empty() {
                    return Err(ErrorData::invalid_params("input must not be empty", None));
                }
                // Only evict after the new delegation has been accepted.
                // Pending requests and unread reports keep their receipts.
                let evict = if requests.len() < MAX_RECEIPTS {
                    None
                } else {
                    let Some(index) = requests.iter().position(|receipt| receipt.observed) else {
                        return Ok(tool_error(
                            "The receipt limit has been reached. Read completed reports before delegating again.",
                        ));
                    };
                    Some(index)
                };
                let handle = match self.registry.delegate_from_external_manager(
                    self.manager_id,
                    pane_id,
                    &input,
                ) {
                    Ok(handle) => handle,
                    Err(error) => return Ok(tool_error(error)),
                };
                let Some(receiver) = handle.receiver else {
                    return Err(ErrorData::internal_error(
                        "Missing delegation report receiver",
                        None,
                    ));
                };
                let id = handle.request_id;
                if let Some(index) = evict {
                    requests.remove(index);
                }
                requests.push_back(Receipt::new(id.clone(), receiver));
                json!({ "request_id": id, "status": "accepted" })
            }
            _ => return Err(ErrorData::invalid_params("Unknown coordination tool", None)),
        };
        Ok(CallToolResult::structured(result))
    }

    async fn status(&self, request: CallToolRequestParams) -> Result<CallToolResult, ErrorData> {
        let Status { request_id, wait } = arguments(request)?;
        let report = self
            .requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .and_then(|requests| requests.iter().find(|receipt| receipt.id == request_id))
            .map(|receipt| receipt.report.clone());
        let Some(mut report) = report else {
            return Ok(tool_error(
                "Unknown or expired request in this coordination session.",
            ));
        };
        if self
            .registry
            .scope(list_coworkers)
            .iter()
            .all(|pane| pane.coworker_id != self.manager_id)
        {
            return Ok(tool_error(
                "The manager pane is no longer in this workspace.",
            ));
        }
        if wait && report.borrow_and_update().is_none() {
            let _ = tokio::time::timeout(REPORT_WAIT, report.changed()).await;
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
    fn new(id: String, receiver: oneshot::Receiver<AgentCoworkerReport>) -> Self {
        let (completed, report) = watch::channel(None);
        tokio::spawn(async move {
            let report = receiver.await.unwrap_or_else(|_| {
                AgentCoworkerReport::new(
                    Err("The report channel closed before the worker returned a result.".into()),
                    AgentCoworkerTurnEnd::Error,
                )
            });
            let _ = completed.send(Some(report));
        });
        Self {
            id,
            report,
            observed: false,
        }
    }
}

fn report_result(id: &str, report: Option<&AgentCoworkerReport>) -> Value {
    let Some(report) = report else {
        return json!({ "request_id": id, "status": "pending" });
    };
    let status = report.end.as_str();
    match &report.output {
        Ok(output) => {
            json!({ "request_id": id, "status": status, "output": output })
        }
        Err(error) => {
            json!({ "request_id": id, "status": status, "error": error })
        }
    }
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
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(SERVER_NAME, env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tools = vec![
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
            self.call(request)
        };
        result.map(Into::into)
    }
}

#[cfg(test)]
mod tests;
