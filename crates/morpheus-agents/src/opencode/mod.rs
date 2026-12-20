//! Native OpenCode integration through its own headless server.
//!
//! OpenCode is ACP-capable, and until now Morpheus drove it through the
//! generic ACP client like every other harness. It also ships something the
//! ACP surface does not expose: `opencode serve`, a documented HTTP server
//! with an OpenAPI spec, server-sent events for the live turn and REST
//! endpoints for the whole session model (messages, agents, commands,
//! providers, permissions). This module uses that server directly, so
//! OpenCode turns carry richer, correctly typed data than the generic
//! protocol translation can.
//!
//! # Layout
//!
//! | Module        | Responsibility                                                        |
//! | ------------- | --------------------------------------------------------------------- |
//! | [`api`]       | Wire types of the documented endpoints                                  |
//! | [`http`]      | HTTP client plus the buffered SSE decoder                              |
//! | [`server`]    | Lifecycle of the `opencode serve` child (port, health, auth, kill)     |
//! | [`event`]     | Server events → [`SubagentEvent`](crate::events::SubagentEvent)        |
//! | `turn`        | One prompt turn: subscribe, prompt, permissions, stop, closure         |
//! | `session`     | Persistent pane session (one server + one session id)                  |
//! | `snapshot`    | Advertised surface and history replay                                  |
//!
//! # Routing
//!
//! The public entry points stay [`crate::acp::call`],
//! [`crate::acp::open_session`], [`crate::acp::session_snapshot`] and
//! [`crate::acp::replay`]; those functions route an `opencode` call here
//! when [`is_native`] holds and use ACP for every other agent (and for
//! OpenCode when the native path is disabled). Callers - the TUI, the
//! WhatsApp bridge, the `subagent_call` tool - therefore need no change and
//! receive the same types they always did.
//!
//! Set `MORPHEUS_OPENCODE_TRANSPORT=acp` to force the generic ACP transport
//! (a diagnostic escape hatch); the native transport is the default whenever
//! the OpenCode CLI is installed.
//!
//! # What the native path adds
//!
//! - Real tool names and per-call status from the server's `tool` parts, not
//!   just a protocol kind plus free-form title.
//! - The session's todo list as the pane's plan.
//! - The provider/model catalog as the pane's model picker, with the model
//!   sent in the prompt body itself.
//! - Abort, permissions and session resume over documented endpoints,
//!   instead of a translated protocol turn.
//!
//! Session semantics match ACP's: consecutive calls resume the most recent
//! session by default, a vanished session silently falls back to a fresh
//! one, and only a clean turn stores its id.

pub mod api;
pub mod event;
pub mod http;
pub mod server;
pub mod session;
mod snapshot;

pub(crate) async fn inventory(
    agent: &str,
    cwd: &std::path::Path,
    model: Option<&str>,
) -> Result<crate::inventory::AgentInventory, String> {
    let backend = Backend::from_agent(agent).ok_or_else(|| format!("unknown server '{agent}'"))?;
    let server = server::Server::start(cwd, backend)?;
    server.ensure_ready().await?;
    Ok(snapshot::inventory(server.http(), model).await)
}
mod compaction;
mod fork;
mod question;
mod turn;

pub use compaction::{CompactionOutcome, compact_session};

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, PoisonError, RwLock};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::acp::{CwdStrictness, SessionHandle, SessionSnapshot, prepare_session_cwd};
use crate::events::{PanePermissionAnswer, SubagentEvent};

/// The registered agent name this backend owns (OpenCode).
pub const AGENT: &str = "opencode";

/// Which native server backend a pane is driving.
///
/// Kilo is a fork of OpenCode and keeps the same HTTP/SSE server, so the
/// two backends share every byte of protocol code; only the operational
/// details (binary name, auth env vars, default username, instance routing
/// header and the transport override env var) differ. Keeping them as one
/// enum (rather than two modules) avoids duplicating the protocol layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    OpenCode,
    Kilo,
}

