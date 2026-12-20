//! The decision daemon's service: protocol routing, the resident model
//! registry and the single inference slot. The accept loop, handshake,
//! client liveness and drain live in the shared `daemon::server` runtime.
//!
//! Inference and model loads are CPU-bound (ORT sessions) and run inline on
//! the connection thread - the `inference_slot` mutex ensures at most one
//! inference at a time, since two would only contend for the same cores. A
//! `decide` that cannot get the slot within [`INFER_QUEUE_WINDOW`] answers
//! [`code::BUSY`], leaving the retry policy to the client.

use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;

use crate::daemon::ipc::{self, Message, RpcError};
use crate::daemon::server::{DaemonService, acquire_lock};

use super::model::Registry;
use super::protocol::{self, DecideParams, DecideResult, HealthResult, code, method};

/// How long a `decide` waits for a free inference slot before BUSY.
const INFER_QUEUE_WINDOW: Duration = Duration::from_secs(10);

pub(crate) struct Server {
    registry: Registry,
    /// The one inference slot: a held guard IS the running inference.
    inference_slot: Mutex<()>,
}

impl Server {
    pub(crate) fn new() -> Self {
        Self {
            registry: Registry::new(),
            inference_slot: Mutex::new(()),
        }
    }

    /// The one functional method: resident model lookup (loading on first
    /// use of a kind), serialized inference on this connection's thread.
    fn decide(&self, id: Value, params: Option<Value>) -> Message {
        let params: DecideParams = match params.map(ipc::from_value) {
            Some(Ok(params)) => params,
            _ => {
                return Message::err(
                    id,
                    RpcError::new(RpcError::INVALID_PARAMS, "decide params required"),
                );
            }
        };

        let Some(model) = self.registry.resident(&params.kind) else {
            return Message::err(
                id,
                RpcError::new(code::MODEL, "model load failed; retries are throttled"),
            );
        };

        // The single inference slot, with a bounded wait: queued requests
        // poll until the window closes, then BUSY - the client retries once
        // and otherwise fails open.
        let Some(_guard) = acquire_lock(&self.inference_slot, INFER_QUEUE_WINDOW) else {
            return Message::err(
                id,
                RpcError::new(code::BUSY, "inference slot not acquired in time"),
            );
        };

        match model.decide(&params.state, &params.questions, None, None, None) {
            Ok(result) => Message::ok(
                id,
                ipc::to_value(&DecideResult { result }).unwrap_or(Value::Null),
            ),
            Err(e) => Message::err(
                id,
                RpcError::new(code::INFERENCE, format!("inference failed: {e}")),
            ),
        }
    }
}

impl DaemonService for Server {
    const NAME: &'static str = protocol::NAME;
    const PROTOCOL: u32 = protocol::PROTOCOL;
    const LOG_NAME: &'static str = "decision daemon";
    const HANDSHAKE_CODE: i32 = code::HANDSHAKE;
    const DRAINING_CODE: i32 = code::DRAINING;
    const CONNECTION_BUDGET: Duration = ipc::CALL_TIMEOUT;

    fn dispatch(&self, name: &str, id: Value, params: Option<Value>) -> Option<Message> {
        if name != method::DECIDE {
            return None;
        }
        Some(self.decide(id, params))
    }

    fn health(&self, id: Value, uptime_secs: u64) -> Message {
        let (requests_served, failed) = self.registry.counters();
        Message::ok(
            id,
            ipc::to_value(&HealthResult {
                uptime_secs,
                active_kind: self.registry.active_kind(),
                requests_served,
                failed,
            })
            .unwrap_or(Value::Null),
        )
    }
}
