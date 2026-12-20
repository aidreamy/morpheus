//! The persistent OpenCode session a pane keeps between turns.
//!
//! The ACP path keeps one harness process and one session alive for the
//! lifetime of a pane. The native path keeps the equivalent pair: one
//! [`Server`] child process and one server session id. Turns are serialized
//! by the caller (the pane dispatch gate already guarantees one at a time),
//! exactly like the ACP supervisor.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use super::server::Server;
use super::{snapshot, turn};
use crate::acp::{LivePrompt, McpServerStdio, SessionSnapshot, TurnOutcome};
use crate::events::{AgentSessionMode, PanePermissionAnswer, SubagentEvent};

/// One live native session.
pub struct Session {
    server: std::sync::Arc<Server>,
    cwd: PathBuf,
    /// The session id to resume (from the caller) and, afterwards, the id
    /// this handle runs on.
    session_id: Mutex<Option<String>>,
    shutdown: AtomicBool,
    mcp_servers: Vec<McpServerStdio>,
    mcp_connected: tokio::sync::OnceCell<()>,
    catalog: tokio::sync::OnceCell<SessionSnapshot>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("opencode::Session")
            .field("cwd", &self.cwd)
            .field("server", &self.server)
            .field("alive", &self.is_alive())
            .finish()
    }
}

impl Session {
    /// Spawn the server for `cwd` and remember the session id to resume.
    ///
    /// # Errors
    ///
    /// Returns an error when the server process cannot be spawned. Protocol
    /// failures surface on the first turn, like the ACP path.
    pub fn start(
        cwd: &Path,
        resume: Option<String>,
        backend: super::Backend,
        mcp_servers: Vec<McpServerStdio>,
    ) -> Result<Self, String> {
        let server = Server::start(cwd, backend)?;
        Ok(Self {
            server,
            cwd: cwd.to_path_buf(),
            session_id: Mutex::new(resume.filter(|id| !id.is_empty())),
            shutdown: AtomicBool::new(false),
            mcp_servers,
            mcp_connected: tokio::sync::OnceCell::new(),
            catalog: tokio::sync::OnceCell::new(),
        })
    }

    /// The canonical workspace the session was opened in.
    #[must_use]
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Fork `parent_session_id` after the kept prompts and make the new session the one
    /// this handle resumes. The parent session is left untouched.
    ///
    /// # Errors
    ///
    /// Returns the server error or a transcript verification error.
    pub async fn fork_from(
        &self,
        parent_session_id: &str,
        kept_prompts: &[String],
    ) -> Result<String, String> {
        self.server.ensure_ready().await?;
        let forked = super::fork::fork_session(
            self.server.http(),
            self.server.backend(),
            parent_session_id,
            kept_prompts,
        )
        .await?;
        *self
            .session_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(forked.clone());
        Ok(forked)
    }