/// ACP overrides read from the application's startup configuration.
#[derive(Clone, Copy, Default)]
pub struct TransportOverrides {
    pub opencode_acp: bool,
    pub kilo_acp: bool,
}

static TRANSPORT_OVERRIDES: RwLock<TransportOverrides> = RwLock::new(TransportOverrides {
    opencode_acp: false,
    kilo_acp: false,
});

/// Set the saved transport choices used when no environment override is set.
pub fn configure_transports(overrides: TransportOverrides) {
    *TRANSPORT_OVERRIDES
        .write()
        .unwrap_or_else(PoisonError::into_inner) = overrides;
}

fn force_acp(env: Option<&str>, configured_acp: bool) -> bool {
    env.map(str::trim)
        .filter(|value| !value.is_empty())
        .map_or(configured_acp, |value| value.eq_ignore_ascii_case("acp"))
}

impl Backend {
    /// Map an agent name to its backend, if it is one of the native ones.
    #[must_use]
    pub(crate) fn from_agent(agent: &str) -> Option<Self> {
        match agent.to_ascii_lowercase().as_str() {
            "opencode" => Some(Self::OpenCode),
            "kilo" => Some(Self::Kilo),
            _ => None,
        }
    }

    /// The agent/binary name (`opencode` or `kilo`).
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::OpenCode => "opencode",
            Self::Kilo => "kilo",
        }
    }

    /// Environment variable holding the server password.
    #[must_use]
    pub(crate) fn password_env(self) -> &'static str {
        match self {
            Self::OpenCode => "OPENCODE_SERVER_PASSWORD",
            Self::Kilo => "KILO_SERVER_PASSWORD",
        }
    }

    /// Environment variable holding the server username.
    #[must_use]
    pub(crate) fn username_env(self) -> &'static str {
        match self {
            Self::OpenCode => "OPENCODE_SERVER_USERNAME",
            Self::Kilo => "KILO_SERVER_USERNAME",
        }
    }

    /// Default username when no env override is set.
    #[must_use]
    pub(crate) fn default_username(self) -> &'static str {
        self.name()
    }

    /// Environment variable that forces the generic ACP transport.
    #[must_use]
    pub(crate) fn transport_env(self) -> &'static str {
        match self {
            Self::OpenCode => "MORPHEUS_OPENCODE_TRANSPORT",
            Self::Kilo => "MORPHEUS_KILO_TRANSPORT",
        }
    }

    /// HTTP header Kilo uses for instance routing (`None` for OpenCode,
    /// whose server binds to a single directory).
    #[must_use]
    pub(crate) fn instance_header(self) -> Option<&'static str> {
        match self {
            Self::OpenCode => None,
            Self::Kilo => Some("x-kilo-directory"),
        }
    }
}

/// Whether `agent` must be driven through the native server.
///
/// True for the built-in `opencode` harness when the CLI is installed, which
/// is exactly the case the ACP transport used to handle. The environment
/// override keeps a broken native path from blocking a user:
/// `MORPHEUS_OPENCODE_TRANSPORT=acp` restores the generic transport.
#[must_use]
pub fn is_native(agent: &str) -> bool {
    let Some(backend) = Backend::from_agent(agent) else {
        return false;
    };
    let overrides = *TRANSPORT_OVERRIDES
        .read()
        .unwrap_or_else(PoisonError::into_inner);
    let configured_acp = match backend {
        Backend::OpenCode => overrides.opencode_acp,
        Backend::Kilo => overrides.kilo_acp,
    };
    let env = std::env::var(backend.transport_env()).ok();
    if force_acp(env.as_deref(), configured_acp) {
        return false;
    }
    crate::acp::detect_installed().contains(&backend.name())
}