    /// Whether the server child is still running and the handle is open.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        !self.shutdown.load(Ordering::Relaxed) && self.server.is_alive()
    }

    /// Stop the server (idempotent).
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        self.server.shutdown();
    }

    pub(crate) async fn modes(
        &self,
        stop: &AtomicBool,
    ) -> Result<Option<Vec<AgentSessionMode>>, String> {
        tokio::select! {
            biased;
            () = turn::wait_for_stop(stop) => Ok(None),
            result = async {
                self.server.ensure_ready().await?;
                snapshot::available_modes(self.server.http()).await.map(Some)
            } => result,
        }
    }

    async fn connect_mcp_servers(&self) -> Result<(), String> {
        if self.mcp_servers.is_empty() {
            return Ok(());
        }
        self.mcp_connected.get_or_try_init(|| async {
            self.server.ensure_ready().await?;
            for server in &self.mcp_servers {
                let command = std::iter::once(server.command.to_string_lossy().as_ref().to_owned())
                    .chain(server.args.iter().cloned()).collect::<Vec<_>>();
                let environment = server.env.iter().map(|entry| (&entry.name, &entry.value)).collect::<std::collections::BTreeMap<_, _>>();
                let data = serde_json::json!({
                    "name": server.name,
                    "config": { "type": "local", "command": command, "environment": environment, "enabled": true },
                });
                let response: serde_json::Value = self.server.http().post("/mcp", &data).await
                    .map_err(|_| format!("The native server refused the '{}' MCP registration.", server.name))?;
                if response[&server.name]["status"] != "connected" {
                    return Err(format!("The native server did not connect to the '{}' MCP server.", server.name));
                }
            }
            Ok(())
        }).await.map(|_| ())
    }

    async fn publish_catalog(&self, session: &str, chunks: &UnboundedSender<SubagentEvent>) {
        let Ok(Ok(catalog)) = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.catalog
                .get_or_try_init(|| snapshot::snapshot_from(&self.server, Some(session))),
        )
        .await
        else {
            return;
        };
        let _ = chunks.send(SubagentEvent::Commands {
            commands: catalog.commands.clone(),
        });
        let _ = chunks.send(SubagentEvent::ConfigOptions {
            options: catalog.config_options.clone(),
        });
    }

    /// Run one turn, resuming the stored session when the server still knows
    /// it and opening one on the first call otherwise.
    ///
    /// A failed turn leaves the stored id in place: the server keeps its
    /// session across a failed prompt, and the next call probes it again
    /// (falling back to a fresh session when it is gone).
    #[allow(clippy::too_many_arguments)]
    pub async fn run_turn(
        &self,
        prompt: LivePrompt,
        mode: Option<&str>,
        permission_rx: Option<UnboundedReceiver<PanePermissionAnswer>>,
        stop_signal: std::sync::Arc<AtomicBool>,
        chunk_tx: UnboundedSender<SubagentEvent>,
    ) -> TurnOutcome {
        if self.shutdown.load(Ordering::Relaxed) {
            return crate::acp::failed_outcome(
                "The OpenCode session was closed before answering the turn.".to_string(),
            );
        }
        let resume = self
            .session_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        tokio::select! {
            biased;
            () = turn::wait_for_stop(&stop_signal) => return turn::cancelled(resume.as_deref(), String::new()),
            result = self.connect_mcp_servers() => if let Err(error) = result {
                return crate::acp::failed_outcome(error);
            },
        }
        let (model, variant) = turn::model_and_variant_from_picks(&prompt.picks);
        let session = match turn::prepare_session(
            &self.server,
            resume.as_deref(),
            prompt.require_existing_session,
            &stop_signal,
        )
        .await
        {
            Ok(Some(session)) => session,
            Ok(None) => return turn::cancelled(resume.as_deref(), String::new()),
            Err(error) => return crate::acp::failed_outcome(error),
        };
        *self
            .session_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(session.clone());
        if let Some(outcome) =
            crate::acp::replaced_context(prompt.expected_session.as_deref(), &session)
        {
            return outcome;
        }
        let (outcome, ()) = tokio::join!(
            turn::run(
                &self.server,
                &session,
                &prompt.text,
                &prompt.images,
                model,
                variant.as_deref(),
                mode,
                permission_rx,
                prompt.interactive_questions,
                &stop_signal,
                &chunk_tx,
            ),
            self.publish_catalog(&session, &chunk_tx),
        );
        match outcome {
            Ok(outcome) => outcome,
            // The server persists a session independently of the turn, so a
            // failed turn still has a resumable id. Keep it: dropping it made
            // the pane open a brand-new session (and forget the task) after a
            // transient failure such as a broken permission-reply request.
            Err(error) => failed_turn(session, error),
        }
    }
}

fn failed_turn(session: String, error: String) -> TurnOutcome {
    TurnOutcome {
        output: error,
        stop_reason: "error".to_string(),
        session_id: Some(session),
        failed: true,
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_turn_keeps_the_session_id_for_resume() {
        let outcome = failed_turn("ses_123".to_string(), "network lost".to_string());
        assert!(outcome.failed);
        assert_eq!(outcome.stop_reason, "error");
        assert_eq!(outcome.session_id.as_deref(), Some("ses_123"));
    }
}