/// One native turn with the same contract as [`crate::acp::call`].
///
/// # Errors
///
/// Returns the protocol-level reason when the server cannot start, the
/// session cannot be opened, or the turn fails without producing output.
#[allow(clippy::too_many_arguments)]
pub async fn call(
    agent: &str,
    input: &str,
    resume: Option<String>,
    picks: &[(String, String)],
    mode: Option<&str>,
    permission_rx: Option<UnboundedReceiver<PanePermissionAnswer>>,
    cwd: PathBuf,
    stop_signal: Arc<AtomicBool>,
    chunk_tx: UnboundedSender<SubagentEvent>,
) -> Result<(String, String, Option<String>), String> {
    // STRICT, like the ACP path: a live turn never silently relocates a
    // vanished workspace.
    let backend = Backend::from_agent(agent).expect("is_native validated the agent");
    let cwd = prepare_session_cwd(&cwd, CwdStrictness::Strict);
    let server = server::Server::start(&cwd, backend)?;
    let (model, variant) = turn::model_and_variant_from_picks(picks);
    let outcome = async {
        let Some(session) =
            turn::prepare_session(&server, resume.as_deref(), false, &stop_signal).await?
        else {
            return Ok(turn::cancelled(resume.as_deref(), String::new()));
        };
        turn::run(
            &server,
            &session,
            input,
            &[],
            model,
            variant.as_deref(),
            mode,
            permission_rx,
            false,
            &stop_signal,
            &chunk_tx,
        )
        .await
    }
    .await;
    server.shutdown();
    let outcome = outcome?;
    Ok((outcome.output, outcome.stop_reason, outcome.session_id))
}

/// Open the persistent native session a pane keeps between turns.
///
/// # Errors
///
/// Returns an error when the `opencode` server process cannot be spawned.
pub fn open_session(
    agent: &str,
    resume: Option<String>,
    cwd: PathBuf,
) -> Result<SessionHandle, String> {
    open_session_with_mcp(agent, resume, cwd, Vec::new())
}

/// Register coordination servers with this native process before its first turn.
pub fn open_session_with_mcp(
    agent: &str,
    resume: Option<String>,
    cwd: PathBuf,
    mcp_servers: Vec<crate::acp::McpServer>,
) -> Result<SessionHandle, String> {
    let backend = Backend::from_agent(agent)
        .ok_or_else(|| format!("No native server is configured for '{agent}'."))?;
    let mcp_servers = mcp_servers
        .into_iter()
        .map(|server| match server {
            crate::acp::McpServer::Stdio(server) => Ok(server),
            _ => Err("Native coordination requires a local MCP server.".to_string()),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let cwd = prepare_session_cwd(&cwd, CwdStrictness::Strict);
    let session = session::Session::start(&cwd, resume, backend, mcp_servers)?;
    Ok(SessionHandle::from_native(Arc::new(session), cwd))
}

/// Probe the advertised commands, modes and model catalog, plus the mode and
/// model the given session currently runs with.
///
/// # Errors
///
/// Returns an error when the throwaway server cannot start or be reached.
pub async fn snapshot(
    agent: &str,
    session_id: Option<String>,
    cwd: PathBuf,
) -> Result<SessionSnapshot, String> {
    let backend = Backend::from_agent(agent).expect("is_native validated the agent");
    snapshot::snapshot(backend, session_id, cwd).await
}

/// Replay a session's retained conversation into `chunk_tx`.
///
/// # Errors
///
/// Returns an error when the throwaway server cannot start, the session is
/// gone, or its messages cannot be read.
pub async fn replay(
    agent: &str,
    session_id: String,
    cwd: PathBuf,
    chunk_tx: UnboundedSender<SubagentEvent>,
) -> Result<(), String> {
    let backend = Backend::from_agent(agent).expect("is_native validated the agent");
    snapshot::replay(backend, &session_id, cwd, chunk_tx).await
}

#[cfg(test)]
mod tests {
    use super::force_acp;

    #[test]
    fn a_nonempty_environment_override_takes_precedence() {
        assert!(force_acp(None, true));
        assert!(force_acp(Some(" "), true));
        assert!(force_acp(Some(" ACP "), false));
        assert!(!force_acp(Some("native"), true));
        assert!(!force_acp(None, false));
    }
}
