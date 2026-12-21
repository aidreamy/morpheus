//! ACP (Agent Client Protocol) integration for external sub-agents.
//!
//! External sub-agents are driven through the [Agent Client Protocol
//! (ACP)](https://agentclientprotocol.com/) - the JSON-RPC 2.0 protocol
//! created by the Zed team for client↔agent communication - using the
//! official [`agent_client_protocol`] crate.
//!
//! Instead of spawning a one-shot CLI process and scraping its stdout (a
//! per-agent contract of flags that breaks on every CLI update), morpheus acts
//! as an ACP **client** and follows the protocol contract:
//!
//! 1. Spawns the agent harness as a subprocess speaking ACP over stdio.
//! 2. `initialize` - negotiates the protocol version and capabilities.
//! 3. `session/new` - opens a session rooted at the workspace directory.
//!    Authentication is LAZY: when the agent advertises auth methods, morpheus
//!    does NOT authenticate proactively - several harnesses treat an
//!    `authenticate` call as a fresh interactive login even when they
//!    already hold valid credentials (measured on `devin acp`: 19.5 s,
//!    a browser flow and a credentials rewrite, EVERY session), while the
//!    same harness accepts the whole session silently from its own stored
//!    login. `authenticate` is sent only after an operation is rejected
//!    with `auth_required` (see [`authenticate_on_auth_required`]).
//! 4. `session/prompt` - sends the task as the user prompt.
//! 5. `session/update` notifications - mapped events stream live to the
//!    TUI's sub-agent box, and message chunks feed the turn's closure
//!    ([`TurnClosure`](crate::closure)): only the message written
//!    after the LAST tool call is the report returned to the caller.
//! 6. The turn ends when the `session/prompt` response arrives with a
//!    [`StopReason`](agent_client_protocol::schema::v1::StopReason).
//!
//! Because the interaction follows a protocol contract, ANY harness that
//! speaks ACP can act as a sub-agent - including third-party harnesses -
//! with zero per-agent maintenance. Client-side capabilities are honored:
//! permission requests are auto-approved (first option, YOLO style) so a
//! headless call never blocks, and the client advertises the `fs` capability
//! so agents may delegate `fs/read_text_file` / `fs/write_text_file` to the
//! real workspace files (served below).
//!
//! # Supported agents
//!
//! Only agents with ACP support are registered. Agents without ACP support
//! were removed (they cannot satisfy the protocol contract):
//!
//! | Name | ACP invocation |
//! |------|----------------|
//! | `gemini` | `gemini --experimental-acp` |
//! | `goose` | `goose acp` |
//! | `opencode` | `opencode acp` |
//! | `kilo` | `kilo acp` |
//! | `cline` | `cline --acp` |
//! | `devin` | `devin acp` |
//! | `claude` | `npx -y @agentclientprotocol/claude-agent-acp@latest` (official adapter) |
//! | `codex` | `npx -y @agentclientprotocol/codex-acp@latest` (official adapter) |
//! | `copilot` | `copilot --acp` |
//! | `qwen` | `qwen --acp` |
//!
//! # Adding new agents
//!
//! Add an entry to [`ACP_AGENTS`] - an [`Agent`] of
//! `(name, command, [args], [required binaries], install_hint)`. Anything
//! registered in the official ACP registry works with no code changes
//! beyond the table entry.

use std::iter;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::schema::v1 as schema;
use agent_client_protocol::schema::v1::{
    AgentCapabilities, AuthMethod, AuthenticateRequest, CancelNotification, ClientCapabilities,
    ContentBlock, FileSystemCapabilities, ImageContent, InitializeRequest, LoadSessionRequest,
    LoadSessionResponse, NewSessionRequest, PermissionOptionKind, PromptRequest,
    ReadTextFileRequest, ReadTextFileResponse, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, ResumeSessionRequest, ResumeSessionResponse,
    SelectedPermissionOutcome, SessionConfigId, SessionConfigKind, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigSelect, SessionConfigSelectOptions,
    SessionConfigValueId, SessionId, SessionNotification, SetSessionConfigOptionRequest,
    SetSessionModeRequest, StopReason, TextContent, WriteTextFileRequest, WriteTextFileResponse,
};
pub use agent_client_protocol::schema::v1::{EnvVariable, McpServer, McpServerStdio};
use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Agent as AcpRole, Client, ConnectionTo, Error as AcpError, ErrorCode,
    LineDirection, on_receive_notification, on_receive_request,
};

use super::events::SubagentEvent;

/// A single registered ACP agent harness.
///
/// Maps a public `name` (used by the LLM in the tool call) to the command
/// that launches the harness in ACP mode. Unlike the previous one-shot
/// integration there are no per-agent prompt flags: the prompt travels as
/// the ACP `session/prompt` payload, so adding an agent is purely a table
/// entry.
///
/// `requires` lists the binaries that must be present in PATH for the agent
/// to be considered installed - the launch command itself plus whatever
/// engine backs it. The official `claude`/`codex` entries spawn the ACP
/// adapter via `npx`, so they additionally require `npx`.
#[derive(Debug, Clone, Copy)]
pub struct Agent {
    /// Public name used by the LLM in the `subagent_call` tool.
    pub name: &'static str,
    /// Executable that speaks ACP over stdio.
    pub command: &'static str,
    /// Static arguments that put the executable into ACP server mode.
    pub args: &'static [&'static str],
    /// Binaries that must be in PATH for this agent to be offered.
    pub requires: &'static [&'static str],
    /// Installation guidance surfaced when the spawn fails.
    pub install_hint: &'static str,
    /// Preferred session model, selected through the standard ACP
    /// `session/set_config_option` request when the harness advertises a
    /// `model` config option in `session/new`.
    ///
    /// Harness defaults are frequently a *paid-tier* model, while the same
    /// CLI's own `run` command uses a working free/default model - the
    /// harness's ACP default and its CLI default need not agree. An empty
    /// value leaves the harness default untouched.
    pub model: &'static str,
}

impl Agent {
    /// Human-readable ACP launch command (e.g. `gemini --experimental-acp`)
    /// used in the tool description and docs. The prompt travels as the ACP
    /// `session/prompt` payload, so only the launch command is shown.
    #[must_use]
    pub fn invocation(&self) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(self.args.len() + 1);
        parts.push(self.command);
        parts.extend_from_slice(self.args);
        parts.join(" ")
    }

    /// Build an agent from a user-registered launch line (`command args…`,
    /// the same shape the ACP registry documents for custom agents). The
    /// command becomes the spawn binary and every remaining word an
    /// argument - the exact convention the static [`ACP_AGENTS`] table
    /// uses, so a user line behaves identically to a built-in entry.
    ///
    /// The parsed words are leaked into `&'static str`s: [`Agent`] is a
    /// `Copy` type of static strings, and re-registration happens only on
    /// setup edits - a handful of short strings per edit, never in a loop.
    #[must_use]
    pub fn from_launch_line(name: &str, launch: &str) -> Option<Self> {
        let launch = launch.trim();
        if name.trim().is_empty() || launch.is_empty() {
            return None;
        }
        let leak = |s: &str| Box::leak(s.to_string().into_boxed_str()) as &'static str;
        // The whole word slice is leaked too, so `split_first` refs outlive
        // this call the same way the strings do.
        let words: &'static [&'static str] = Box::leak(
            launch
                .split_whitespace()
                .map(leak)
                .collect::<Vec<&'static str>>()
                .into_boxed_slice(),
        );
        let (command, args) = words.split_first()?;
        Some(Self {
            name: leak(name),
            command,
            args,
            requires: std::slice::from_ref(command),
            install_hint: "",
            model: "",
        })
    }
}

/// Registered ACP agent harnesses. This is the whole integration surface
/// for adding a new sub-agent: any entry of the official ACP registry works.
pub const ACP_AGENTS: &[Agent] = &[
    Agent {
        name: "gemini",
        command: "gemini",
        args: &["--experimental-acp"],
        requires: &["gemini"],
        install_hint: "Install: npm install -g @google/gemini-cli. Then: gemini auth login. More: https://github.com/google-gemini/gemini-cli",
        model: "",
    },
    Agent {
        name: "goose",
        command: "goose",
        args: &["acp"],
        requires: &["goose"],
        install_hint: "Install: curl -fsSL https://github.com/block/goose/releases/download/stable/download_cli.sh | bash. More: https://block.github.io/goose",
        model: "",
    },
    Agent {
        name: "opencode",
        command: "opencode",
        args: &["acp"],
        requires: &["opencode"],
        install_hint: "Install: curl -fsSL https://opencode.ai/install | bash (or: npm install -g opencode-ai). More: https://opencode.ai/docs",
        model: "",
    },
    Agent {
        name: "kilo",
        command: "kilo",
        args: &["acp"],
        requires: &["kilo"],
        install_hint: "Install: curl -fsSL https://kilo.ai/install.sh | sh. More: https://kilo.ai/docs/code-with-ai/platforms/cli",
        // The harness's ACP default (`kilo/google/gemini-3-pro-image`) is a
        // Kilo paid-tier model; the CLI's own default is this free Nvidia
        // model, which works with the provider keys the user already has.
        model: "kilo/nvidia/nemotron-3-ultra-550b-a55b:free",
    },
    Agent {
        name: "cline",
        command: "cline",
        args: &["--acp"],
        requires: &["cline"],
        install_hint: "Install: npm install -g cline. Then: cline auth (or sign in from the first session). More: https://docs.cline.bot/usage/acp",
        model: "",
    },
    Agent {
        name: "devin",
        command: "devin",
        args: &["acp"],
        requires: &["devin"],
        install_hint: "Install: curl -fsSL https://cli.devin.ai/install.sh | bash. Then: devin auth login (or set WINDSURF_API_KEY). More: https://docs.devin.ai/cli",
        model: "",
    },
    Agent {
        name: "claude",
        // Claude Code is not ACP-native yet: the official route is Zed's
        // adapter, the same one `AcpAgent::claude_agent()` in the SDK uses.
        command: "npx",
        args: &["-y", "@agentclientprotocol/claude-agent-acp@latest"],
        requires: &["claude", "npx"],
        install_hint: "Install: npm install -g @anthropic-ai/claude-code (the ACP adapter runs via npx). More: https://code.claude.com/docs",
        model: "",
    },
    Agent {
        name: "codex",
        // Codex CLI is not ACP-native yet: the official route is Zed's
        // adapter, the same one `AcpAgent::codex()` in the SDK uses.
        command: "npx",
        args: &["-y", "@agentclientprotocol/codex-acp@latest"],
        requires: &["codex", "npx"],
        install_hint: "Install: npm install -g @openai/codex (the ACP adapter runs via npx). More: https://developers.openai.com/codex",
        model: "",
    },
    Agent {
        name: "copilot",
        // GitHub Copilot CLI is ACP-native: `copilot --acp` speaks the
        // protocol over stdio (public preview, per the GitHub changelog).
        command: "copilot",
        args: &["--acp"],
        requires: &["copilot"],
        install_hint: "Install: npm install -g @github/copilot. Then: copilot (sign in on first run). More: https://github.com/features/copilot/cli/",
        model: "",
    },
    Agent {
        name: "qwen",
        // Qwen Code (Alibaba's Gemini-CLI fork) is ACP-native via the
        // `--acp` flag; `--experimental-skills` is the registry's
        // documented launch line.
        command: "qwen",
        args: &["--acp"],
        requires: &["qwen"],
        install_hint: "Install: npm install -g @qwen-code/qwen-code. More: https://github.com/QwenLM/qwen-code",
        model: "",
    },
];
/// User-registered ACP harnesses (Settings → Integrations → ACP agents),
/// held as owned [`Agent`] values whose strings were leaked into
/// `&'static str`s by [`Agent::from_launch_line`]. Every lookup helper
/// (registry, validation, installation detection, launch) merges these with
/// the built-in [`ACP_AGENTS`] table; a user entry may NOT shadow a
/// built-in name (the registrar rejects duplicates, so the merge can never
/// hide a conflict).
///
/// The registry is process-global by design: the harness's tool description
/// is built once per agent loop, while setup edits land between agent
/// loops - each loop rebuilds its harness, so a freshly saved registration
/// is picked up by the next loop and the `subagent_call` description stays
/// consistent with what it can spawn.
static CUSTOM_AGENTS: RwLock<Vec<Agent>> = RwLock::new(Vec::new());
/// Replace the user-registered agent set (Settings save path). `entries`
/// maps agent name → launch command (`command args…`). Names must be single
/// words (they key the `subagent_call` tool's agent enum), must not collide
/// with a built-in name even in different case, and must not duplicate each
/// other; violations are rejected with an error, so a typo can never
/// silently shadow a built-in or hide a sibling.
///
/// # Errors
///
/// Returns an error when a name is empty or multi-word, duplicates a
/// built-in agent, or duplicates another entry in the same call.
pub fn register_custom_agents(entries: &[(String, String)]) -> Result<(), String> {
    let mut agents = Vec::with_capacity(entries.len());
    for (name, launch) in entries {
        let name = name.trim();
        if name.is_empty() {
            return Err("Agent name is required.".into());
        }
        if name.split_whitespace().count() != 1 {
            return Err(format!(
                "'{name}' must be a single word (it is the agent id the model calls)."
            ));
        }
        if ACP_AGENTS.iter().any(|a| a.name.eq_ignore_ascii_case(name)) {
            return Err(format!(
                "'{name}' is a built-in agent and cannot be registered again."
            ));
        }
        if agents.iter().any(|a: &Agent| a.name == name) {
            return Err(format!("'{name}' is registered more than once."));
        }
        let agent = Agent::from_launch_line(name, launch)
            .ok_or_else(|| format!("'{name}' needs a launch command, e.g. my-agent --acp."))?;
        agents.push(agent);
    }
    *CUSTOM_AGENTS
        .write()
        .unwrap_or_else(PoisonError::into_inner) = agents;
    // A fresh registration invalidates the probe cache: the entry the user
    // just saved (or removed) must not show a stale installed glyph.
    invalidate_custom_probe_cache();
    Ok(())
}

/// Load the persisted registrations at startup, tolerating individual bad
/// entries: each invalid entry is skipped and reported, the valid ones are
/// still published. The interactive save path keeps the strict all-or-
/// nothing contract ([`register_custom_agents`]) because there the user
/// gets immediate feedback; a hand-edited `setup.json` must not disable
/// every working harness because one entry rotted (e.g. a name that a
/// later morpheus release turned into a built-in).
///
/// Returns one message per skipped entry, in entry order (empty when all
/// entries were accepted).
#[must_use]
pub fn register_custom_agents_lossy(entries: &[(String, String)]) -> Vec<String> {
    let mut kept: Vec<(String, String)> = Vec::with_capacity(entries.len());
    let mut rejected: Vec<String> = Vec::new();
    for (name, launch) in entries {
        let probe: &[(String, String)] = &kept;
        if let Err(error) = register_probe(probe, name, launch) {
            rejected.push(error);
        } else {
            // Store the TRIMMED name: `register_probe` validates the
            // trimmed form, so the re-check below must see the same
            // strings or a whitespace-padded duplicate would slip through
            // probing and then fail the strict pass (publishing nothing).
            kept.push((name.trim().to_string(), launch.clone()));
        }
    }
    if let Err(error) = register_custom_agents(&kept) {
        // Can't happen: every kept entry passed the same checks above
        // against the same predecessor set. Fail closed rather than
        // publishing a partially validated set.
        rejected.push(error);
        return rejected;
    }
    rejected
}

/// Validate one entry against the entries accepted before it (the shared
/// kernel of [`register_custom_agents`] and [`register_custom_agents_lossy`]).
fn register_probe(accepted: &[(String, String)], name: &str, launch: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Agent name is required.".into());
    }
    if name.split_whitespace().count() != 1 {
        return Err(format!(
            "'{name}' must be a single word (it is the agent id the model calls)."
        ));
    }
    if ACP_AGENTS.iter().any(|a| a.name.eq_ignore_ascii_case(name)) {
        return Err(format!(
            "'{name}' is a built-in agent and cannot be registered again."
        ));
    }
    if accepted.iter().any(|(kept, _)| kept == name) {
        return Err(format!("'{name}' is registered more than once."));
    }
    if Agent::from_launch_line(name, launch).is_none() {
        return Err(format!(
            "'{name}' needs a launch command, e.g. my-agent --acp."
        ));
    }
    Ok(())
}

/// Look up a registered agent (built-ins first, then user registrations).
#[must_use]
pub fn find_agent(agent: &str) -> Option<Agent> {
    ACP_AGENTS
        .iter()
        .find(|a| a.name == agent)
        .copied()
        .or_else(|| {
            CUSTOM_AGENTS
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .find(|a| a.name == agent)
                .copied()
        })
}

/// Build the [`AcpAgent`] launcher for a registered agent.
///
/// On Windows, npm-style launch commands (`.cmd`/`.bat` shims, e.g. `npx`)
/// are routed through `cmd /d /s /c …` (see [`windows_script_launcher`]).
/// Build (and keep) a morpheus-owned XDG config home whose `devin/config.json`
/// carries `permissions.ask` rules, so the Devin ACP process treats edits,
/// shell commands and fetches as requiring approval. Returns the config home
/// path (the value for `XDG_CONFIG_HOME`), or `None` when the home directory
/// cannot be resolved.
fn devin_acp_config_home() -> Option<String> {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()?;
    let xdg_home = std::path::PathBuf::from(&home)
        .join(".local")
        .join("share")
        .join("morpheus")
        .join("devin-acp-xdg");
    let config_dir = xdg_home.join("devin");
    if std::fs::create_dir_all(&config_dir).is_err() {
        return None;
    }
    // Seed from the user's own config so model/theme preferences survive,
    // then force the ask rules on top.
    let mut config: serde_json::Value = std::fs::read_to_string(
        std::path::PathBuf::from(&home)
            .join(".config")
            .join("devin")
            .join("config.json"),
    )
    .ok()
    .and_then(|raw| serde_json::from_str(&raw).ok())
    .unwrap_or_else(|| serde_json::json!({ "version": 1 }));
    if config.get("version").is_none() {
        config["version"] = serde_json::json!(1);
    }
    if config.get("shell").is_none() {
        config["shell"] = serde_json::json!({ "setup_complete": true });
    }
    let permissions = config
        .get_mut("permissions")
        .and_then(|p| p.as_object_mut());
    if let Some(perms) = permissions {
        perms.insert(
            "ask".to_string(),
            serde_json::json!(["Write()", "Edit()", "exec", "Fetch()"]),
        );
    } else {
        config["permissions"] = serde_json::json!({
            "allow": [],
            "deny": [],
            "ask": ["Write()", "Edit()", "exec", "Fetch()"]
        });
    }
    let config_path = config_dir.join("config.json");
    let serialized = serde_json::to_string_pretty(&config).ok()?;
    std::fs::write(&config_path, serialized).ok()?;
    Some(xdg_home.to_string_lossy().into_owned())
}

pub(crate) fn agent_launcher(entry: &Agent) -> Result<AcpAgent, String> {
    // Force a permission-asking policy on harnesses whose default would
    // otherwise auto-approve edits/shell: Build must surface a request
    // through the pane's permission box, not run silently.
    let mut envs: Vec<(String, String)> = Vec::new();
    match entry.name {
        "opencode" | "kilo" => {
            envs.push((
                "OPENCODE_PERMISSION".to_string(),
                r#"{"edit":"ask","bash":"ask"}"#.to_string(),
            ));
        }
        "devin" => {
            envs.push(("DEVIN_PERMISSION_MODE".to_string(), "normal".to_string()));
            // Devin over ACP ships in `accept-edits` (edits auto-approve) and
            // ignores DEVIN_PERMISSION_MODE for the session, so edits never
            // surface as request_permission. Force an ask policy through a
            // morpheus-owned config file (permissions.ask) and point Devin at
            // it via XDG_CONFIG_HOME.
            if let Some(xdg_home) = devin_acp_config_home() {
                envs.push(("XDG_CONFIG_HOME".to_string(), xdg_home));
            }
        }
        _ => {}
    }
    let base: Vec<String> = iter::once(entry.command)
        .chain(entry.args.iter().copied())
        .map(String::from)
        .collect();
    let launched = windows_script_launcher(&base).unwrap_or(base);
    let (command, args) = launched
        .split_first()
        .ok_or_else(|| format!("invalid ACP launch command for '{}'", entry.name))?;
    let mut config = AcpAgentConfig::new(command).args(args.to_vec());
    for (name, value) in envs {
        config = config.env(name, value);
    }
    Ok(AcpAgent::new(config))
}

/// Build an ACP JSON-RPC error carrying a human-readable `message`.
pub(crate) fn acp_error(message: impl Into<String>) -> AcpError {
    let mut error = AcpError::internal_error();
    error.message = message.into();
    error
}

/// Wall-clock bound for ONE ACP handshake step (initialize, session open,
/// config picks, mode bind). A harness that never answers its handshake
/// would otherwise block the requesting agent loop forever with no event and
/// no error - the docs of [`call`] keep the TURN unbounded by design (work
/// can legitimately be long), but the handshake is setup, not work: past
/// this bound it is a hung launch, and the tool must FAIL so the requesting
/// loop continues.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a stopped turn waits for the agent's own stop reason after
/// `session/cancel` before the session is declared unusable. Without this
/// bound, hiding or closing a pane whose harness ignores cancellation would
/// keep the process alive forever (N15).
const CANCEL_GRACE: Duration = Duration::from_secs(10);

/// Run one handshake step under [`HANDSHAKE_TIMEOUT`].
async fn handshake_step<T>(
    what: &str,
    fut: impl std::future::Future<Output = Result<T, AcpError>>,
) -> Result<T, AcpError> {
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, fut).await {
        Ok(result) => result,
        Err(_) => Err(acp_error(format!(
            "ACP {what} timed out after {}s - the harness never answered the handshake; \
             the launch is hung",
            HANDSHAKE_TIMEOUT.as_secs()
        ))),
    }
}

/// Wrap a wire error into a context-carrying `AcpError` WITHOUT discarding
/// its protocol code. The lazy-auth retry points match on
/// `ErrorCode::AuthRequired`; a plain `acp_error` rewrite (internal_error)
/// would erase that code and strand the turn unauthenticated.
pub(crate) fn wrap_acp_failure(prefix: &str, e: AcpError) -> AcpError {
    let mut error = acp_error(format!("{prefix}: {e}"));
    error.code = e.code;
    error
}

/// Check whether `binary` exists in PATH (with the `.exe` variant on Windows).
fn binary_in_path(binary: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| {
            dir.join(binary).is_file()
                // Windows PATHEXT resolution: only relevant on Windows. npm
                // installs CLIs as `.cmd`/`.bat` batch shims (plus an
                // extensionless sh script), all of which are launchable.
                || (cfg!(windows)
                    && ["exe", "cmd", "bat"]
                        .into_iter()
                        .any(|ext| dir.join(format!("{binary}.{ext}")).is_file()))
        })
    })
}

/// Whether `binary` resolves to a native `.exe` image in PATH (Windows only).
///
/// `CreateProcessW` (used by `AcpAgent::spawn_process`) can only launch
/// `.exe` images directly; batch-file shims need the `cmd` detour below.
#[cfg(windows)]
fn exe_in_path(binary: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| dir.join(format!("{binary}.exe")).is_file())
    })
}

/// Whether `binary` resolves to a `.cmd`/`.bat` batch shim in PATH (Windows
/// only) - the shape npm takes when installing global CLIs.
#[cfg(windows)]
fn script_shim_in_path(binary: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| {
            ["cmd", "bat"]
                .into_iter()
                .any(|ext| dir.join(format!("{binary}.{ext}")).is_file())
        })
    })
}

/// Windows workaround for npm-style launch commands (`npx …`, or any CLI
/// installed through `npm install -g`): those are `.cmd`/`.bat` batch shims,
/// and the direct `CreateProcessW` spawn inside `AcpAgent::spawn_process`
/// fails on them with `program not found`. When the launch command is a
/// script shim, the whole invocation is routed through
/// `cmd /d /s /c "<full command line>"` - `/s` makes `cmd` strip the outer
/// quotes that the process-spawning layer adds around the joined line.
///
/// The joined line is interpreted by `cmd.exe`, so any argument containing
/// cmd metacharacters (`& | ^ % < > "`) would be executed/expanded rather
/// than passed through. Those cannot appear in the static [`ACP_AGENTS`]
/// registry, and the guard below refuses to wrap if one ever does - the
/// direct spawn then fails loudly with `program not found` instead of
/// running something unintended.
///
/// Returns `Some(wrapped_args)` when a `cmd` detour is needed, `None`
/// otherwise (native `.exe`, non-Windows, or unsafe-to-wrap argument).
#[cfg(windows)]
pub(crate) fn windows_script_launcher(args: &[String]) -> Option<Vec<String>> {
    const CMD_METACHARACTERS: [char; 7] = ['&', '|', '^', '%', '<', '>', '"'];
    if args
        .iter()
        .any(|arg| arg.chars().any(|c| CMD_METACHARACTERS.contains(&c)))
    {
        return None;
    }
    let command = args.first()?;
    if exe_in_path(command) || !script_shim_in_path(command) {
        return None;
    }
    Some(vec![
        "cmd".to_string(),
        "/d".to_string(),
        "/s".to_string(),
        "/c".to_string(),
        args.join(" "),
    ])
}

/// Non-Windows no-op: Unix spawn resolves scripts through the shebang line.
#[cfg(not(windows))]
pub(crate) fn windows_script_launcher(_args: &[String]) -> Option<Vec<String>> {
    None
}

/// Return installation / configuration guidance for a given agent.
/// User-registered agents carry no canned guidance (their entry IS the
/// configuration), so only built-ins resolve to text.
#[must_use]
pub fn install_hint(agent: &str) -> &'static str {
    ACP_AGENTS
        .iter()
        .find(|entry| entry.name == agent)
        .map_or("", |entry| entry.install_hint)
}

/// Check which ACP agent harnesses the user has installed (all required
/// binaries found in PATH).
///
/// Results are cached in a `OnceLock` so detection runs exactly once
/// per process lifetime. Subsequent calls return the cached list.
pub fn detect_installed() -> &'static Vec<&'static str> {
    static INSTALLED: OnceLock<Vec<&'static str>> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        ACP_AGENTS
            .iter()
            .filter(|agent| agent.requires.iter().all(|bin| binary_in_path(bin)))
            .map(|agent| agent.name)
            .collect()
    })
}

/// Whether the user-registered `agent` has every required binary in PATH.
/// Answers come from a short-TTL cache (see [`custom_installed_cached`])
/// invalidated on every re-registration, so repeated renders stay cheap
/// while a save/remove is still reflected immediately.
#[must_use]
pub fn custom_agent_installed(agent: &str) -> bool {
    custom_installed_cached().contains(&agent)
}

/// Every registered agent name, built-ins first, then user registrations in
/// registration order. The single source of the `subagent_call` tool's
/// agent enum and the pickers' listings, so a setup-registered harness is
/// offered exactly where a built-in one is.
#[must_use]
pub fn all_agent_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = ACP_AGENTS.iter().map(|a| a.name).collect();
    names.extend(
        CUSTOM_AGENTS
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|a| a.name),
    );
    names
}

/// Names of every registered agent whose required binaries are all in PATH,
/// built-ins answered from the cached [`detect_installed`] snapshot (one
/// PATH scan per process) and user registrations probed on demand.
#[must_use]
pub fn installed_agents_snapshot() -> Vec<&'static str> {
    let cached = detect_installed();
    all_agent_names()
        .into_iter()
        .filter(|name| cached.contains(name) || custom_agent_installed(name))
        .collect()
}

/// How long a PATH probe for user-registered harnesses stays valid. Short
/// on purpose: the Settings screen re-renders on every keystroke and each
/// row shows an installed/missing glyph, so without a TTL every redraw
/// would stat every registered binary.
const CUSTOM_PROBE_TTL: Duration = Duration::from_secs(2);

/// Cached PATH-probe answer for user-registered agents: the probe time and
/// the names whose binaries were all found. Invalidated on every
/// re-registration so a save/remove is not shadowed by a stale glyph.
static CUSTOM_PROBE_CACHE: Mutex<Option<(Instant, Vec<&'static str>)>> = Mutex::new(None);

/// Cached PATH probe results for user-registered agents, refreshed at most
/// once per [`CUSTOM_PROBE_TTL`].
fn custom_installed_cached() -> Vec<&'static str> {
    {
        let cache = CUSTOM_PROBE_CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((probed_at, names)) = cache.as_ref()
            && probed_at.elapsed() < CUSTOM_PROBE_TTL
        {
            return names.clone();
        }
    }
    let names: Vec<&'static str> = CUSTOM_AGENTS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|agent| agent.requires.iter().all(|bin| binary_in_path(bin)))
        .map(|agent| agent.name)
        .collect();
    *CUSTOM_PROBE_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), names.clone()));
    names
}

/// Drop the user-registration PATH-probe cache. Called after every
/// successful re-registration so a save/remove is reflected on the next
/// render instead of serving the stale [`CUSTOM_PROBE_TTL`]-old answer.
fn invalidate_custom_probe_cache() {
    *CUSTOM_PROBE_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
}

/// Validate-then-serve path sandbox (non-Unix fallback, and the unit-test
/// subject for sandbox semantics).
///
/// On Unix the fs handlers use the kernel-pinned component walk in
/// [`super::sandbox`] instead - the read/write descriptor is obtained during
/// the walk, so there is no validate-then-use window - while this helper
/// remains the non-Unix fallback and the direct unit-test subject.
///
/// ACP agents send absolute paths; a request that resolves OUTSIDE the
/// workspace - a different absolute prefix, or the same prefix escaping it
/// through `..` segments or symlinks - is rejected instead of served.
///
/// Three gates run in sequence:
///
/// 1. **Canonical root** - the workspace root is canonicalized first, so
///    containment runs in fully-resolved space (on macOS `/tmp` is a symlink
///    to `/private/tmp`).
/// 2. **Lexical** - the request must be rooted at the workspace (either its
///    given or canonical spelling) and must not climb out through `..`
///    components.
/// 3. **Component walk** - each relative component is appended to the
///    resolved base and checked with `symlink_metadata` (which does NOT
///    follow the final entry): an encountered symlink is canonicalized
///    immediately and its target must stay inside the workspace; a DANGLING
///    symlink therefore fails closed (its target cannot be verified), while
///    a plain MISSING component is appended as-is - a write legitimately
///    creates new files and directories. Because the walk never descends
///    into a non-existent component, no later component can hide a symlink.
///
/// NOTE: on Unix this check alone is NOT sufficient for serving (a TOCTOU
/// window opens between this validation and the subsequent `std::fs`
/// operation); it is the non-Unix fallback where that window is accepted,
/// and a fast lexical pre-filter in tests.
///
/// The returned path is the resolved one the handlers operate on (symlinks
/// encountered on the way are already resolved).
///
/// # Errors
///
/// Returns an ACP error when the path escapes the workspace root, a symlink
/// inside it dangles or points outside, or the workspace itself is not
/// accessible.
#[cfg(any(not(unix), test))]
pub(crate) fn ensure_path_within(root: &Path, requested: &Path) -> Result<PathBuf, AcpError> {
    let canonical_root = root.canonicalize().map_err(|e| {
        acp_error(format!(
            "session workspace '{}' is not accessible: {e}",
            root.display()
        ))
    })?;

    // Lexical gate (see above).
    let inside = requested
        .strip_prefix(root)
        .ok()
        .or_else(|| requested.strip_prefix(&canonical_root).ok());
    let Some(relative) = inside else {
        return Err(outside_workspace_error(requested));
    };
    if relative
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(outside_workspace_error(requested));
    }

    // Component walk (see above).
    let mut resolved = canonical_root.clone();
    for component in relative.components() {
        let candidate = resolved.join(component);
        match candidate.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => {
                // The entry itself exists and is a symlink: resolve it NOW.
                // A dangling symlink (unresolvable target) fails closed.
                let target = candidate
                    .canonicalize()
                    .map_err(|_| outside_workspace_error(requested))?;
                if !target.starts_with(&canonical_root) {
                    return Err(outside_workspace_error(requested));
                }
                resolved = target;
            }
            Ok(_) => resolved = candidate,
            // Missing entry: plain append. Everything below a missing
            // component is necessarily missing too (no hidden symlinks),
            // and the fs handlers create the intermediate directories.
            Err(_) => resolved = candidate,
        }
    }
    if !resolved.starts_with(&canonical_root) {
        return Err(outside_workspace_error(requested));
    }
    Ok(resolved)
}

/// The rejection error for a path that escapes the session workspace.
pub(crate) fn outside_workspace_error(requested: &Path) -> AcpError {
    acp_error(format!(
        "path '{}' resolves outside the session workspace; refusing to serve it",
        requested.display()
    ))
}

/// Apply the protocol's 1-based `line`/`limit` window to file content
/// (shared by the sandboxed and fallback read paths).
#[must_use]
pub(crate) fn slice_lines(content: &str, line: Option<u32>, limit: Option<u32>) -> String {
    let start = line.map_or(0, |line| line.saturating_sub(1) as usize);
    match limit {
        None if start == 0 => content.to_string(),
        limit => content
            .lines()
            .skip(start)
            .take(limit.map_or(usize::MAX, |l| l as usize))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// Serve `fs/read_text_file`, sandboxed to the workspace root.
///
/// Unix: kernel-pinned component walk (see [`sandbox`](super::sandbox)) -
/// the read descriptor is obtained DURING the walk, so a concurrent swap of
/// a validated directory for an outside symlink is caught at open time and
/// there is no validate-then-use window. Other platforms fall back to
/// validate-then-serve via [`ensure_path_within`].
#[cfg(unix)]
fn serve_read(
    root: &super::sandbox::PinnedRoot,
    requested: &Path,
    line: Option<u32>,
    limit: Option<u32>,
) -> Result<String, AcpError> {
    super::sandbox::read(root, requested, line, limit)
}

/// See [`serve_read`]; non-Unix platforms use validate-then-serve.
#[cfg(not(unix))]
fn serve_read(
    root: &Path,
    requested: &Path,
    line: Option<u32>,
    limit: Option<u32>,
) -> Result<String, AcpError> {
    let path = ensure_path_within(root, requested)?;
    let content = std::fs::read_to_string(&path)
        .map_err(|e| acp_error(format!("failed to read {}: {e}", requested.display())))?;
    Ok(slice_lines(&content, line, limit))
}

/// Serve `fs/write_text_file`, sandboxed to the workspace root (see
/// [`serve_read`] for the platform split). Missing intermediate directories
/// are created inside the workspace.
#[cfg(unix)]
fn serve_write(
    root: &super::sandbox::PinnedRoot,
    requested: &Path,
    content: &str,
) -> Result<(), AcpError> {
    super::sandbox::write(root, requested, content)
}

/// See [`serve_write`]; non-Unix platforms use validate-then-serve.
#[cfg(not(unix))]
fn serve_write(root: &Path, requested: &Path, content: &str) -> Result<(), AcpError> {
    let path = ensure_path_within(root, requested)?;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&path, content)
        .map_err(|e| acp_error(format!("failed to write {}: {e}", requested.display())))
}

/// Stable, serde-shaped string for an ACP [`StopReason`].
///
/// The persisted `SubAgentCallOutput.stop_reason` must not depend on `Debug`
/// formatting (which can change with crate versions); these snake_case names
/// mirror the protocol's wire spelling. Unknown variants (the enum is
/// `#[non_exhaustive]`) degrade to their debug form instead of panicking.
#[must_use]
pub(crate) fn stop_reason_str(reason: StopReason) -> String {
    match reason {
        StopReason::EndTurn => "end_turn".to_string(),
        StopReason::MaxTokens => "max_tokens".to_string(),
        StopReason::MaxTurnRequests => "max_turn_requests".to_string(),
        StopReason::Refusal => "refusal".to_string(),
        StopReason::Cancelled => "cancelled".to_string(),
        other => format!("{other:?}"),
    }
}

/// Validate that `agent` is registered (built-in table or user registry).
///
/// # Errors
///
/// Returns an error if the agent name is not found.
pub fn validate_agent(agent: &str) -> Result<(), String> {
    if find_agent(agent).is_some() {
        Ok(())
    } else {
        Err(format!(
            "Unsupported agent '{agent}'. Supported agents (ACP): {}. Use bash_run for shell commands.",
            all_agent_names().join(", "),
        ))
    }
}

/// Resolve the session `cwd` a harness receives, once for every entry
/// point (`call`, `replay`, `session_snapshot`).
///
/// The ACP harnesses validate the session cwd themselves - goose's
/// `validate_absolute_cwd` rejects a relative path outright ("cwd must be
/// an absolute path") and a directory that no longer exists ("invalid
/// directory path", the `invalid_params` rejection behind a pane's
/// "[replay failed] ACP session/load failed: Invalid params"), so morpheus
/// prepares the path before it ever reaches the wire:
///
/// 1. `canonicalize` - the TUI stores the working directory as the user
///    typed it (which may be relative, `.` in an in-place `morpheus`) and
///    resolves symlinked roots lazily; the harness wants the resolved
///    absolute spelling.
/// 2. When the path does not exist (or is not a directory) anymore, the
///    behavior splits by strictness:
///    - [`CwdStrictness::Strict`] (the LIVE-TURN path, `call`): the
///      original path rides through and the harness rejects it. A live
///      turn's fs requests are served against the session cwd and
///      auto-approved under the pane's Yolo mode - silently substituting
///      a vanished workspace (the common case: a worktree under
///      `<OS temp>/morpheus-worktrees` a reboot's temp cleaner deleted) with
///      the user's home directory would run the agent in `~` and widen
///      the sandbox there without the user ever learning the workspace
///      is gone. Failing loudly preserves the exact pre-fix behavior
///      (`PinnedRoot::acquire` already refused an inaccessible workspace)
///      and the next prompt through the normal turn path degrades to a
///      fresh session as designed.
///    - [`CwdStrictness::Substitute`] (the READ-ONLY passes, `replay` /
///      `session_snapshot`): fall back to the user's home directory.
///      The harness's own store keyed the session by the ORIGINAL cwd,
///      so replaying in the session's true directory is impossible - the
///      choice is between an unconditional rejection and a best-effort
///      load in a stable directory. The home fallback follows goose's own
///      recovery direction (aaif-goose/goose#10643: substitute the home
///      directory on `session/load` when the stored cwd is gone) so the
///      transcript replay proceeds; nothing is prompted and no fs request
///      is ever served on these passes.
///
/// An existing directory keeps its canonical spelling - never silently
/// redirected. The original path is returned when even the fallback
/// cannot be resolved (`None` home), preserving the harness's own
/// rejection message instead of masking it with a made-up one.
#[must_use]
pub fn prepare_session_cwd(cwd: &std::path::Path, strictness: CwdStrictness) -> std::path::PathBuf {
    if let Ok(resolved) = std::fs::canonicalize(cwd)
        && resolved.is_dir()
    {
        return resolved;
    }
    // Missing (or otherwise unusable) directory. The live-turn path never
    // substitutes: a real rejection beats a silently relocated sandbox.
    if strictness == CwdStrictness::Strict {
        return cwd.to_path_buf();
    }
    // The read-only passes substitute home when it resolves to a real
    // directory, and log the substitution - a silent path swap would be
    // indistinguishable from a bug in the harness.
    if let Some(home) = home_dir()
        && let Ok(home) = std::fs::canonicalize(&home)
        && home.is_dir()
    {
        log::warn!(
            "subagent session cwd '{}' no longer exists; \
             falling back to home '{}' for this read-only pass",
            cwd.display(),
            home.display()
        );
        return home;
    }
    log::warn!(
        "subagent session cwd '{}' no longer exists and no home \
         directory resolved; passing it through for the harness to reject",
        cwd.display()
    );
    cwd.to_path_buf()
}

/// The cwd strictness a [`prepare_session_cwd`] caller asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CwdStrictness {
    /// The LIVE-TURN path (`call`): a missing workspace must fail loudly -
    /// no silent substitution, the harness (or the sandbox pin) rejects.
    Strict,
    /// The READ-ONLY passes (`replay`, `session_snapshot`): a missing
    /// workspace substitutes the home directory so the load/probe proceeds.
    Substitute,
}

/// The user's home directory, when it resolves to a real directory: `HOME`
/// first (normalized, so a Git-Bash `/c/Users/...` spelling becomes a
/// Windows path), then `USERPROFILE` on Windows. `None` when neither
/// resolves - the caller degrades to passing the original path through.
fn home_dir() -> Option<String> {
    if let Some(h) = std::env::var_os("HOME") {
        // Lossy on invalid UTF-8 (unpaired surrogates): the is_dir probe
        // then fails and resolution degrades safely to USERPROFILE.
        let h = normalize_shell_path(&h.to_string_lossy());
        if std::path::Path::new(&h).is_dir() {
            return Some(h);
        }
    }
    if let Some(up) = std::env::var_os("USERPROFILE") {
        let up = up.to_string_lossy().into_owned();
        if std::path::Path::new(&up).is_dir() {
            return Some(up);
        }
    }
    None
}

/// Translate a POSIX-style absolute path (Git Bash/MSYS spelling) into the
/// native Windows form, leaving native paths untouched.
fn normalize_shell_path(path: &str) -> String {
    #[cfg(not(windows))]
    {
        path.to_string()
    }
    #[cfg(windows)]
    {
        msys_to_windows(path).unwrap_or_else(|| path.to_string())
    }
}

/// Map `/c/Users/me` (and `/cygdrive/c/Users/me`) to `C:/Users/me`.
#[cfg(windows)]
fn msys_to_windows(path: &str) -> Option<String> {
    let rest = path
        .strip_prefix("/cygdrive/")
        .or_else(|| path.strip_prefix('/'))?;
    let mut chars = rest.chars();
    let drive = chars.next()?;
    if !drive.is_ascii_alphabetic() || chars.next()? != '/' {
        return None;
    }
    Some(format!(
        "{}:/{}",
        drive.to_ascii_uppercase(),
        chars.as_str()
    ))
}

#[cfg(test)]
mod cwd_preparation_tests {
    use super::{CwdStrictness, prepare_session_cwd};
    use std::path::PathBuf;

    /// An EXISTING directory canonicalizes: a RELATIVE spelling resolves
    /// against the process cwd, and a symlinked root resolves to its target.
    /// The test uses a relative spelling so the resolution runs against the
    /// process cwd.
    #[test]
    fn existing_directory_resolves_to_absolute_and_directory() {
        let base = std::env::current_dir().expect("cwd");
        let dir = tempfile::TempDir::new_in(&base).expect("tempdir");
        // A relative spelling of the tempdir (`./tmp-xyz/…`), relative to
        // the process cwd the helper resolves against.
        let relative = dir
            .path()
            .strip_prefix(&base)
            .expect("tempdir under cwd strips to a relative rest");
        let relative = PathBuf::from(".").join(relative);
        let prepared = prepare_session_cwd(&relative, CwdStrictness::Strict);
        assert!(prepared.is_absolute(), "{prepared:?} must be absolute");
        assert!(
            prepared.canonicalize().expect("canonical") == dir.path().canonicalize().expect("cwd"),
            "{prepared:?} must be the tempdir"
        );
    }

    /// A path that NO LONGER EXISTS - the rebooted-worktree case, the exact
    /// shape behind goose's `invalid directory path` rejection - takes the
    /// home fallback on the LENIENT passes so `session/load` is judged on
    /// the session id instead of being rejected on the ghost cwd before
    /// the transcript replay starts.
    #[test]
    fn missing_directory_falls_back_to_home_when_lenient() {
        let ghost = std::env::temp_dir()
            .join("morpheus-cwd-test-missing")
            .join("definitely-gone");
        assert!(!ghost.exists());
        let prepared = prepare_session_cwd(&ghost, CwdStrictness::Substitute);
        // The fallback is the home directory when it resolves; only when
        // NO home resolves at all does the original path ride through for
        // the harness to reject (the documented degrade - pinned by the
        // sibling strict test). On a normal environment the result is a
        // REAL directory.
        assert!(
            prepared.is_dir(),
            "{prepared:?} must be an existing directory"
        );
    }

    /// The STRICT pass (the live-turn path, `call`) never substitutes: a
    /// missing workspace keeps its original spelling and the harness (or
    /// the sandbox pin) rejects it loudly - a silent home relocation would
    /// run the turn and widen the fs sandbox into `~` without the user
    /// ever learning the workspace is gone.
    #[test]
    fn missing_directory_stays_raw_when_strict() {
        let ghost = std::env::temp_dir()
            .join("morpheus-cwd-test-missing")
            .join("strictly-gone");
        assert!(!ghost.exists());
        let prepared = prepare_session_cwd(&ghost, CwdStrictness::Strict);
        assert_eq!(prepared, ghost, "strict must pass the ghost path through");
    }

    /// A session cwd must pass `is_dir`, so a file takes the home fallback
    /// in lenient mode.
    #[test]
    fn existing_file_takes_the_fallback() {
        let file = tempfile::NamedTempFile::new().expect("tempfile");
        assert!(file.path().is_file());
        let prepared = prepare_session_cwd(file.path(), CwdStrictness::Substitute);
        assert!(
            prepared.is_dir(),
            "{prepared:?} must fall back to a directory"
        );
    }
}

/// Call a sub-agent harness over ACP and return its final output.
///
/// 1. Looks up `agent` (built-in table or user registry) via [`find_agent`]
///    to get the ACP launch command.
/// 2. Runs a full ACP client turn (see the [module docs](self)):
///    `initialize` → `session/new` (or, when resuming,
///    `session/resume`/`session/load`, falling back to `session/new` on any
///    resume failure) → `session/prompt`, auto-approving permission
///    requests and serving `fs/*` requests. Authentication is lazy: an
///    `auth_required` rejection triggers one `authenticate` attempt and a
///    retry of the rejected operation (see
///    [`authenticate_on_auth_required`]).
///    The shared stop flag is raced against the prompt await; a trigger
///    sends `session/cancel` and the agent ends the turn itself.
/// 3. Streams typed [`SubagentEvent`]s through `chunk_tx` (for the TUI)
///    while feeding the message text to the turn's closure
///    ([`TurnClosure`](crate::closure::TurnClosure)).
/// 4. Permission handling is MODE-AWARE: `permission_rx: Some(rx)` makes
///    every `session/request_permission` surface as a
///    [`SubagentEvent::PermissionRequest`] and AWAIT the user's option pick
///    on that channel (the TUI's permission box). `None` keeps the
///    headless auto-approve (the Yolo contract - the split ran every pane
///    YOLO by design long before modes mapped).
/// 5. Returns `(final_report, stop_reason, Option<session_id>)` when
///    the turn ends - the report is the message written after the LAST
///    tool call, with a fallback to the last completed message - and the
///    session id only when it ended protocol-clean
///    (`Some` is withheld on error arms) - or an error when
///    the harness fails before producing any output.
///
/// The ACP session runs on a dedicated current-thread runtime inside a
/// blocking task, isolating the SDK's connection machinery from the ambient
/// runtime flavor and keeping the caller's future `Send`.
///
/// # Errors
///
/// Returns an error if the agent is unsupported, the harness cannot be
/// launched, or the ACP turn fails before any output. There is NO time
/// limit: the turn runs until the agent ends it or the user stops it.
///
/// # Panics
///
/// Panics if the internal mutex protecting the output buffer is poisoned
/// (only possible if another thread panicked while holding the lock).
#[allow(clippy::unwrap_used)]
#[allow(clippy::too_many_arguments)]
pub async fn call(
    agent: &str,
    input: &str,
    resume: Option<String>,
    picks: &[(String, String)],
    mode: Option<&str>,
    permission_rx: Option<
        tokio::sync::mpsc::UnboundedReceiver<super::events::PanePermissionAnswer>,
    >,
    cwd: PathBuf,
    stop_signal: Arc<AtomicBool>,
    chunk_tx: tokio::sync::mpsc::UnboundedSender<SubagentEvent>,
) -> Result<(String, String, Option<String>), String> {
    // OpenCode is driven through its own server (see `opencode`); every
    // other harness - and OpenCode itself when the native transport is
    // disabled - takes the generic ACP path below. Callers never see the
    // difference.
    if super::opencode::is_native(agent) {
        return super::opencode::call(
            agent,
            input,
            resume,
            picks,
            mode,
            permission_rx,
            cwd,
            stop_signal,
            chunk_tx,
        )
        .await;
    }
    validate_agent(agent)?;
    let entry = find_agent(agent).ok_or_else(|| format!("unknown agent '{agent}'"))?;
    // Absolute, resolved session cwd for EVERY request on this connection
    // (`session/new`, resume/load, the fs roots): the harnesses validate
    // it, so a relative TUI spelling must be resolved before the wire -
    // see `prepare_session_cwd`. STRICT: a live turn never silently
    // relocates a vanished workspace into the home sandbox.
    let cwd = prepare_session_cwd(&cwd, CwdStrictness::Strict);
    // The caller's picks win - the /agents config box writes the user's
    // choices into the pane's config cache and every turn re-applies them
    // (`apply_session_picks`), so the choices survive. A model-less pick
    // set falls back to the registry default (kilo's ACP default is a
    // paid-tier model that fails the prompt). OWNED: the picks move into
    // the blocking turn task, outliving this call's borrows.
    let mut owned: Vec<(String, String)> = picks.to_vec();
    if !entry.model.is_empty() && !owned.iter().any(|(id, _)| id == "model") {
        owned.push(("model".to_string(), entry.model.to_string()));
    }
    let picks = owned;
    let launcher = agent_launcher(&entry)?
        // Surface harness stderr in the logs to ease debugging of
        // unauthenticated/failed launches.
        .with_debug(|line, direction| {
            if matches!(direction, LineDirection::Stderr) {
                log::debug!("subagent ACP stderr: {line}");
            }
        });

    let accumulated: Arc<Mutex<super::closure::TurnClosure>> =
        Arc::new(Mutex::new(super::closure::TurnClosure::default()));
    let input = input.to_string();
    let mode = mode.map(str::to_string);

    // The turn runs to completion with NO time limit: a sub-agent may work
    // for hours and the only legitimate way to end it is the user's stop
    // signal (raced against the prompt await inside `run_session`), which
    // makes the agent end the turn itself with `StopReason::Cancelled`.
    let turn = {
        let accumulated = accumulated.clone();
        tokio::task::spawn_blocking(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("failed to build ACP runtime: {e}"))?
                .block_on(run_session(
                    launcher,
                    input,
                    resume,
                    cwd,
                    &picks,
                    mode,
                    permission_rx,
                    accumulated,
                    stop_signal,
                    chunk_tx,
                ))
        })
        .await
        .map_err(|e| format!("sub-agent task failed: {e}"))?
    };

    let final_output = accumulated.lock().unwrap().output();

    match turn {
        // Turn completed: the closure already retained the final message
        // (post-tool-calls) - see the `TurnClosure` contract on `output`.
        Ok((stop_reason, session_id)) => Ok((final_output, stop_reason, Some(session_id))),
        // Turn errored: partial output (if any) is still worth returning.
        // The turn's own session id is NOT propagated - an errored turn's
        // session state is unreliable, so its id is not (re)stored here.
        // An OLDER stored id for this agent stays in place and is resumed
        // again by the next default call; a stale one self-heals via the
        // `session/new` fallback in `open_or_resume_session`.
        Err(session_error) => {
            if final_output.is_empty() {
                Err(session_error)
            } else {
                log::warn!("sub-agent '{agent}' ACP turn failed: {session_error}");
                Ok((final_output, "error".to_string(), None))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Persistent pane sessions
// ---------------------------------------------------------------------------
//
// A pane keeps ONE harness process and ONE ACP session alive between turns
// (see `docs/tools/subagent/acp-persistent-session-guarantees.md`). The
// supervisor thread below owns the connection and serializes turns through a
// command channel; a [`SessionHandle`] is the pane's only way in. Everything
// the per-turn `call` path does (lazy auth, picks, mode, permission routing,
// fs serving, closure report, cancellation) still happens - just once per
// connection instead of once per turn.

/// What one turn on a live session produced.
#[derive(Debug, Clone)]
pub struct TurnOutcome {
    /// The turn's report (the last message after the last tool call, with the
    /// same fallback the per-turn path uses).
    pub output: String,
    /// The ACP stop reason (`"end_turn"`, `"cancelled"`, `"error"`, …).
    pub stop_reason: String,
    /// The session id, when the turn had one. ACP only reports it for a
    /// protocol-clean turn, so an errored ACP turn leaves the previous
    /// binding in place, exactly like the per-turn `call`. The native
    /// OpenCode transport also reports it for a failed turn: its server
    /// persists the session, and the pane must resume it instead of starting
    /// a new conversation.
    pub session_id: Option<String>,
    /// The turn failed at the protocol level: the caller drops the handle so
    /// the next dispatch opens a fresh session (a named rebuild reason).
    pub failed: bool,
}

impl TurnOutcome {
    fn closed() -> Self {
        Self {
            output: "The ACP session closed before answering the turn.".to_string(),
            stop_reason: "error".to_string(),
            session_id: None,
            failed: true,
        }
    }
}

/// One turn requested on a live session.
struct TurnRequest {
    prompt: LivePrompt,
    mode: TurnMode,
    permission_rx:
        Option<tokio::sync::mpsc::UnboundedReceiver<super::events::PanePermissionAnswer>>,
    stop_signal: Arc<AtomicBool>,
    chunk_tx: tokio::sync::mpsc::UnboundedSender<SubagentEvent>,
    reply: tokio::sync::oneshot::Sender<TurnOutcome>,
}

type ModeSelector = Box<dyn FnOnce(&[super::events::AgentSessionMode]) -> Option<String> + Send>;
type RequiredMode =
    Box<dyn FnOnce(&[super::events::AgentSessionMode]) -> Result<String, String> + Send>;

enum TurnMode {
    Fixed(Option<String>),
    Select(ModeSelector),
    Require(RequiredMode),
}

/// The provider-neutral payload for a live external prompt.
pub struct LivePrompt {
    pub text: String,
    /// Encoded PNGs attached to the prompt.
    pub images: Vec<Vec<u8>>,
    pub picks: Vec<(String, String)>,
    /// A retained context the caller expects to resume before sending input.
    pub expected_session: Option<String>,
    /// Require the confirmed native fork to exist before sending input.
    pub require_existing_session: bool,
    /// Present native OpenCode questions in this turn's frontend.
    pub interactive_questions: bool,
}

impl TurnMode {
    fn resolve(self, modes: &[super::events::AgentSessionMode]) -> Result<Option<String>, String> {
        match self {
            Self::Fixed(mode) => Ok(mode),
            Self::Select(select) => Ok(select(modes)),
            Self::Require(select) => {
                let selected = select(modes)?;
                if modes.iter().any(|mode| mode.id == selected) {
                    Ok(Some(selected))
                } else {
                    Err("The selected mode is unavailable in this agent session.".into())
                }
            }
        }
    }
}

/// The content blocks for one prompt: the user's text (when there is any)
/// followed by one base64 `image` block per attached picture. A pane turn can
/// arrive with images only, so an empty text block is left out instead of
/// sending a blank text part.
fn prompt_blocks(input: &str, images: &[Vec<u8>]) -> Vec<ContentBlock> {
    use base64::Engine as _;
    let mut blocks = Vec::with_capacity(images.len() + 1);
    if !input.is_empty() {
        blocks.push(ContentBlock::Text(TextContent::new(input)));
    }
    blocks.extend(images.iter().map(|png| {
        ContentBlock::Image(ImageContent::new(
            base64::engine::general_purpose::STANDARD.encode(png),
            "image/png",
        ))
    }));
    blocks
}

#[cfg(test)]
mod prompt_block_tests {
    use base64::Engine as _;

    use super::prompt_blocks;
    use agent_client_protocol::schema::v1::ContentBlock;

    #[test]
    fn images_follow_the_text_as_base64_png_blocks() {
        let blocks = prompt_blocks("what is this?", &[vec![1, 2, 3]]);
        assert_eq!(blocks.len(), 2);
        assert!(matches!(&blocks[0], ContentBlock::Text(text) if text.text == "what is this?"));
        let ContentBlock::Image(image) = &blocks[1] else {
            panic!("the attachment must be an image block: {blocks:?}");
        };
        assert_eq!(image.mime_type, "image/png");
        assert_eq!(
            image.data,
            base64::engine::general_purpose::STANDARD.encode([1u8, 2, 3])
        );
    }

    #[test]
    fn an_image_only_prompt_carries_no_blank_text_block() {
        let blocks = prompt_blocks("", &[vec![0x89], vec![0x42]]);
        assert_eq!(blocks.len(), 2);
        assert!(
            blocks
                .iter()
                .all(|block| matches!(block, ContentBlock::Image(_)))
        );
    }
}

/// Commands the supervisor thread accepts.
enum HostCommand {
    Turn(Box<TurnRequest>),
    /// Close the session and the harness process.
    Shutdown,
}

/// Per-turn notification/permission routing, swapped by the supervisor before
/// every prompt. Events outside a turn (nothing should produce them) are
/// dropped rather than leaking into the next turn.
#[derive(Default)]
struct HostShared {
    sink: Mutex<Option<TurnSink>>,
    permission: Mutex<Option<PermissionSlot>>,
    /// Whether the pane asks the user for permissions at all (non-Yolo).
    /// Kept across turns so a request that arrives after a turn ended is
    /// answered `Cancelled` instead of being silently auto-approved (N6).
    interactive: AtomicBool,
    /// Chrome (command list, config options) published while no turn is
    /// running - the session-open window. It is handed to the next turn's
    /// stream, so the pane does not lose what the harness advertised around
    /// the handshake.
    pending_chrome: Mutex<Vec<SubagentEvent>>,
    shutdown: Arc<AtomicBool>,
}

/// Whether `event` is pane chrome rather than turn content.
fn is_chrome(event: &SubagentEvent) -> bool {
    matches!(
        event,
        SubagentEvent::Commands { .. } | SubagentEvent::ConfigOptions { .. }
    )
}

struct TurnSink {
    chunk_tx: tokio::sync::mpsc::UnboundedSender<SubagentEvent>,
    accumulated: Arc<Mutex<super::closure::TurnClosure>>,
}

struct PermissionSlot {
    identity: Arc<()>,
    session_id: SessionId,
    published: bool,
    rx: Option<tokio::sync::mpsc::UnboundedReceiver<super::events::PanePermissionAnswer>>,
    stop_signal: Arc<AtomicBool>,
    chunk_tx: tokio::sync::mpsc::UnboundedSender<SubagentEvent>,
}

fn restore_permission_receiver(
    slot: Option<&mut PermissionSlot>,
    identity: &Arc<()>,
    receiver: tokio::sync::mpsc::UnboundedReceiver<super::events::PanePermissionAnswer>,
) {
    if let Some(slot) = slot
        && Arc::ptr_eq(&slot.identity, identity)
    {
        slot.rx = Some(receiver);
    }
}

struct PromptPermissionWindow {
    session_id: SessionId,
    identity: Arc<()>,
    published: bool,
}

fn prompt_window_matches(
    window: Option<&PromptPermissionWindow>,
    session: &SessionId,
    identity: &Arc<()>,
) -> bool {
    window.is_some_and(|window| {
        window.session_id == *session && Arc::ptr_eq(&window.identity, identity)
    })
}

fn permission_stopped(stop: &AtomicBool, shutdown: Option<&AtomicBool>) -> bool {
    stop.load(Ordering::Relaxed) || shutdown.is_some_and(|signal| signal.load(Ordering::Relaxed))
}

fn permission_after_stop(
    picked: Option<super::events::PanePermissionAnswer>,
    stop: &AtomicBool,
    shutdown: Option<&AtomicBool>,
) -> Option<super::events::PanePermissionAnswer> {
    if permission_stopped(stop, shutdown) {
        None
    } else {
        picked
    }
}

/// The pane's handle to its live ACP session.
///
/// Dropping every clone closes the command channel and lets the supervisor
/// finish; [`Self::shutdown`] asks it to stop immediately (it also aborts the
/// turn in flight, so a pane that is being hidden or closed never leaves the
/// harness working in the background).
pub struct SessionHandle {
    backend: SessionBackend,
    cwd: PathBuf,
    shutdown: Arc<AtomicBool>,
    /// Why the supervisor is closing: a failed handshake, a harness that
    /// refused the session, an unpinnable workspace, a dead transport. The
    /// pending turn's reply channel dies with the thread, so this slot is the
    /// only place the real reason survives - without it every one of those
    /// failures surfaces as the generic "closed before answering the turn"
    /// (G9/G22).
    closed_reason: Arc<Mutex<Option<String>>>,
}

/// What drives a pane's live session: the ACP supervisor thread, or the
/// native OpenCode server (see [`super::opencode`]).
enum SessionBackend {
    Acp(tokio::sync::mpsc::UnboundedSender<HostCommand>),
    OpenCode(Arc<super::opencode::session::Session>),
}

impl Clone for SessionHandle {
    fn clone(&self) -> Self {
        Self {
            backend: self.backend.clone(),
            cwd: self.cwd.clone(),
            shutdown: self.shutdown.clone(),
            closed_reason: self.closed_reason.clone(),
        }
    }
}

impl std::fmt::Debug for SessionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionHandle")
            .field("cwd", &self.cwd)
            .field("alive", &self.is_alive())
            .finish()
    }
}

impl Clone for SessionBackend {
    fn clone(&self) -> Self {
        match self {
            Self::Acp(tx) => Self::Acp(tx.clone()),
            Self::OpenCode(session) => Self::OpenCode(Arc::clone(session)),
        }
    }
}

impl SessionHandle {
    /// Build a handle backed by the native OpenCode session.
    pub(crate) fn from_native(
        session: Arc<super::opencode::session::Session>,
        cwd: PathBuf,
    ) -> Self {
        Self {
            backend: SessionBackend::OpenCode(session),
            cwd,
            shutdown: Arc::new(AtomicBool::new(false)),
            closed_reason: Arc::new(Mutex::new(None)),
        }
    }

    /// The canonical cwd the session was opened in.
    #[must_use]
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Whether this handle still answers (the supervisor thread or the
    /// native server process is alive).
    #[must_use]
    pub fn is_alive(&self) -> bool {
        match &self.backend {
            SessionBackend::Acp(tx) => !tx.is_closed(),
            SessionBackend::OpenCode(session) => session.is_alive(),
        }
    }

    /// Get the modes from this handle's live native server before a prompt.
    ///
    /// Returns `None` for ACP agents (which publish modes during the turn)
    /// or if the caller stops the probe.
    ///
    /// # Errors
    ///
    /// Returns the native server's error if the mode catalog cannot be read.
    pub async fn native_modes(
        &self,
        stop: &AtomicBool,
    ) -> Result<Option<Vec<super::events::AgentSessionMode>>, String> {
        match &self.backend {
            SessionBackend::Acp(_) => Ok(None),
            SessionBackend::OpenCode(session) => session.modes(stop).await,
        }
    }

    /// Fork a provider session after the kept prompts and switch this handle to the new
    /// session. Only transports that can verify the exact fork point support
    /// this. The caller selects the summary handoff for ACP.
    ///
    /// # Errors
    ///
    /// Returns the transport, transcript, or provider error.
    pub async fn fork_from(
        &self,
        parent_session_id: &str,
        kept_prompts: &[String],
    ) -> Result<String, String> {
        match &self.backend {
            SessionBackend::Acp(_) => {
                Err("the current ACP transport cannot specify a fork point".to_string())
            }
            SessionBackend::OpenCode(session) => {
                session.fork_from(parent_session_id, kept_prompts).await
            }
        }
    }

    /// Whether the session was opened in the same workspace as `cwd`. A moved
    /// worktree fails this check on purpose: the session must be rebuilt in
    /// the new directory (the dispatch sends the handoff block once).
    #[must_use]
    pub fn matches_cwd(&self, cwd: &Path) -> bool {
        prepare_session_cwd(cwd, CwdStrictness::Strict) == self.cwd
    }

    /// Ask the supervisor to close the session and its harness process. Safe
    /// to call more than once and from any thread.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        match &self.backend {
            SessionBackend::Acp(tx) => {
                let _ = tx.send(HostCommand::Shutdown);
            }
            SessionBackend::OpenCode(session) => session.shutdown(),
        }
    }

    /// Run one turn on the live session and await its outcome.
    ///
    /// Turns are serialized by the supervisor (the pane dispatch gate already
    /// guarantees one at a time); a cancelled turn still waits for the agent's
    /// own stop reason, per the ACP contract.
    #[expect(
        clippy::too_many_arguments,
        reason = "Preserve the fixed-mode API used by the existing pane and WhatsApp callers"
    )]
    pub async fn run_turn(
        &self,
        input: String,
        images: Vec<Vec<u8>>,
        picks: &[(String, String)],
        mode: Option<&str>,
        permission_rx: Option<
            tokio::sync::mpsc::UnboundedReceiver<super::events::PanePermissionAnswer>,
        >,
        stop_signal: Arc<AtomicBool>,
        chunk_tx: tokio::sync::mpsc::UnboundedSender<SubagentEvent>,
    ) -> TurnOutcome {
        self.run_turn_inner(
            LivePrompt {
                text: input,
                images,
                picks: picks.to_vec(),
                expected_session: None,
                require_existing_session: false,
                interactive_questions: false,
            },
            TurnMode::Fixed(mode.map(str::to_string)),
            permission_rx,
            stop_signal,
            chunk_tx,
        )
        .await
    }

    /// Choose a mode from the current connection's catalog before prompting.
    pub async fn run_turn_selecting_mode(
        &self,
        prompt: LivePrompt,
        select_mode: impl FnOnce(&[super::events::AgentSessionMode]) -> Option<String> + Send + 'static,
        permission_rx: Option<
            tokio::sync::mpsc::UnboundedReceiver<super::events::PanePermissionAnswer>,
        >,
        stop_signal: Arc<AtomicBool>,
        chunk_tx: tokio::sync::mpsc::UnboundedSender<SubagentEvent>,
    ) -> TurnOutcome {
        self.run_turn_inner(
            prompt,
            TurnMode::Select(Box::new(select_mode)),
            permission_rx,
            stop_signal,
            chunk_tx,
        )
        .await
    }

    /// Require a mode from the live catalog before sending the prompt.
    pub async fn run_turn_requiring_mode(
        &self,
        prompt: LivePrompt,
        select_mode: impl FnOnce(&[super::events::AgentSessionMode]) -> Result<String, String>
        + Send
        + 'static,
        permission_rx: Option<
            tokio::sync::mpsc::UnboundedReceiver<super::events::PanePermissionAnswer>,
        >,
        stop_signal: Arc<AtomicBool>,
        chunk_tx: tokio::sync::mpsc::UnboundedSender<SubagentEvent>,
    ) -> TurnOutcome {
        self.run_turn_inner(
            prompt,
            TurnMode::Require(Box::new(select_mode)),
            permission_rx,
            stop_signal,
            chunk_tx,
        )
        .await
    }

    async fn run_turn_inner(
        &self,
        prompt: LivePrompt,
        mode: TurnMode,
        permission_rx: Option<
            tokio::sync::mpsc::UnboundedReceiver<super::events::PanePermissionAnswer>,
        >,
        stop_signal: Arc<AtomicBool>,
        chunk_tx: tokio::sync::mpsc::UnboundedSender<SubagentEvent>,
    ) -> TurnOutcome {
        let (reply, answer) = tokio::sync::oneshot::channel();
        let request = TurnRequest {
            prompt,
            mode,
            permission_rx,
            stop_signal,
            chunk_tx,
            reply,
        };
        match &self.backend {
            SessionBackend::Acp(tx) => {
                if tx.send(HostCommand::Turn(Box::new(request))).is_err() {
                    return self.closed_outcome();
                }
                answer.await.unwrap_or_else(|_| self.closed_outcome())
            }
            SessionBackend::OpenCode(session) => {
                // The request box exists only to travel through the ACP
                // command channel; the native path calls the session
                // directly with its inputs.
                let TurnRequest {
                    prompt,
                    mode,
                    permission_rx,
                    stop_signal,
                    chunk_tx,
                    reply,
                } = request;
                drop(reply);
                let mode = match mode {
                    TurnMode::Fixed(mode) => mode,
                    mode => {
                        match session.modes(&stop_signal).await.and_then(|modes| {
                            if stop_signal.load(Ordering::Relaxed) {
                                Ok(None)
                            } else {
                                mode.resolve(modes.as_deref().unwrap_or_default())
                            }
                        }) {
                            Ok(mode) => mode,
                            Err(error) => return failed_outcome(error),
                        }
                    }
                };
                session
                    .run_turn(
                        prompt,
                        mode.as_deref(),
                        permission_rx,
                        stop_signal,
                        chunk_tx,
                    )
                    .await
            }
        }
    }

    /// The outcome for a turn the supervisor never answered: the recorded
    /// reason for the close when there is one (G9/G22), the generic closed
    /// message otherwise (an intentional shutdown).
    fn closed_outcome(&self) -> TurnOutcome {
        let recorded = self
            .closed_reason
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        recorded.map_or_else(TurnOutcome::closed, failed_outcome)
    }
}

/// Record why the supervisor is closing. The FIRST reason wins: it is the
/// specific one (a refused workspace, a failed `initialize`, the error that
/// killed the turn), while whatever ends the connection afterwards is usually
/// a consequence of it.
fn closing_reason(slot: &Mutex<Option<String>>, error: &str) {
    let mut slot = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_none() {
        *slot = Some(error.to_string());
    }
}

/// Open a persistent ACP session for one pane.
///
/// The supervisor thread performs the handshake and the session open (resume
/// when `resume` names a stored id, falling back to `session/new`), then waits
/// for turns. `resume` is only consulted on this open: a live handle keeps its
/// session until a named rebuild reason closes it.
///
/// # Errors
///
/// Returns an error when the agent is unknown, its launcher cannot be built,
/// or the supervisor thread cannot be spawned. Handshake and workspace
/// failures surface as a failed first [`TurnOutcome`] carrying the harness's
/// own error instead (the pane is already running by then).
pub fn open_session(
    agent: &str,
    resume: Option<String>,
    cwd: PathBuf,
) -> Result<SessionHandle, String> {
    open_session_with_mcp(agent, resume, cwd, Vec::new())
}

/// Open a persistent session with client-provided MCP servers. The same
/// servers are offered when opening, loading, or resuming the session.
/// The selected transport registers the tools before prompting the session.
pub fn open_session_with_mcp(
    agent: &str,
    resume: Option<String>,
    cwd: PathBuf,
    mcp_servers: Vec<McpServer>,
) -> Result<SessionHandle, String> {
    if super::opencode::is_native(agent) {
        return super::opencode::open_session_with_mcp(agent, resume, cwd, mcp_servers);
    }
    open_acp_session(agent, resume, cwd, mcp_servers)
}

/// Open ACP explicitly even when the agent also has a native server.
pub fn open_acp_session(
    agent: &str,
    resume: Option<String>,
    cwd: PathBuf,
    mcp_servers: Vec<McpServer>,
) -> Result<SessionHandle, String> {
    validate_agent(agent)?;
    let entry = find_agent(agent).ok_or_else(|| format!("unknown agent '{agent}'"))?;
    let cwd = prepare_session_cwd(&cwd, CwdStrictness::Strict);
    let launcher = agent_launcher(&entry)?.with_debug(|line, direction| {
        if matches!(direction, LineDirection::Stderr) {
            log::debug!("subagent ACP stderr: {line}");
        }
    });
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let shutdown = Arc::new(AtomicBool::new(false));
    let closed_reason = Arc::new(Mutex::new(None));
    let handle = SessionHandle {
        backend: SessionBackend::Acp(tx),
        cwd: cwd.clone(),
        shutdown: shutdown.clone(),
        closed_reason: closed_reason.clone(),
    };
    let options = SessionOptions {
        resume,
        cwd,
        mcp_servers,
    };
    std::thread::Builder::new()
        .name(format!("acp-session-{agent}"))
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    log::error!("failed to build ACP session runtime: {error}");
                    closing_reason(
                        &closed_reason,
                        &format!("failed to build ACP session runtime: {error}"),
                    );
                    return;
                }
            };
            runtime.block_on(run_host_session(
                launcher,
                entry,
                options,
                rx,
                shutdown,
                closed_reason,
            ));
        })
        .map_err(|error| format!("failed to spawn ACP session thread: {error}"))?;
    Ok(handle)
}

/// Open a session over a caller-provided transport (tests only): the same
/// supervisor the pane uses, driven by an in-memory ACP fixture instead of a
/// subprocess.
#[cfg(test)]
pub(crate) fn open_session_with_transport<T>(
    transport: T,
    agent: &str,
    resume: Option<String>,
    cwd: PathBuf,
) -> SessionHandle
where
    T: agent_client_protocol::ConnectTo<agent_client_protocol::Client> + Send + 'static,
{
    open_session_with_transport_and_mcp(transport, agent, resume, cwd, Vec::new())
}

#[cfg(test)]
pub(crate) fn open_session_with_transport_and_mcp<T>(
    transport: T,
    agent: &str,
    resume: Option<String>,
    cwd: PathBuf,
    mcp_servers: Vec<McpServer>,
) -> SessionHandle
where
    T: agent_client_protocol::ConnectTo<agent_client_protocol::Client> + Send + 'static,
{
    let entry = find_agent(agent).expect("a registered agent");
    let cwd = prepare_session_cwd(&cwd, CwdStrictness::Strict);
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let shutdown = Arc::new(AtomicBool::new(false));
    let closed_reason = Arc::new(Mutex::new(None));
    let handle = SessionHandle {
        backend: SessionBackend::Acp(tx),
        cwd: cwd.clone(),
        shutdown: shutdown.clone(),
        closed_reason: closed_reason.clone(),
    };
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test ACP runtime");
        runtime.block_on(run_host_session(
            transport,
            entry,
            SessionOptions {
                resume,
                cwd,
                mcp_servers,
            },
            rx,
            shutdown,
            closed_reason,
        ));
    });
    handle
}

struct SessionOptions {
    resume: Option<String>,
    cwd: PathBuf,
    mcp_servers: Vec<McpServer>,
}

/// The supervisor loop: one connection, one session, many turns.
#[allow(clippy::unwrap_used)]
async fn run_host_session<T>(
    transport: T,
    entry: Agent,
    options: SessionOptions,
    mut cmd_rx: tokio::sync::mpsc::UnboundedReceiver<HostCommand>,
    shutdown: Arc<AtomicBool>,
    closed_reason: Arc<Mutex<Option<String>>>,
) where
    T: agent_client_protocol::ConnectTo<agent_client_protocol::Client> + 'static,
{
    let SessionOptions {
        resume,
        cwd,
        mcp_servers,
    } = options;
    // G22: a missing workspace fails loudly. It cannot fail at `open_session`
    // time (the pin lives in this thread), so record the reason for the first
    // turn instead of leaving it to the generic "session closed" message.
    #[cfg(unix)]
    let read_root = match super::sandbox::PinnedRoot::acquire(&cwd) {
        Ok(root) => root,
        Err(error) => {
            log::error!("ACP session workspace unavailable: {error}");
            closing_reason(&closed_reason, &error.to_string());
            return;
        }
    };
    #[cfg(unix)]
    let write_root = match super::sandbox::PinnedRoot::acquire(&cwd) {
        Ok(root) => root,
        Err(error) => {
            log::error!("ACP session workspace unavailable: {error}");
            closing_reason(&closed_reason, &error.to_string());
            return;
        }
    };
    #[cfg(not(unix))]
    let read_root = cwd.clone();
    #[cfg(not(unix))]
    let write_root = cwd.clone();

    let shared = Arc::new(HostShared {
        // No turn has declared its mode yet: a request arriving in the open
        // window is answered `Cancelled` (N6) instead of being auto-approved
        // for a pane whose mode is still unknown. The first turn sets this
        // from its own permission channel.
        interactive: AtomicBool::new(true),
        shutdown: shutdown.clone(),
        ..HostShared::default()
    });
    // The session-open replay window: content streamed while `session/load`
    // reconstructs the history is not this turn's work.
    let load_window = Arc::new(AtomicBool::new(false));

    let notify_shared = shared.clone();
    let notify_load_window = load_window.clone();
    let permission_shared = shared.clone();

    let result = Client
        .builder()
        .name("morpheus")
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                let Some(event) = SubagentEvent::from_session_update(notification.update) else {
                    log::debug!("sub-agent session update without a display mapping");
                    return Ok(());
                };
                let sink = notify_shared
                    .sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let Some(sink) = sink.as_ref() else {
                    // Outside a turn: content is dropped (the next turn must
                    // not inherit it, N5); chrome is kept for the next turn
                    // because it describes the SESSION, not the turn.
                    if is_chrome(&event) {
                        let mut pending = notify_shared
                            .pending_chrome
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        pending.retain(|cached| {
                            std::mem::discriminant(cached) != std::mem::discriminant(&event)
                        });
                        pending.push(event);
                    }
                    return Ok(());
                };
                if event.is_content() && notify_load_window.load(Ordering::Relaxed) {
                    log::debug!("sub-agent session/load replay chunk dropped from the live turn");
                    return Ok(());
                }
                sink.accumulated.lock().unwrap().observe(&event);
                let _ = sink.chunk_tx.send(event);
                Ok(())
            },
            on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, connection| {
                // Auto-approve when the pane has no interactive channel (Yolo,
                // manager) - the same preference order as the per-turn path.
                let interactive = permission_shared.interactive.load(Ordering::Relaxed);
                if !interactive {
                    let active = permission_shared.permission.lock().unwrap_or_else(|e| e.into_inner())
                        .as_ref().filter(|slot| slot.session_id == request.session_id)
                        .map(|slot| (slot.identity.clone(), slot.stop_signal.clone()));
                    let Some((identity, stop)) = active else {
                        return responder.respond(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
                    };
                    if permission_stopped(&stop, Some(&permission_shared.shutdown)) {
                        return responder.respond(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
                    }
                    let selected = request
                        .options
                        .iter()
                        .find(|option| option.kind == PermissionOptionKind::AllowAlways)
                        .or_else(|| {
                            request
                                .options
                                .iter()
                                .find(|option| option.kind == PermissionOptionKind::AllowOnce)
                        })
                        .or_else(|| request.options.first());
                    return match selected {
                        Some(option) => {
                            let still_current = permission_shared.permission.lock().unwrap_or_else(|e| e.into_inner())
                                .as_ref().is_some_and(|slot| Arc::ptr_eq(&slot.identity, &identity));
                            if !still_current || permission_stopped(&stop, Some(&permission_shared.shutdown)) {
                                return responder.respond(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
                            }
                            log::debug!(
                                "sub-agent permission auto-approved: option '{}' (kind {:?}) for tool call {}",
                                option.option_id.0,
                                option.kind,
                                request.tool_call.tool_call_id.0
                            );
                            responder.respond(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Selected(
                                    SelectedPermissionOutcome::new(option.option_id.clone()),
                                ),
                            ))
                        }
                        None => responder.respond(RequestPermissionResponse::new(
                            RequestPermissionOutcome::Cancelled,
                        )),
                    };
                }

                let fields = &request.tool_call.fields;
                let permission_event = SubagentEvent::PermissionRequest {
                    call_id: request.tool_call.tool_call_id.0.to_string(),
                    title: fields.title.clone().unwrap_or_else(|| {
                        "tool call awaiting permission".to_string()
                    }),
                    kind: fields
                        .kind
                        .map(super::events::ToolKind::from_acp)
                        .unwrap_or(super::events::ToolKind::Unknown),
                    raw_input: fields.raw_input.clone(),
                    options: request
                        .options
                        .iter()
                        .map(|option| super::events::AgentPermissionOption {
                            id: option.option_id.0.to_string(),
                            name: option.name.clone(),
                            kind: match option.kind {
                                PermissionOptionKind::AllowOnce => "allow_once".to_string(),
                                PermissionOptionKind::AllowAlways => "allow_always".to_string(),
                                PermissionOptionKind::RejectOnce => "reject_once".to_string(),
                                PermissionOptionKind::RejectAlways => "reject_always".to_string(),
                                _ => "other".to_string(),
                            },
                        })
                        .collect(),
                };

                // Take this turn's channel out for ONE answer and put it back
                // afterwards; a later request of the same turn reuses it.
                let request_channel = permission_shared.permission.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_mut()
                    .and_then(|slot| {
                        if slot.session_id != request.session_id || permission_stopped(&slot.stop_signal, Some(&permission_shared.shutdown)) {
                            return None;
                        }
                        let receiver = slot.rx.take()?;
                        // A late answer cannot be correlated across an auth retry.
                        slot.published = true;
                        Some((receiver, slot.stop_signal.clone(), slot.chunk_tx.clone(), slot.identity.clone()))
                    });
                // Only the request that owns the receiver may be displayed.
                // Concurrent or late requests must never replace its prompt.
                let Some((mut receiver, stop_signal, chunk_tx, identity)) = request_channel else {
                    return responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Cancelled,
                    ));
                };
                // Publish the owned request under the dispatch ordering
                // barrier before another request can try to take its receiver.
                let _ = chunk_tx.send(permission_event);
                let permission_shared = permission_shared.clone();
                connection.spawn(async move {
                    let answer = receiver.recv();
                    let cancellation_shared = permission_shared.clone();
                    let cancel_stop = stop_signal.clone();
                    let cancel_identity = identity.clone();
                    let stop_wait = async move {
                        loop {
                            let current = cancellation_shared.permission.lock().unwrap_or_else(|e| e.into_inner())
                                .as_ref().is_some_and(|slot| Arc::ptr_eq(&slot.identity, &cancel_identity));
                            if !current || permission_stopped(&cancel_stop, Some(&cancellation_shared.shutdown)) { break; }
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    };
                    let picked = tokio::select! {
                        biased;
                        () = stop_wait => None,
                        answer = answer => answer,
                    };
                    let picked = {
                        let mut slot = permission_shared.permission.lock().unwrap_or_else(|e| e.into_inner());
                        let still_current = slot.as_ref().is_some_and(|slot| Arc::ptr_eq(&slot.identity, &identity));
                        restore_permission_receiver(slot.as_mut(), &identity, receiver);
                        if still_current {
                            permission_after_stop(picked, &stop_signal, Some(&permission_shared.shutdown))
                        } else {
                            None
                        }
                    };
                    match picked {
                        Some(super::events::PanePermissionAnswer::Selected(option_id)) => {
                            log::debug!(
                                "sub-agent permission granted by user: option '{option_id}' for tool call {}",
                                request.tool_call.tool_call_id.0
                            );
                            responder.respond(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                                    agent_client_protocol::schema::v1::PermissionOptionId::new(
                                        option_id,
                                    ),
                                )),
                            ))
                        }
                        answer => {
                            log::debug!(
                                "sub-agent permission cancelled ({answer:?}): tool call {}",
                                request.tool_call.tool_call_id.0
                            );
                            responder.respond(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Cancelled,
                            ))
                        }
                    }

                })?;
                Ok(())
            },
            on_receive_request!(),
        )
        .on_receive_request(
            async move |request: ReadTextFileRequest, responder, _connection| {
                let content = serve_read(
                    &read_root,
                    &request.path,
                    request.line,
                    request.limit,
                )?;
                responder.respond(ReadTextFileResponse::new(content))
            },
            on_receive_request!(),
        )
        .on_receive_request(
            async move |request: WriteTextFileRequest, responder, _connection| {
                serve_write(&write_root, &request.path, &request.content)?;
                responder.respond(WriteTextFileResponse::new())
            },
            on_receive_request!(),
        )
        // NOT `async move`: the command receiver must outlive the handler (see
        // the failure drain after `connect_with`), so a turn queued behind a
        // failed open can be answered with the REAL reason (G9/G22).
        .connect_with(transport, async |connection: ConnectionTo<AcpRole>| {
            let capabilities = ClientCapabilities::new().fs(FileSystemCapabilities::new()
                .read_text_file(true)
                .write_text_file(true));
            let init = connection
                .send_request(
                    InitializeRequest::new(ProtocolVersion::V1)
                        .client_capabilities(capabilities),
                )
                .block_task()
                .await
                .map_err(|e| acp_error(format!("ACP initialize failed: {e}")))?;

            // OPEN: resume-or-new (replay suppressed). Lazy auth on rejection.
            let opened = {
                load_window.store(true, Ordering::Relaxed);
                let support = session_resume_support(&init.agent_capabilities);
                match handshake_step(
                    "session open",
                    open_or_resume_session(&connection, resume.clone(), &cwd, support, &mcp_servers),
                )
                .await
                {
                    Ok(open) => open,
                    Err(auth_error) if auth_error.code == ErrorCode::AuthRequired => {
                        authenticate_on_auth_required(
                            &connection,
                            &init.auth_methods,
                            &auth_error,
                        )
                        .await?;
                        handshake_step(
                            "session open",
                            open_or_resume_session(&connection, resume, &cwd, support, &mcp_servers),
                        )
                        .await?
                    }
                    Err(auth_error) => return Err(auth_error),
                }
            };
            load_window.store(false, Ordering::Relaxed);
            let session_id = opened.session_id.clone();
            let open_modes = opened.modes.clone();
            // The options the session opened with. Each successful set answers
            // with the harness's new full set, which replaces this - a live
            // session outlives the session-open snapshot (N19).
            let mut config_options = opened.config_options.clone();
            log::debug!(
                "ACP pane session open: {} (cwd {})",
                session_id.0,
                cwd.display()
            );

            // The connection's applied state, so picks/mode are only re-sent
            // when the user actually changed them (N19).
            let mut applied_picks: Option<Vec<(String, String)>> = None;
            let mut applied_mode = open_modes.as_ref().map(|(current, _)| current.clone());

            loop {
                let Some(command) = cmd_rx.recv().await else {
                    break;
                };
                let request = match command {
                    HostCommand::Shutdown => break,
                    HostCommand::Turn(request) => *request,
                };
                if shared.shutdown.load(Ordering::Relaxed) {
                    let _ = request.reply.send(TurnOutcome::closed());
                    break;
                }
                let TurnRequest {
                    prompt,
                    mode,
                    permission_rx,
                    stop_signal,
                    chunk_tx,
                    reply,
                } = request;
                let LivePrompt { text: input, images, picks, expected_session, .. } = prompt;
                if let Some(outcome) = replaced_context(expected_session.as_deref(), &session_id.0) {
                    let _ = reply.send(outcome);
                    continue;
                }

                // Effective picks: the caller's order, plus the registry
                // default model when nobody picked one (same contract as
                // `acp::call`).
                let mut effective = picks;
                if !entry.model.is_empty()
                    && !effective.iter().any(|(id, _)| id == "model")
                {
                    effective.push(("model".to_string(), entry.model.to_string()));
                }
                if applied_picks.as_ref() != Some(&effective) {
                    let result = handshake_step(
                        "config picks",
                        apply_session_picks(
                            &connection,
                            &session_id,
                            config_options.as_deref(),
                            &effective,
                        ),
                    )
                    .await;
                    match result {
                        Ok(updated) => {
                            applied_picks = Some(effective.clone());
                            if let Some(updated) = updated {
                                config_options = Some(updated);
                            }
                        }
                        Err(auth_error) if auth_error.code == ErrorCode::AuthRequired => {
                            authenticate_on_auth_required(
                                &connection,
                                &init.auth_methods,
                                &auth_error,
                            )
                            .await?;
                            match handshake_step(
                                "config picks",
                                apply_session_picks(
                                    &connection,
                                    &session_id,
                                    config_options.as_deref(),
                                    &effective,
                                ),
                            )
                            .await
                            {
                                Ok(updated) => {
                                    applied_picks = Some(effective.clone());
                                    if let Some(updated) = updated {
                                        config_options = Some(updated);
                                    }
                                }
                                Err(error) => {
                                    let _ = reply.send(failed_outcome(error.to_string()));
                                    continue;
                                }
                            }
                        }
                        Err(error) => {
                            let _ = reply.send(failed_outcome(error.to_string()));
                            continue;
                        }
                    }
                }
                let require_mode = matches!(&mode, TurnMode::Require(_));
                let mode = match mode.resolve(open_modes.as_ref().map(|(_, modes)| modes.as_slice()).unwrap_or_default()) {
                    Ok(mode) => mode,
                    Err(error) => {
                        let _ = reply.send(failed_outcome(error));
                        continue;
                    }
                };
                if let Some(mode_id) = mode.as_deref()
                    && open_modes
                        .as_ref()
                        .is_some_and(|(_, modes)| modes.iter().any(|m| m.id == mode_id))
                    && (require_mode || applied_mode.as_deref() != Some(mode_id))
                {
                    let result = handshake_step(
                        "mode bind",
                        apply_session_mode(&connection, &session_id, Some(mode_id)),
                    )
                    .await;
                    match result {
                        Ok(()) => applied_mode = Some(mode_id.to_string()),
                        Err(auth_error) if auth_error.code == ErrorCode::AuthRequired => {
                            authenticate_on_auth_required(
                                &connection,
                                &init.auth_methods,
                                &auth_error,
                            )
                            .await?;
                            if let Err(error) = handshake_step(
                                "mode bind",
                                apply_session_mode(&connection, &session_id, Some(mode_id)),
                            )
                            .await
                            {
                                let _ = reply.send(failed_outcome(error.to_string()));
                                continue;
                            }
                            applied_mode = Some(mode_id.to_string());
                        }
                        Err(error) => {
                            let _ = reply.send(failed_outcome(error.to_string()));
                            continue;
                        }
                    }
                }

                if stop_signal.load(Ordering::Relaxed) {
                    let _ = reply.send(TurnOutcome {
                        output: String::new(),
                        stop_reason: "cancelled".into(),
                        session_id: Some(session_id.0.to_string()),
                        failed: false,
                    });
                    continue;
                }

                // The badge and the mode list are pane chrome, emitted before
                // the prompt like the per-turn path (the harness may have
                // updated its config options since the session opened).
                let preferred_model = effective
                    .iter()
                    .find(|(id, _)| id == "model")
                    .map(|(_, value)| value.as_str())
                    .unwrap_or("");
                let _ = chunk_tx
                    .send(session_model_info(config_options.as_deref(), preferred_model));
                if let Some(options) = &config_options {
                    let _ = chunk_tx.send(SubagentEvent::ConfigOptions {
                        options: options.iter().map(super::events::mirror_config_option).collect(),
                    });
                }
                let _ = chunk_tx.send(SubagentEvent::Modes {
                    modes: open_modes
                        .as_ref()
                        .map(|(_, modes)| modes.clone())
                        .unwrap_or_default(),
                    current: open_modes
                        .as_ref()
                        .map(|(current, _)| current.clone())
                        .unwrap_or_default(),
                });
                // Chrome the harness published while the session was opening
                // (no live turn to carry it) goes out with this turn.
                let pending: Vec<SubagentEvent> = {
                    let mut pending = shared
                        .pending_chrome
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    pending.drain(..).collect()
                };
                for event in pending {
                    let _ = chunk_tx.send(event);
                }

                let accumulated = Arc::new(Mutex::new(super::closure::TurnClosure::default()));
                shared
                    .interactive
                    .store(permission_rx.is_some(), Ordering::Relaxed);
                {
                    let mut sink = shared
                        .sink
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    *sink = Some(TurnSink {
                        chunk_tx: chunk_tx.clone(),
                        accumulated: accumulated.clone(),
                    });
                }
                {
                    let mut slot = shared
                        .permission
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    *slot = Some(PermissionSlot {
                        identity: Arc::new(()),
                        session_id: session_id.clone(),
                        published: false,
                        rx: permission_rx,
                        stop_signal: stop_signal.clone(),
                        chunk_tx: chunk_tx.clone(),
                    });
                }

                let blocks = prompt_blocks(&input, &images);
                let prompt_request = connection
                    .send_request(PromptRequest::new(session_id.clone(), blocks))
                    .block_task();
                tokio::pin!(prompt_request);
                let cancel_stop = stop_signal.clone();
                let cancel_shutdown = shared.shutdown.clone();
                let stop_wait = async move {
                    while !cancel_stop.load(Ordering::Relaxed)
                        && !cancel_shutdown.load(Ordering::Relaxed)
                    {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                };
                let prompt = tokio::select! {
                    prompt = &mut prompt_request => prompt,
                    () = stop_wait => {
                        log::debug!("ACP pane turn cancelled by stop signal");
                        if let Err(error) = connection.send_notification(CancelNotification::new(
                            session_id.clone(),
                        )) {
                            log::warn!("sub-agent ACP cancel notification failed: {error}");
                        }
                        // The protocol asks the agent for its own stop reason,
                        // but a harness may ignore `session/cancel`. Past the
                        // grace, the session is unusable: the turn fails (the
                        // caller drops the handle) and the supervisor closes
                        // the process instead of waiting forever.
                        match tokio::time::timeout(CANCEL_GRACE, &mut prompt_request).await {
                            Ok(response) => response,
                            Err(_) => {
                                log::warn!(
                                    "ACP pane harness did not answer session/cancel within {CANCEL_GRACE:?}; closing the session"
                                );
                                Err(acp_error(
                                    "the ACP harness did not answer session/cancel; the session was closed",
                                ))
                            }
                        }
                    }
                };
                // Close the permission window as soon as this prompt ends,
                // including while lazy authentication is in progress.
                let permission_slot = shared.permission.lock().unwrap_or_else(|e| e.into_inner()).take();
                let permission_published = permission_slot.as_ref().is_some_and(|slot| slot.published);
                let prompt = prompt
                    .map_err(|e| wrap_acp_failure("ACP session/prompt failed", e));
                // The lazy-auth retry for the PROMPT is not raced against the
                // stop signal (same as the per-turn path): an `auth_required`
                // rejection precedes any model work.
                let prompt = match prompt {
                    Ok(prompt) => Ok(prompt),
                    // A published permission may still get a late answer;
                    // the pane channel has no request ID to bind it to a retry.
                    Err(auth_error) if auth_error.code == ErrorCode::AuthRequired && !permission_published => {
                        authenticate_on_auth_required(
                            &connection,
                            &init.auth_methods,
                            &auth_error,
                        )
                        .await?;
                        if let Some(mut slot) = permission_slot {
                            // The retry is a new permission window even though
                            // ACP keeps the same session ID.
                            slot.identity = Arc::new(());
                            *shared.permission.lock().unwrap_or_else(|e| e.into_inner()) = Some(slot);
                        }
                        connection
                            .send_request(PromptRequest::new(
                                session_id.clone(),
                                prompt_blocks(&input, &images),
                            ))
                            .block_task()
                            .await
                            .map_err(|e| wrap_acp_failure("ACP session/prompt failed", e))
                    }
                    Err(auth_error) => Err(auth_error),
                };

                // Close the turn's routing before reporting: whatever arrives
                // from here belongs to no live turn. `interactive` is the
                // PANE's mode, not the turn's, so it survives the turn end: a
                // request that arrives now sees "interactive, no channel" and
                // is answered `Cancelled` (N6) instead of falling into the
                // auto-approve path reserved for Yolo/manager panes (G18).
                {
                    *shared
                        .sink
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                    *shared
                        .permission
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                }
                let output = accumulated.lock().unwrap().output();
                match prompt {
                    Ok(prompt) => {
                        let _ = reply.send(TurnOutcome {
                            output,
                            stop_reason: stop_reason_str(prompt.stop_reason),
                            session_id: Some(session_id.0.to_string()),
                            failed: false,
                        });
                    }
                    Err(error) => {
                        let output = if output.is_empty() {
                            error.to_string()
                        } else {
                            log::warn!("ACP pane turn failed: {error}");
                            output
                        };
                        let _ = reply.send(TurnOutcome {
                            output,
                            stop_reason: "error".to_string(),
                            session_id: None,
                            failed: true,
                        });
                        // A protocol-level failure: the pane drops the handle
                        // and the next dispatch opens a fresh session (the
                        // closed rebuild list). Remember WHY, so a turn that
                        // was already queued behind this one reports the
                        // cause instead of "closed before answering".
                        closing_reason(&closed_reason, &error.to_string());
                        break;
                    }
                }
            }
            Ok(())
        })
        .await;

    if let Err(error) = &result {
        log::warn!("ACP pane session ended: {error}");
        closing_reason(&closed_reason, &error.to_string());
        // Answer whatever is still queued with the real reason: a request that
        // arrived after the fatal failure would otherwise be dropped with the
        // reply channel and surface as "closed before answering" (G9/G22).
        // Later sends fail against the recorded reason instead.
        while let Ok(command) = cmd_rx.try_recv() {
            if let HostCommand::Turn(request) = command {
                let _ = request.reply.send(failed_outcome(error.to_string()));
            }
        }
    }
}

pub(crate) fn failed_outcome(error: String) -> TurnOutcome {
    TurnOutcome {
        output: error,
        stop_reason: "error".to_string(),
        session_id: None,
        failed: true,
    }
}

pub(crate) fn replaced_context(expected: Option<&str>, opened: &str) -> Option<TurnOutcome> {
    expected
        .is_some_and(|id| !id.is_empty() && id != opened)
        .then(|| TurnOutcome {
            output: "The previous harness context could not be resumed. A fresh context is ready. Resend the prompt to continue.".into(),
            stop_reason: "error".into(),
            session_id: Some(opened.to_owned()),
            failed: true,
        })
}

/// Rehydrate one stored ACP session: reconnect, `session/load` the stored
/// id and stream the agent's retained conversation history back as typed
/// [`SubagentEvent`]s - WITHOUT prompting.
///
/// This is the cold-restore path for a pane whose process died with the
/// app (`/agents` split reopened after a reboot): the session id is the
/// only thing persisted, so the transcript must come back FROM the agent.
/// The v1 `session/load` request replays the entire conversation through
/// `session/update` notifications (the same variants live turns stream -
/// user/agent/thought chunks, tool calls, plans) before responding, so the
/// mapped event stream reconstructs the visible timeline with no storage
/// on morpheus's side beyond the session id itself.
///
/// Unlike a live pane (which shows only agent narration - the user's
/// prompt echoes locally through the pane input), replay's
/// `user_message_chunk` updates ARE mapped, so the rehydrated timeline
/// shows both sides of the conversation.
///
/// # Errors
///
/// Returns an error when the agent is unsupported, the harness cannot be
/// launched, the handshake fails, or `session/load` fails (a stale id
/// after the harness lost its sessions). The caller degrades gracefully:
/// the pane rehydrates to its (empty) live state and the next prompt opens
/// a fresh session.
#[allow(clippy::unwrap_used)]
pub async fn replay(
    agent: &str,
    session_id: String,
    cwd: PathBuf,
    chunk_tx: tokio::sync::mpsc::UnboundedSender<SubagentEvent>,
) -> Result<(), String> {
    if super::opencode::is_native(agent) {
        return super::opencode::replay(agent, session_id, cwd, chunk_tx).await;
    }
    validate_agent(agent)?;
    let entry = find_agent(agent).ok_or_else(|| format!("unknown agent '{agent}'"))?;
    // Same harness-side validation as every other entry point - a replay
    // pass carries the pane's STORED cwd, which is exactly the path most
    // likely to have vanished (a worktree under the OS temp root cleaned
    // by the reboot between the turns). `prepare_session_cwd` resolves or
    // substitutes it so `session/load` is judged on the session id, not
    // rejected on the directory before the replay ever starts. LENIENT:
    // replay prompts nothing and serves no fs requests, so a home
    // substitution cannot widen any sandbox.
    let cwd = prepare_session_cwd(&cwd, CwdStrictness::Substitute);
    let launcher = agent_launcher(&entry)?.with_debug(|line, direction| {
        if matches!(direction, LineDirection::Stderr) {
            log::debug!("subagent ACP stderr: {line}");
        }
    });

    tokio::task::spawn_blocking(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("failed to build ACP runtime: {e}"))?
            .block_on(run_replay_session(launcher, session_id, cwd, chunk_tx))
    })
    .await
    .map_err(|e| format!("sub-agent task failed: {e}"))?
}

/// The rehydrate connection itself: initialize → authenticate (when
/// advertised) → `session/load` → replay notifications, then disconnect.
/// No `session/prompt` is ever sent - a rehydrate pass MUST NOT append to
/// the agent's history. Unlike [`open_or_resume_session`] there is NO
/// fallback: the stored id is the whole point of the call, and falling
/// back to `session/new` would silently replace "the transcript is gone"
/// with a fresh empty session (and a new id binding that loses the old
/// context on the next prompt too).
pub(crate) async fn run_replay_session<T>(
    transport: T,
    session_id: String,
    cwd: PathBuf,
    chunk_tx: tokio::sync::mpsc::UnboundedSender<SubagentEvent>,
) -> Result<(), String>
where
    T: agent_client_protocol::ConnectTo<agent_client_protocol::Client> + 'static,
{
    // The badge emission below runs OUTSIDE the notification closure that
    // moves `chunk_tx`: it gets its own sender clone.
    let model_tx = chunk_tx.clone();
    Client
        .builder()
        .name("morpheus")
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                // Replay arrives as ordinary `session/update` notifications
                // (the same variants a live turn streams), so the same
                // mapping reconstructs the timeline. Message chunks feed
                // NO closure here - a rehydrate pass returns no report.
                if let Some(event) = SubagentEvent::from_replay_update(notification.update) {
                    let _ = chunk_tx.send(event);
                }
                Ok(())
            },
            on_receive_notification!(),
        )
        .connect_with(transport, async move |connection: ConnectionTo<AcpRole>| {
            // No `fs` capabilities: nothing here serves file requests -
            // replay only ever sends notifications.
            let capabilities = ClientCapabilities::new();
            let init = connection
                .send_request(
                    InitializeRequest::new(ProtocolVersion::V1).client_capabilities(capabilities),
                )
                .block_task()
                .await
                .map_err(|e| acp_error(format!("ACP initialize failed: {e}")))?;

            // LAZY authentication, same contract as a live turn: the
            // stored id is loaded first, and `authenticate` runs only when
            // the load is rejected with `auth_required` (a proactive call
            // forces harnesses like `devin acp` into a fresh interactive
            // browser login on EVERY connection).
            let loaded = connection
                .send_request(LoadSessionRequest::new(
                    SessionId::new(session_id.clone()),
                    cwd.clone(),
                ))
                .block_task()
                .await
                .map_err(|e| wrap_acp_failure("ACP session/load failed", e));
            let loaded = match loaded {
                Ok(loaded) => loaded,
                Err(auth_error) if auth_error.code == ErrorCode::AuthRequired => {
                    authenticate_on_auth_required(&connection, &init.auth_methods, &auth_error)
                        .await?;
                    connection
                        .send_request(LoadSessionRequest::new(SessionId::new(session_id), cwd))
                        .block_task()
                        .await
                        .map_err(|e| wrap_acp_failure("ACP session/load failed", e))?
                }
                Err(auth_error) => return Err(auth_error),
            };
            // The replayed pane's badge: same triple as a live turn (the
            // load response carries the session's config options), so a
            // rebooted pane shows its model without needing a new turn.
            let loaded: LoadSessionResponse = loaded;
            let _ = model_tx.send(session_model_info(loaded.config_options.as_deref(), ""));
            Ok(())
        })
        .await
        .map_err(|e| format!("ACP connection failed: {e}"))
}

/// Shared collector for the on-demand snapshot probes: one probe stores the
/// commands and config options the harness publishes during the handshake /
/// resume window, so the awaiting side can poll both slots.
#[derive(Default)]
struct SnapshotCollector {
    commands: Option<Vec<super::events::AgentCommand>>,
    config_options: Option<Vec<super::events::AgentConfigOption>>,
    /// `(current mode id, the full mode list)`. Does NOT gate the probe's
    /// completion - modes are optional protocol state (gemini advertises
    /// none), so an absent slot must not hold the probe open.
    modes: Option<(String, Vec<super::events::AgentSessionMode>)>,
}

/// Whether the collector already holds BOTH probe results.
fn snapshot_complete(collector: &SnapshotCollector) -> bool {
    collector.commands.is_some() && collector.config_options.is_some()
}

/// Poll the collector every 50 ms until BOTH probe slots are filled or the
/// deadline passes. Harnesses publish `available_commands_update` at
/// different moments (right after the handshake, during `session/load`
/// replay, or lazily); the deadline bounds the wait without starving the
/// ones that need the full window.
async fn wait_for_snapshot(
    collector: &Mutex<SnapshotCollector>,
    timeout: Duration,
) -> (
    Vec<super::events::AgentCommand>,
    Vec<super::events::AgentConfigOption>,
    Vec<super::events::AgentSessionMode>,
    String,
) {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        {
            let collected = collector.lock().unwrap_or_else(|e| e.into_inner());
            if snapshot_complete(&collected) {
                return snapshot_parts(&collected);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let collected = collector.lock().unwrap_or_else(|e| e.into_inner());
    snapshot_parts(&collected)
}

/// The collector's snapshot as plain parts (modes default empty).
fn snapshot_parts(
    collected: &SnapshotCollector,
) -> (
    Vec<super::events::AgentCommand>,
    Vec<super::events::AgentConfigOption>,
    Vec<super::events::AgentSessionMode>,
    String,
) {
    let (current, modes) = collected
        .modes
        .clone()
        .unwrap_or_else(|| (String::new(), Vec::new()));
    (
        collected.commands.clone().unwrap_or_default(),
        collected.config_options.clone().unwrap_or_default(),
        modes,
        current,
    )
}

/// The result of an on-demand ACP probe: what the harness advertises for
/// its session without any prompt being sent.
#[derive(Debug, Clone, Default)]
pub struct SessionSnapshot {
    /// The harness's slash commands (its OWN spellings).
    pub commands: Vec<super::events::AgentCommand>,
    /// The session's config options (model, provider, thought level, …).
    pub config_options: Vec<super::events::AgentConfigOption>,
    /// Every mode the agent can operate in (empty when it advertises none).
    pub modes: Vec<super::events::AgentSessionMode>,
    /// The id of the mode the session starts in (empty without modes).
    pub current_mode: String,
}

/// Probe an agent's session ON DEMAND: connect, `session/load`/`resume`
/// (falling back to `session/new` like every resume path), and collect the
/// `available_commands_update` / `config_option_update` notifications the
/// harness publishes around the handshake. NO prompt is ever sent - the
/// probe only reads what the harness advertises. Returns whatever arrived
/// within the window (either slot may stay empty when the harness publishes
/// lazily); the caller decides how to degrade.
///
/// Used by the `/agents` slash-menu plumbing when a pane is focused with no
/// cached command list (see the app's snapshot dispatch).
///
/// # Errors
///
/// Returns an error when the agent is unsupported or the ACP handshake
/// fails outright (the process cannot even be launched). A resume failure
/// is NOT an error - the fallback session/new still probes.
#[allow(clippy::unwrap_used)]
pub async fn session_snapshot(
    agent: &str,
    session_id: Option<String>,
    cwd: PathBuf,
) -> Result<SessionSnapshot, String> {
    if super::opencode::is_native(agent) {
        return super::opencode::snapshot(agent, session_id, cwd).await;
    }
    session_snapshot_acp(agent, session_id, cwd).await
}

/// The ACP-only half of [`session_snapshot`]: probe the ACP server even for
/// an agent that also has a native transport. The primary harness picks the
/// transport explicitly, so an OpenCode ACP selection must not be routed to
/// the native snapshot path.
///
/// # Errors
///
/// Returns an error when the agent is unsupported or the ACP handshake
/// fails outright (the process cannot even be launched). A resume failure
/// is NOT an error - the fallback session/new still probes.
#[allow(clippy::unwrap_used)]
pub async fn session_snapshot_acp(
    agent: &str,
    session_id: Option<String>,
    cwd: PathBuf,
) -> Result<SessionSnapshot, String> {
    validate_agent(agent)?;
    let entry = find_agent(agent).ok_or_else(|| format!("unknown agent '{agent}'"))?;
    // The harnesses validate `cwd` as an ABSOLUTE path to an EXISTING
    // directory (goose's `validate_absolute_cwd`). The stored pane cwd is
    // whatever the user's session carried - possibly relative, possibly a
    // worktree a reboot's temp cleaner deleted - so it is prepared here,
    // at the protocol boundary, instead of failing the resume on the wire
    // (see `prepare_session_cwd`). LENIENT for the same reason as the
    // replay pass: a probe prompts nothing and serves no fs requests.
    let cwd = prepare_session_cwd(&cwd, CwdStrictness::Substitute);
    let launcher = agent_launcher(&entry)?.with_debug(|line, direction| {
        if matches!(direction, LineDirection::Stderr) {
            log::debug!("subagent ACP stderr: {line}");
        }
    });

    tokio::task::spawn_blocking(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("failed to build ACP runtime: {e}"))?
            .block_on(run_snapshot_session(launcher, session_id, cwd))
    })
    .await
    .map_err(|e| format!("sub-agent task failed: {e}"))?
}

/// The snapshot connection itself: initialize → authenticate (when
/// advertised) → open-or-resume → collect the probe notifications for a
/// short window, then disconnect. The notification handler fills the shared
/// collector; the response payloads (`session/new`, `session/resume`)
/// fill the config-option slot synchronously.
async fn run_snapshot_session<T>(
    transport: T,
    session_id: Option<String>,
    cwd: PathBuf,
) -> Result<SessionSnapshot, String>
where
    T: agent_client_protocol::ConnectTo<agent_client_protocol::Client> + 'static,
{
    let collector = Arc::new(Mutex::new(SnapshotCollector::default()));
    let notify_collector = collector.clone();
    Client
        .builder()
        .name("morpheus")
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                // Both probe-relevant updates land in the collector; nothing
                // here touches a timeline (no prompt was ever sent).
                match notification.update {
                    schema::SessionUpdate::AvailableCommandsUpdate(update) => {
                        let commands = update
                            .available_commands
                            .into_iter()
                            .map(|cmd| super::events::AgentCommand {
                                name: cmd.name,
                                description: cmd.description,
                                input_hint: match cmd.input {
                                    Some(schema::AvailableCommandInput::Unstructured(input)) => {
                                        Some(input.hint)
                                    }
                                    _ => None,
                                },
                            })
                            .collect();
                        notify_collector
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .commands = Some(commands);
                    }
                    schema::SessionUpdate::ConfigOptionUpdate(update) => {
                        let options = update
                            .config_options
                            .iter()
                            .map(super::events::mirror_config_option)
                            .collect();
                        notify_collector
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .config_options = Some(options);
                    }
                    _ => {}
                }
                Ok(())
            },
            on_receive_notification!(),
        )
        .connect_with(transport, async move |connection: ConnectionTo<AcpRole>| {
            // No `fs` capabilities: the probe serves nothing.
            let capabilities = ClientCapabilities::new();
            let init = connection
                .send_request(
                    InitializeRequest::new(ProtocolVersion::V1).client_capabilities(capabilities),
                )
                .block_task()
                .await
                .map_err(|e| acp_error(format!("ACP initialize failed: {e}")))?;

            // Same auth contract as a turn: reuse the user's existing login.
            let mut auth_error = None;
            for method in &init.auth_methods {
                match connection
                    .send_request(AuthenticateRequest::new(method.id().clone()))
                    .block_task()
                    .await
                {
                    Ok(_) => {
                        auth_error = None;
                        break;
                    }
                    Err(e) => {
                        auth_error = Some(format!("ACP authenticate failed: {e}"));
                    }
                }
            }
            if let Some(e) = auth_error {
                return Err(acp_error(e));
            }

            // Resume-or-new (the shared fallback ladder). The returned
            // config options (when the response carries them) fill the
            // config slot without waiting for a notification.
            let support = session_resume_support(&init.agent_capabilities);
            let open = open_or_resume_session(&connection, session_id, &cwd, support, &[]).await?;
            if let Some(options) = open.config_options {
                collector
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .config_options = Some(
                    options
                        .iter()
                        .map(super::events::mirror_config_option)
                        .collect(),
                );
            }
            if let Some((current, modes)) = &open.modes {
                collector.lock().unwrap_or_else(|e| e.into_inner()).modes =
                    Some((current.clone(), modes.clone()));
            }

            // Collect window: give the harness time to publish its command
            // list around the handshake/resume.
            let (commands, config, modes, current_mode) =
                wait_for_snapshot(&collector, Duration::from_secs(3)).await;
            Ok(SessionSnapshot {
                commands,
                config_options: config,
                modes,
                current_mode,
            })
        })
        .await
        .map_err(|e| format!("ACP connection failed: {e}"))
}

/// Whether the agent harness supports resuming sessions, read from the
/// capabilities advertised at `initialize`. Both ACP mechanisms count:
/// `sessionCapabilities.resume` (`session/resume`) and the older top-level
/// `session/load` capability (`session/load`).
pub(crate) async fn probe_inventory(
    agent: &str,
) -> Result<crate::inventory::AgentInventory, String> {
    validate_agent(agent)?;
    let entry = find_agent(agent).ok_or_else(|| format!("unknown agent '{agent}'"))?;
    let launcher = agent_launcher(&entry)?;
    tokio::task::spawn_blocking(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?
            .block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(8),
                    Client.builder().name("morpheus").connect_with(
                        launcher,
                        async move |connection: ConnectionTo<AcpRole>| {
                            let init = connection
                                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                                .block_task()
                                .await
                                .map_err(|error| acp_error(error.to_string()))?;
                            let capabilities = init.agent_capabilities;
                            let inputs = [
                                (capabilities.prompt_capabilities.image, "image"),
                                (capabilities.prompt_capabilities.audio, "audio"),
                                (
                                    capabilities.prompt_capabilities.embedded_context,
                                    "embedded-context",
                                ),
                            ]
                            .into_iter()
                            .filter_map(|(supported, name)| supported.then_some(name))
                            .collect();
                            Ok(crate::inventory::AgentInventory {
                                inputs,
                                resume: Some(
                                    session_resume_support(&capabilities)
                                        != SessionResumeSupport::None,
                                ),
                                ..Default::default()
                            })
                        },
                    ),
                )
                .await
                .map_err(|_| "ACP capability probe timed out".to_string())?
                .map_err(|error| error.to_string())
            })
    })
    .await
    .map_err(|error| error.to_string())?
}

fn session_resume_support(capabilities: &AgentCapabilities) -> SessionResumeSupport {
    if capabilities.session_capabilities.resume.is_some() {
        SessionResumeSupport::Resume
    } else if capabilities.load_session {
        SessionResumeSupport::Load
    } else {
        SessionResumeSupport::None
    }
}

/// The ACP resume mechanism a harness advertises (Phase 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionResumeSupport {
    /// `session/resume` (`sessionCapabilities.resume`).
    Resume,
    /// The older top-level `session/load` capability.
    Load,
    /// No resume support - every call opens a fresh session.
    None,
}

/// Open (or resume) the session for one ACP prompt turn.
///
/// With `resume: Some(id)` and advertised support, the stored session id is
/// resumed (`session/resume`, falling back to the older `session/load`).
/// ANY failure on the resume path - no advertised capability, a stale id
/// after a harness restart, a transport error - silently falls back to a
/// fresh `session/new`: resume is a default, never a hard dependency.
///
/// Returns the session id to prompt against plus the config options the
/// session came back with (consumed by [`apply_session_picks`]; `None` for a
/// plain `session/new` response is carried through as-is).
///
/// # Errors
///
/// Only a failed `session/new` is fatal - the turn cannot proceed without
/// a session.
/// What the session came back with: the id, its config options and its
/// MODE state. `modes` mirrors the ACP `SessionModeState` the harness
/// carries in `session/new` / `session/resume` / `session/load` - the
/// current mode id plus every mode the agent can operate in. `None` when
/// the harness advertises no modes at all (gemini), so the client knows
/// mode binding is unavailable rather than merely empty.
pub(crate) struct SessionOpen {
    pub session_id: SessionId,
    pub config_options: Option<Vec<SessionConfigOption>>,
    /// `(current mode id, the full mode list)`; `None` when the harness
    /// advertises no modes at all.
    pub modes: Option<(String, Vec<super::events::AgentSessionMode>)>,
}

/// Mirror one ACP [`SessionModeState`] into the protocol-free tuple:
/// `(current mode id, the full mode list)`.
pub(crate) fn mirror_modes(
    state: &schema::SessionModeState,
) -> (String, Vec<super::events::AgentSessionMode>) {
    (
        state.current_mode_id.0.to_string(),
        state
            .available_modes
            .iter()
            .map(|m| super::events::AgentSessionMode {
                id: m.id.0.to_string(),
                name: m.name.clone(),
                description: m.description.clone(),
            })
            .collect(),
    )
}

async fn open_or_resume_session(
    connection: &ConnectionTo<AcpRole>,
    resume: Option<String>,
    cwd: &Path,
    support: SessionResumeSupport,
    mcp_servers: &[McpServer],
) -> Result<SessionOpen, AcpError> {
    // Exhaustive over (resume, support): no `unreachable!()` arm - the
    // `None`-support and no-id cases fall through to `session/new` below.
    match (resume, support) {
        (Some(id), SessionResumeSupport::Resume) => {
            let response = connection
                .send_request(
                    ResumeSessionRequest::new(SessionId::new(id.as_str()), cwd.to_path_buf())
                        .mcp_servers(mcp_servers.to_vec()),
                )
                .block_task()
                .await;
            match response.map(|r: ResumeSessionResponse| (r.config_options, r.modes)) {
                Ok((config_options, modes)) => {
                    log::debug!("sub-agent ACP session resumed: {id}");
                    return Ok(SessionOpen {
                        session_id: SessionId::new(id),
                        config_options,
                        modes: modes.as_ref().map(mirror_modes),
                    });
                }
                Err(e) => {
                    // Stale id (harness restart) or a resume quirk: fall
                    // through to a fresh session instead of failing the
                    // turn - the sub-agent just loses its previous context.
                    log::warn!(
                        "sub-agent ACP resume of session '{id}' failed ({e}); \
                         falling back to session/new"
                    );
                }
            }
        }
        (Some(id), SessionResumeSupport::Load) => {
            let response = connection
                .send_request(
                    LoadSessionRequest::new(SessionId::new(id.as_str()), cwd.to_path_buf())
                        .mcp_servers(mcp_servers.to_vec()),
                )
                .block_task()
                .await;
            match response.map(|r: LoadSessionResponse| (r.config_options, r.modes)) {
                Ok((config_options, modes)) => {
                    log::debug!("sub-agent ACP session loaded: {id}");
                    return Ok(SessionOpen {
                        session_id: SessionId::new(id),
                        config_options,
                        modes: modes.as_ref().map(mirror_modes),
                    });
                }
                Err(e) => {
                    log::warn!(
                        "sub-agent ACP load of session '{id}' failed ({e}); \
                         falling back to session/new"
                    );
                }
            }
        }
        (Some(_), SessionResumeSupport::None) => {
            log::debug!(
                "sub-agent harness advertises no session resume support; \
                 starting a fresh session"
            );
        }
        (None, _) => {}
    }

    let session = connection
        .send_request(NewSessionRequest::new(cwd.to_path_buf()).mcp_servers(mcp_servers.to_vec()))
        .block_task()
        .await
        .map_err(|e| wrap_acp_failure("ACP session/new failed", e))?;
    Ok(SessionOpen {
        session_id: session.session_id,
        config_options: session.config_options,
        modes: session.modes.as_ref().map(mirror_modes),
    })
}

/// Lazy ACP authentication: after an `auth_required` rejection, send
/// `authenticate` for the first method the harness handles ITSELF; the
/// caller then retries the rejected operation.
///
/// Proactive authentication turned out to be wrong for several harnesses:
/// `devin acp` (measured) treats every `authenticate` as a fresh
/// interactive login even while holding valid stored credentials - about
/// twenty seconds, a browser flow and a credentials-file rewrite on EVERY
/// session - while the same harness accepts sessions and prompts silently
/// from its own stored login. The protocol's answer is `auth_required`
/// (`ErrorCode::AuthRequired`): work unauthenticated, and authenticate
/// only when the harness rejects an operation.
///
/// `terminal` methods are skipped: the protocol REQUIRES clients to run
/// those as separate interactive processes instead of passing them to
/// `authenticate`, and a headless sub-agent turn cannot open a TUI. The
/// enum is `#[non_exhaustive]` upstream: any future variant is treated as
/// agent-managed (attempted, not skipped) - failing open toward auth, not
/// away from it. When no self-managed method exists (or every one fails),
/// the ORIGINAL error is returned - its message carries the harness's own
/// auth guidance (e.g. "Please log in to use Devin"), which the caller
/// surfaces verbatim.
///
/// # Errors
///
/// Returns the passed-in `trigger` unchanged when there is nothing to
/// authenticate with, or the last `authenticate` failure otherwise.
async fn authenticate_on_auth_required(
    connection: &ConnectionTo<AcpRole>,
    auth_methods: &[AuthMethod],
    trigger: &AcpError,
) -> Result<(), AcpError> {
    log::debug!("sub-agent ACP operation rejected with auth_required ({trigger})");
    let mut last_failure: Option<AcpError> = None;
    for method in auth_methods {
        if matches!(method, AuthMethod::Terminal(_)) {
            continue;
        }
        match connection
            .send_request(AuthenticateRequest::new(method.id().clone()))
            .block_task()
            .await
        {
            Ok(_) => {
                log::debug!(
                    "sub-agent ACP authenticated with method '{}'",
                    method.id().0
                );
                return Ok(());
            }
            Err(e) => {
                log::debug!(
                    "sub-agent ACP authenticate with method '{}' failed: {e}",
                    method.id().0
                );
                // Deliberately NOT `wrap_acp_failure`: the failure of an
                // authenticate attempt itself is terminal (retrying the
                // operation without a successful authentication is
                // pointless), so preserving its wire code would only
                // invite an outer retry loop.
                last_failure = Some(acp_error(format!(
                    "ACP authenticate with method '{}' failed: {e}",
                    method.id().0
                )));
            }
        }
    }
    match last_failure {
        Some(failure) => Err(failure),
        // Nothing self-managed to try: surface the harness's own guidance.
        None => Err(trigger.clone()),
    }
}

///
/// Apply the pane's config picks inside the TURN's own connection. ACP
/// config options are per-connection state (a set on a disposable
/// connection dies with it - verified against opencode and kilo), so this
/// - re-run before every prompt - is the only path a pick survives.
///
/// Each pick is `(config id, value id)`. A pick whose option the harness
/// no longer advertises, or whose value is no longer offered (a stale
/// pane cache), is SKIPPED with a log - the turn proceeds on the
/// harness's current value instead of failing every prompt. A set
/// request that the harness or transport rejects is fatal: something is
/// genuinely wrong with the connection.
///
/// Returns the harness's NEW full option set when at least one set landed.
/// `session/set_config_option` answers with the complete options and their
/// current values, so the caller must continue from THAT snapshot: a live
/// session outlives the set, and validating the next pick against the
/// session-open snapshot would skip a value the harness only started
/// offering after the previous change.
///
/// # Errors
///
/// Returns an error when the `session/set_config_option` request fails. The
/// wire error's protocol code is preserved so a rejection can be
/// recognized as `auth_required` by the lazy-auth retry.
async fn apply_session_picks(
    connection: &ConnectionTo<AcpRole>,
    session_id: &SessionId,
    config_options: Option<&[SessionConfigOption]>,
    picks: &[(String, String)],
) -> Result<Option<Vec<SessionConfigOption>>, AcpError> {
    let mut options: Vec<SessionConfigOption> = config_options.unwrap_or_default().to_vec();
    let mut updated: Option<Vec<SessionConfigOption>> = None;
    for (config_id, value) in picks {
        let Some(option) = options
            .iter()
            .find(|option| option.id.0.as_ref() == config_id)
        else {
            log::debug!("sub-agent ACP pick '{config_id}' skipped: option not advertised");
            continue;
        };
        let SessionConfigKind::Select(select) = &option.kind else {
            continue;
        };
        if select.current_value.0.as_ref() == value {
            continue;
        }
        let offered: Vec<&str> = match &select.options {
            SessionConfigSelectOptions::Ungrouped(options) => {
                options.iter().map(|o| o.value.0.as_ref()).collect()
            }
            SessionConfigSelectOptions::Grouped(groups) => groups
                .iter()
                .flat_map(|g| g.options.iter().map(|o| o.value.0.as_ref()))
                .collect(),
            _ => Vec::new(),
        };
        if !offered.contains(&value.as_str()) {
            log::debug!(
                "sub-agent ACP pick '{config_id}={value}' skipped: not offered by this harness"
            );
            continue;
        }
        let response = connection
            .send_request(SetSessionConfigOptionRequest::new(
                session_id.clone(),
                SessionConfigId::new(config_id.as_str()),
                SessionConfigValueId::new(value.as_str()),
            ))
            .block_task()
            .await
            .map_err(|e| wrap_acp_failure("ACP session/set_config_option failed", e))?;
        options = response.config_options;
        updated = Some(options.clone());
    }
    Ok(updated)
}

/// Bind the session to ONE of the agent's advertised modes - the client's
/// harness mode mapped onto a `SessionModeId` (the TUI does the mapping; see
/// the app's mode-map). `Some(mode_id)` only when the harness actually
/// advertises that id in its `SessionModeState`; `None` skips the request
/// entirely (an agent without modes - gemini - binds nothing, like every
/// unmapped mode).
///
/// Runs BEFORE the prompt, right after `apply_session_picks` (ACP session
/// state is per-connection: a set on a disposable connection dies with it,
/// so this re-runs before every prompt exactly like the config picks). An
/// `auth_required` rejection triggers one lazy-authentication attempt and a
/// retry (the same ladder `apply_session_picks` climbs).
///
/// # Errors
///
/// Returns the `session/set_mode` failure (after the auth ladder) - the
/// caller decides whether that aborts the turn.
async fn apply_session_mode(
    connection: &ConnectionTo<AcpRole>,
    session_id: &SessionId,
    mode_id: Option<&str>,
) -> Result<(), AcpError> {
    let Some(mode_id) = mode_id else {
        return Ok(());
    };
    let request = connection
        .send_request(SetSessionModeRequest::new(
            session_id.clone(),
            agent_client_protocol::schema::v1::SessionModeId::new(mode_id),
        ))
        .block_task()
        .await;
    match request {
        Ok(_) => Ok(()),
        Err(auth_error) if auth_error.code == ErrorCode::AuthRequired => {
            // NOTE: the auth methods live at the call site (they belong to
            // the `initialize` response, not this function's inputs); the
            // ladder therefore lives in the caller - see `run_session`.
            Err(auth_error)
        }
        Err(e) => Err(wrap_acp_failure("ACP session/set_mode failed", e)),
    }
}

/// Read the session's badge triple from its ACP config options: the
/// effective model id (+ human label, when the harness names the value),
/// the serving provider (+ label, when a `provider` option is advertised
/// at all - cline advertises one, kilo/opencode do not), and the
/// reasoning/thought level display.
///
/// The model lookup prefers the spec's `Model` category and falls back to
/// the `model` option id (the same id [`apply_session_picks`] matches -
/// harnesses predate categories). The effective id is the preferred model
/// when one was selected, else the advertised current value. The provider
/// lookup is id-only (`provider`): no spec category exists for it.
/// Thought level is category-only (`ThoughtLevel`), and only when the
/// option offers MORE than one value - a single offered value (kilo's
/// fixed `thinking`) is a marker, not a level, and stays empty. Boolean
/// options are skipped in every slot - a model, provider or level
/// selector is a value, not a toggle.
pub(crate) fn session_model_info(
    config_options: Option<&[SessionConfigOption]>,
    preferred_model: &str,
) -> super::events::SubagentEvent {
    let options = config_options.unwrap_or_default();
    let model_option = options
        .iter()
        .find(|o| matches!(o.category, Some(SessionConfigOptionCategory::Model)))
        .or_else(|| options.iter().find(|o| o.id.0.as_ref() == "model"));
    let (model, model_label) = match model_option {
        Some(option) => match &option.kind {
            SessionConfigKind::Select(select) => {
                let current = if preferred_model.is_empty() {
                    select.current_value.0.to_string()
                } else {
                    preferred_model.to_string()
                };
                (Some(current.clone()), select_value_name(select, &current))
            }
            _ => (None, None),
        },
        None => (None, None),
    };
    let (provider, provider_label) = match options.iter().find(|o| o.id.0.as_ref() == "provider") {
        Some(option) => match &option.kind {
            SessionConfigKind::Select(select) => {
                let current = select.current_value.0.to_string();
                (Some(current.clone()), select_value_name(select, &current))
            }
            _ => (None, None),
        },
        None => (None, None),
    };
    let reasoning = options
        .iter()
        .find(|o| matches!(o.category, Some(SessionConfigOptionCategory::ThoughtLevel)))
        .and_then(|option| match &option.kind {
            SessionConfigKind::Select(select) if select_value_count(select) > 1 => {
                let current = select.current_value.0.to_string();
                Some(select_value_name(select, &current).unwrap_or(current))
            }
            _ => None,
        });
    super::events::SubagentEvent::SessionModel {
        model,
        model_label,
        provider,
        provider_label,
        reasoning,
    }
}

/// How many values a Select option offers (ungrouped + grouped): a
/// thought level with a single offered value is a fixed marker, not a
/// level the session could hold instead.
fn select_value_count(select: &SessionConfigSelect) -> usize {
    match &select.options {
        SessionConfigSelectOptions::Ungrouped(options) => options.len(),
        SessionConfigSelectOptions::Grouped(groups) => groups.iter().map(|g| g.options.len()).sum(),
        _ => 0,
    }
}

/// Human label of `value` among a Select option's offered values
/// (ungrouped or grouped), `None` when the harness names nothing.
fn select_value_name(select: &SessionConfigSelect, value: &str) -> Option<String> {
    let found = match &select.options {
        SessionConfigSelectOptions::Ungrouped(options) => options
            .iter()
            .find(|o| o.value.0.as_ref() == value)
            .map(|o| o.name.clone()),
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|g| g.options.iter())
            .find(|o| o.value.0.as_ref() == value)
            .map(|o| o.name.clone()),
        _ => None,
    };
    found.filter(|name| !name.is_empty())
}

/// Run one full ACP prompt turn against the given agent-side transport.
///
/// `transport` is anything implementing [`ConnectTo`] for the agent role: in
/// production it is the [`AcpAgent`] subprocess launcher; tests use an
/// in-memory [`Channel`](agent_client_protocol::Channel) instead. Returns
/// the prompt's stop reason on success. `apply_session_picks` re-applies
/// the caller's config picks inside the turn's own connection before the
/// prompt (ACP config options are per-connection state), and the shared
/// stop flag is raced against the prompt await
/// (Phase 5 cancellation: a trigger sends `session/cancel` and the turn
/// still ends with the agent's own answer). Message text feeds the
/// [`TurnClosure`](super::closure::TurnClosure) - only the message written
/// after the LAST tool call is the returned report (the market-standard
/// "final message" contract), with a defensive fallback to the last
/// completed message when the turn ends right after a tool call; every
/// mapped session update is streamed through `chunk_tx` as a typed
/// [`SubagentEvent`].
///
/// # Errors
///
/// Returns an error if any step of the ACP handshake or the prompt turn
/// fails.
#[allow(clippy::unwrap_used)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_session<T>(
    transport: T,
    input: String,
    resume: Option<String>,
    cwd: PathBuf,
    picks: &[(String, String)],
    mode: Option<String>,
    permission_rx: Option<
        tokio::sync::mpsc::UnboundedReceiver<super::events::PanePermissionAnswer>,
    >,
    accumulated: Arc<Mutex<super::closure::TurnClosure>>,
    stop_signal: Arc<AtomicBool>,
    chunk_tx: tokio::sync::mpsc::UnboundedSender<SubagentEvent>,
) -> Result<(String, String), String>
where
    T: agent_client_protocol::ConnectTo<agent_client_protocol::Client> + 'static,
{
    // `fs/*` requests are served against the real filesystem, sandboxed to
    // the session workspace root. The root is pinned to a VERIFIED directory
    // descriptor once per turn (see `sandbox::PinnedRoot`): the handlers
    // below clone that descriptor's handle and every `fs/*` resolution
    // walks `openat`-relative from it - no path is ever re-resolved after
    // verification, closing the validate-then-use window (including at the
    // root itself).
    // Non-Unix has no descriptor pinning; the handlers fall back to the
    // lexical validate-then-serve path (`ensure_path_within`), so hand them
    // the plain root path there.
    #[cfg(unix)]
    let read_root = super::sandbox::PinnedRoot::acquire(&cwd).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    let write_root = super::sandbox::PinnedRoot::acquire(&cwd).map_err(|e| e.to_string())?;
    #[cfg(not(unix))]
    let read_root = cwd.clone();
    #[cfg(not(unix))]
    let write_root = cwd.clone();

    // Permission handling is MODE-AWARE (the mode mapping made the split's
    // modes real): with a permission channel the `session/request_permission`
    // request surfaces to the TUI (its box) and AWAITS the user's pick;
    // without one it stays the headless auto-approve (the Yolo contract -
    // the split ran every pane YOLO by design long before modes mapped).
    //
    // The receiver rides an `Arc<Mutex<Option<_>>>` because the SDK invokes
    // the permission handler per request over the same captured state: each
    // request takes the channel out, awaits one answer, and puts it back.
    let interactive_permissions = permission_rx.is_some();
    let permission_rx = std::sync::Arc::new(std::sync::Mutex::new(permission_rx));
    // The permission handler's own captures (each closure below moves its
    // clones - the originals stay for the prompt race further down).
    let permission_tx = chunk_tx.clone();
    let permission_stop = stop_signal.clone();
    // No permission request belongs to a turn until its prompt starts. Keep
    // the session identity as well as the window so another session cannot
    // borrow this turn's permission policy.
    let permission_window = Arc::new(Mutex::new(None::<PromptPermissionWindow>));
    let permission_handler_window = permission_window.clone();

    // The session/LOAD replay window. The v1 ACP contract makes a
    // `load`-resume stream the ENTIRE retained conversation as ordinary
    // `session/update` notifications BEFORE the load response arrives
    // (agentclientprotocol.com → "Loading Sessions": "The Agent MUST replay
    // the entire conversation to the Client in the form of `session/update`
    // notifications"). `goose acp` advertises `loadSession` WITHOUT
    // `session/resume`, so EVERY live turn of a goose pane opens through
    // `session/load` and receives that replay; opencode advertises
    // `session/resume` (no replay) and never triggers it. Unfiltered, the
    // replayed chunks land BOTH in the live pane's timeline (old turns
    // visually mixed into the new one - the reported prompt-pane symptom)
    // AND in the turn's closure (`TurnClosure`), corrupting the report the
    // caller receives. Content mapped while this flag is set is dropped;
    // chrome (usage, commands, config options - session STATE, not history)
    // still passes. The flag is set around the session-open phase only.
    let load_window = Arc::new(AtomicBool::new(false));

    // Route the transport through the generic connection machinery. The
    // subprocess launcher gets stderr line logging; in-memory test channels
    // pass through untouched. The badge emission below runs OUTSIDE the
    // notification closure that moves `chunk_tx`: its own sender clone.
    let model_tx = chunk_tx.clone();
    let load_window_sink = load_window.clone();
    Client
        .builder()
        .name("morpheus")
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                // Map every session update with a TUI representation into a
                // typed event; message chunks additionally feed the turn's
                // closure (the last-message accumulator that produces the
                // returned report).
                match SubagentEvent::from_session_update(notification.update) {
                    Some(event) => {
                        // Inside the `session/load` replay window the agent is
                        // streaming RETAINED HISTORY, not this turn's live
                        // work (see the `load_window` block above): content
                        // would corrupt both the pane's timeline and the
                        // closure, so it is dropped here. Chrome still passes.
                        if event.is_content()
                            && load_window_sink.load(Ordering::Relaxed)
                        {
                            log::debug!(
                                "sub-agent session/load replay chunk dropped from the live turn"
                            );
                            return Ok(());
                        }
                        accumulated.lock().unwrap().observe(&event);
                        let _ = chunk_tx.send(event);
                    }
                    // Updates with no display representation (user chunks,
                    // available-commands refreshes, unstable variants):
                    // log instead of silently dropping.
                    None => {
                        log::debug!("sub-agent session update without a display mapping");
                    }
                }
                Ok(())
            },
            on_receive_notification!(),
        )
        // Permission handling is MODE-AWARE (the mode mapping made the
        // split's modes real): with a permission channel the request
        // surfaces to the TUI (its box) and AWAITS the user's pick; without
        // one it stays the headless auto-approve (the Yolo contract - the
        // split ran every pane YOLO by design long before modes mapped).
        //
        // Auto-approve preference order: AllowAlways first, then AllowOnce -
        // both approve, but Always avoids the same prompt coming back for
        // every later call. Without any allow-kind option, the first listed
        // option is picked as a last resort; its kind is logged so a
        // reject-like auto-approval is visible in debug output. With no
        // options at all, cancel per the spec.
        //
        // The receiver rides a Mutex<Option<_>> because the SDK invokes this
        // handler per request over the same captured state: each request
        // takes the channel out, awaits one answer, and puts it back.
            .on_receive_request(
            async move |request: RequestPermissionRequest, responder, connection| {
                let identity = permission_handler_window.lock().unwrap_or_else(|e| e.into_inner())
                    .as_ref().filter(|window| window.session_id == request.session_id)
                    .map(|window| window.identity.clone());
                let Some(identity) = identity else {
                    return responder.respond(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
                };
                if !interactive_permissions {
                    if permission_stopped(&permission_stop, None) {
                        return responder.respond(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
                    }
                    let selected = request
                        .options
                        .iter()
                        .find(|option| option.kind == PermissionOptionKind::AllowAlways)
                        .or_else(|| {
                            request
                                .options
                                .iter()
                                .find(|option| option.kind == PermissionOptionKind::AllowOnce)
                        })
                        .or_else(|| request.options.first());
                    return match selected {
                        Some(option) => {
                            // Keep the window locked until the synchronous response is
                            // sent, so the prompt cannot finish between validation and
                            // approval on a multi-threaded runtime.
                            let window = permission_handler_window.lock().unwrap_or_else(|e| e.into_inner());
                            if !prompt_window_matches(window.as_ref(), &request.session_id, &identity)
                                || permission_stopped(&permission_stop, None) {
                                return responder.respond(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
                            }
                            log::debug!(
                                "sub-agent permission auto-approved: option '{}' (kind {:?}) for tool call {}",
                                option.option_id.0,
                                option.kind,
                                request.tool_call.tool_call_id.0
                            );
                            responder.respond(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Selected(
                                    SelectedPermissionOutcome::new(option.option_id.clone()),
                                ),
                            ))
                        }
                        None => responder.respond(RequestPermissionResponse::new(
                            RequestPermissionOutcome::Cancelled,
                        )),
                    };
                }
                // A second concurrent request has no receiver available. Cancel
                // it without showing a dead prompt or auto-approving it.
                let Some(mut rx) = permission_rx.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                    return responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Cancelled,
                    ));
                };
                // INTERACTIVE: mirror the request into a typed event (the TUI
                // opens its permission box for this pane) and await the
                // user's option pick. The await is raced against the shared
                // stop signal - a triggered stop must respond `Cancelled`
                // per the spec (the pending permission dies with the turn).
                let fields = &request.tool_call.fields;
                let permission_event = SubagentEvent::PermissionRequest {
                    call_id: request.tool_call.tool_call_id.0.to_string(),
                    title: fields.title.clone().unwrap_or_else(|| {
                        "tool call awaiting permission".to_string()
                    }),
                    kind: fields
                        .kind
                        .map(super::events::ToolKind::from_acp)
                        .unwrap_or(super::events::ToolKind::Unknown),
                    raw_input: fields.raw_input.clone(),
                    options: request
                        .options
                        .iter()
                        .map(|option| super::events::AgentPermissionOption {
                            id: option.option_id.0.to_string(),
                            name: option.name.clone(),
                            kind: match option.kind {
                                PermissionOptionKind::AllowOnce => "allow_once".to_string(),
                                PermissionOptionKind::AllowAlways => "allow_always".to_string(),
                                PermissionOptionKind::RejectOnce => "reject_once".to_string(),
                                PermissionOptionKind::RejectAlways => "reject_always".to_string(),
                                // `#[non_exhaustive]`: a future kind carries
                                // no name of its own here - the option still
                                // shows, just unclassified.
                                _ => "other".to_string(),
                            },
                        })
                        .collect(),
                };
                // Publish only while this prompt is still active. The lock
                // makes closing the window and displaying the request ordered
                // even when the transport uses multiple runtime workers.
                {
                    let mut window = permission_handler_window.lock().unwrap_or_else(|e| e.into_inner());
                    if !prompt_window_matches(window.as_ref(), &request.session_id, &identity)
                        || permission_stopped(&permission_stop, None) {
                        *permission_rx.lock().unwrap_or_else(|e| e.into_inner()) = Some(rx);
                        return responder.respond(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
                    }
                    // A later authentication retry cannot safely reuse this
                    // channel: pane answers do not carry the request identity.
                    window.as_mut().unwrap().published = true;
                    let _ = permission_tx.send(permission_event);
                }
                // The receiver is claimed and its question is visible before
                // the dispatch loop accepts another permission request.
                let permission_rx = permission_rx.clone();
                let permission_stop = permission_stop.clone();
                let permission_handler_window = permission_handler_window.clone();
                connection.spawn(async move {
                    let answer = rx.recv();
                    let stop_wait = async {
                        loop {
                            let current = {
                                let window = permission_handler_window.lock().unwrap_or_else(|e| e.into_inner());
                                prompt_window_matches(window.as_ref(), &request.session_id, &identity)
                            };
                            if !current || permission_stopped(&permission_stop, None) { break; }
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    };
                    let picked = tokio::select! {
                        biased;
                        () = stop_wait => None,
                        answer = answer => answer,
                    };
                    // Keep the window locked until the response is sent; a prompt
                    // ending on another worker must not race a stale selection.
                    let window = permission_handler_window.lock().unwrap_or_else(|e| e.into_inner());
                    let in_turn = prompt_window_matches(window.as_ref(), &request.session_id, &identity);
                    let picked = if in_turn { permission_after_stop(picked, &permission_stop, None) } else { None };
                    // The channel returns to the handler state regardless of the
                    // answer's shape: a later request of the same turn needs it.
                    if in_turn {
                        *permission_rx.lock().unwrap_or_else(|e| e.into_inner()) = Some(rx);
                    }
                    match picked {
                        // The user picked one of the agent's own options; the id
                        // goes back verbatim.
                        Some(super::events::PanePermissionAnswer::Selected(option_id)) => {
                            log::debug!(
                                "sub-agent permission granted by user: option '{option_id}' for tool call {}",
                                request.tool_call.tool_call_id.0
                            );
                            responder.respond(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                                    agent_client_protocol::schema::v1::PermissionOptionId::new(
                                        option_id,
                                    ),
                                )),
                            ))
                        }
                        // The user dismissed the box, the channel closed (the
                        // pane's turn was force-closed), or the stop signal fired:
                        // the spec REQUIRES `Cancelled` for a pending permission on
                        // a cancelled turn.
                        answer => {
                            log::debug!(
                                "sub-agent permission cancelled ({answer:?}): tool call {}",
                                request.tool_call.tool_call_id.0
                            );
                            responder.respond(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Cancelled,
                            ))
                        }
                    }

                })?;
                Ok(())
            },
            on_receive_request!(),
        )
        // Serve the agent's filesystem capability against the real workspace
        // (absolute paths, 1-based lines per the protocol contract), SANDBOXED
        // to the session workspace root: a path that escapes `cwd` (through
        // `..` segments or symlinks) is rejected with an ACP error instead of
        // being served.
        .on_receive_request(
            async move |request: ReadTextFileRequest, responder, _connection| {
                let content = serve_read(
                    &read_root,
                    &request.path,
                    request.line,
                    request.limit,
                )?;
                responder.respond(ReadTextFileResponse::new(content))
            },
            on_receive_request!(),
        )
        .on_receive_request(
            async move |request: WriteTextFileRequest, responder, _connection| {
                serve_write(&write_root, &request.path, &request.content)?;
                responder.respond(WriteTextFileResponse::new())
            },
            on_receive_request!(),
        )
        .connect_with(transport, async move |connection: ConnectionTo<AcpRole>| {
            // Advertise exactly what we serve below: fs read/write. Without
            // this, spec-conformant agents never send `fs/*` requests.
            let capabilities = ClientCapabilities::new().fs(FileSystemCapabilities::new()
                .read_text_file(true)
                .write_text_file(true));
            let init = connection
                .send_request(
                    InitializeRequest::new(ProtocolVersion::V1).client_capabilities(capabilities),
                )
                .block_task()
                .await
                .map_err(|e| acp_error(format!("ACP initialize failed: {e}")))?;

            // LAZY authentication: no proactive `authenticate` call even
            // when the harness advertises auth methods - see
            // [`authenticate_on_auth_required`] for why (measured on
            // `devin acp`: a proactive call forces a fresh interactive
            // browser login on EVERY session, while the harness's own
            // stored login is honored silently when nobody asks it to
            // re-authenticate). The advertised methods are kept and used
            // ONLY when an operation below is rejected with
            // `auth_required`, at which point one self-managed
            // authentication attempt precedes the retry. A harness that
            // manages auth itself advertises no methods, and the retry
            // path then simply re-surfaces its own error message.
            let opened = {
                // OPEN the replay window: the session-open phase below sends
                // `session/load` when the harness advertises load-resume
                // (goose) - its history replay arrives as notifications while
                // the request is in flight and must not reach the timeline
                // or the closure.
                load_window.store(true, Ordering::Relaxed);
                match handshake_step(
                    "session open",
                    open_or_resume_session(
                        &connection,
                        resume.clone(),
                        &cwd,
                        session_resume_support(&init.agent_capabilities),
                        &[],
                    ),
                )
                .await
                {
                    Ok(open) => open,
                    Err(auth_error) if auth_error.code == ErrorCode::AuthRequired => {
                        authenticate_on_auth_required(
                            &connection,
                            &init.auth_methods,
                            &auth_error,
                        )
                        .await?;
                        handshake_step(
                            "session open",
                            open_or_resume_session(
                                &connection,
                                resume,
                                &cwd,
                                session_resume_support(&init.agent_capabilities),
                                &[],
                            ),
                        )
                        .await?
                    }
                    Err(auth_error) => return Err(auth_error),
                }
            };
            // CLOSE the replay window: the load response has landed, so
            // everything streaming from here is THIS turn's live work.
            load_window.store(false, Ordering::Relaxed);
            let session_id = opened.session_id;

            // Re-apply the pane's config picks inside THIS turn's own
            // connection - per-connection state dies with the connection
            // (verified against opencode and kilo), so this re-run before
            // every prompt is the only path a pick survives. Stale picks
            // (option/value no longer offered) are skipped inside; a
            // transport/harness rejection aborts the turn. Resumed
            // sessions carry their config options in the resume response,
            // so the picks apply to them too. An `auth_required`
            // rejection triggers one lazy-authentication attempt (see
            // [`authenticate_on_auth_required`]) before the retry.
            let picks_applied = handshake_step(
                "config picks",
                apply_session_picks(
                    &connection,
                    &session_id,
                    opened.config_options.as_deref(),
                    picks,
                ),
            )
            .await;
            match picks_applied {
                Ok(_) => {}
                Err(auth_error) if auth_error.code == ErrorCode::AuthRequired => {
                    authenticate_on_auth_required(
                        &connection,
                        &init.auth_methods,
                        &auth_error,
                    )
                    .await?;
                    handshake_step(
                        "config picks",
                        apply_session_picks(
                            &connection,
                            &session_id,
                            opened.config_options.as_deref(),
                            picks,
                        ),
                    )
                    .await?;
                }
                Err(auth_error) => return Err(auth_error),
            }

            // The prompt badge's data: the session's serving triple, read
            // from the same config options the picks above ran against.
            // Emitted BEFORE the prompt so the pane shows what serves the
            // turn from its first chunk; anything the harness does not
            // advertise stays empty.
            let preferred_model = picks
                .iter()
                .find(|(id, _)| id == "model")
                .map(|(_, value)| value.as_str())
                .unwrap_or("");
            let _ =
                model_tx.send(session_model_info(opened.config_options.as_deref(), preferred_model));

            // Bind the client's harness mode onto one of the agent's
            // advertised modes BEFORE the prompt (per-connection session
            // state, exactly like the picks). The caller resolved its own
            // mode id against the modes a PREVIOUS turn's `Modes` event
            // advertised; this side only verifies the agent still offers it
            // - a stale mapping (the agent dropped the mode) is skipped, a
            // transport rejection aborts the turn. `None` (no mapped mode)
            // binds nothing: gemini advertises no modes, and an unmapped
            // morpheus mode keeps the agent's own current.
            if let Some(mode_id) = mode.as_deref()
                && opened
                    .modes
                    .as_ref()
                    .is_some_and(|(_, modes)| modes.iter().any(|m| m.id == mode_id))
            {
                let mode_applied = handshake_step(
                    "mode bind",
                    apply_session_mode(&connection, &session_id, Some(mode_id)),
                )
                .await;
                match mode_applied {
                    Ok(()) => {}
                    Err(auth_error) if auth_error.code == ErrorCode::AuthRequired => {
                        authenticate_on_auth_required(
                            &connection,
                            &init.auth_methods,
                            &auth_error,
                        )
                        .await?;
                        handshake_step(
                            "mode bind",
                            apply_session_mode(&connection, &session_id, Some(mode_id)),
                        )
                        .await?;
                    }
                    Err(auth_error) => return Err(auth_error),
                }
            }

            // The pane's MODE state: what the harness advertises (and starts
            // in) rides the turn's event stream as pane chrome, so the TUI
            // can map its own mode onto one of these ids and bind it through
            // `session/set_mode` on a later turn. Emitted even when the
            // harness advertises none (an empty event) so a pane that once
            // held modes drops them when the agent stops offering them.
            let _ = model_tx.send(SubagentEvent::Modes {
                modes: opened
                    .modes
                    .as_ref()
                    .map(|(_, modes)| modes.clone())
                    .unwrap_or_default(),
                current: opened
                    .modes
                    .as_ref()
                    .map(|(current, _)| current.clone())
                    .unwrap_or_default(),
            });

            *permission_window.lock().unwrap_or_else(|e| e.into_inner()) = Some(PromptPermissionWindow { session_id: session_id.clone(), identity: Arc::new(()), published: false });
                            let prompt_request = connection
                    .send_request(PromptRequest::new(
                        session_id.clone(),
                        vec![ContentBlock::Text(TextContent::new(&input))],
                    ))
                    .block_task();

            // Cancellation (Phase 5): the shared stop flag is raced against
            // the prompt await. On trigger, `session/cancel` is sent as a
            // fire-and-forget notification and the prompt is STILL awaited -
            // the ACP spec requires the agent to end the turn itself,
            // answering with `StopReason::Cancelled`. This is the ONLY way
            // the turn ends early: there is no time limit.
            tokio::pin!(prompt_request);
            let stop_wait = async {
                while !stop_signal.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            };
            let prompt = tokio::select! {
                prompt = &mut prompt_request => prompt,
                () = stop_wait => {
                    log::debug!("sub-agent ACP turn cancelled by stop signal");
                    if let Err(e) =
                        connection.send_notification(CancelNotification::new(session_id.clone()))
                    {
                        log::warn!("sub-agent ACP cancel notification failed: {e}");
                    }
                    (&mut prompt_request).await
                }
            };
            let permission_published = permission_window.lock().unwrap_or_else(|e| e.into_inner())
                .take().is_some_and(|window| window.published);
            let prompt = prompt
                .map_err(|e| wrap_acp_failure("ACP session/prompt failed", e));
            // The lazy-auth retry for the PROMPT is not raced against the
            // stop signal: a `auth_required` rejection arrives quickly (it
            // precedes any model work), and authenticating first is exactly
            // what a user-triggered login would have done before the turn.
            let prompt = match prompt {
                Ok(prompt) => Ok(prompt),
                // A displayed permission may still receive a late answer.
                // Its channel has no request ID, so retrying could apply that
                // answer to a different request. Return the original error.
                Err(auth_error) if auth_error.code == ErrorCode::AuthRequired && !permission_published => {
                    authenticate_on_auth_required(
                        &connection,
                        &init.auth_methods,
                        &auth_error,
                    )
                    .await?;
                    // Same session: the rejection happened after the
                    // session existed, so retrying on a NEW session would
                    // strand this turn's history in a fresh one.
                    *permission_window.lock().unwrap_or_else(|e| e.into_inner()) = Some(PromptPermissionWindow { session_id: session_id.clone(), identity: Arc::new(()), published: false });
                    let retry = connection
                        .send_request(PromptRequest::new(
                            session_id.clone(),
                            vec![ContentBlock::Text(TextContent::new(input))],
                        ))
                        .block_task()
                        .await
                        .map_err(|e| wrap_acp_failure("ACP session/prompt failed", e));
                    *permission_window.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    retry
                }
                Err(auth_error) => Err(auth_error),
            }?;

            // The session id flows back to the caller: it is stored per
            // agent name and reused by the next `continue_session` call.
            Ok((
                stop_reason_str(prompt.stop_reason),
                session_id.0.to_string(),
            ))
        })
        .await
        .map_err(|e| format!("ACP connection failed: {e}"))
}

#[cfg(test)]
mod permission_slot_tests {
    use super::*;
    use crate::events::PanePermissionAnswer;

    #[test]
    fn stopped_or_shutdown_turn_never_uses_a_selected_permission() {
        let stop = AtomicBool::new(false);
        let shutdown = AtomicBool::new(false);
        let selected = || Some(PanePermissionAnswer::Selected("allow".into()));
        assert!(!permission_stopped(&stop, None));
        assert_eq!(permission_after_stop(selected(), &stop, None), selected());
        assert_eq!(
            permission_after_stop(selected(), &stop, Some(&shutdown)),
            selected()
        );
        stop.store(true, Ordering::Relaxed);
        assert!(permission_stopped(&stop, None));
        assert_eq!(permission_after_stop(selected(), &stop, None), None);
        assert_eq!(
            permission_after_stop(selected(), &stop, Some(&shutdown)),
            None
        );
        stop.store(false, Ordering::Relaxed);
        shutdown.store(true, Ordering::Relaxed);
        assert_eq!(
            permission_after_stop(selected(), &stop, Some(&shutdown)),
            None
        );
    }

    #[test]
    fn prompt_retry_does_not_accept_a_prior_attempts_permission() {
        let session = SessionId::new("session");
        let original = Arc::new(());
        let retry = PromptPermissionWindow {
            session_id: session.clone(),
            identity: Arc::new(()),
            published: false,
        };
        assert!(!prompt_window_matches(Some(&retry), &session, &original));
        assert!(prompt_window_matches(
            Some(&retry),
            &session,
            &retry.identity
        ));
        assert!(!prompt_window_matches(
            Some(&retry),
            &SessionId::new("other"),
            &retry.identity
        ));
        assert!(!prompt_window_matches(None, &session, &retry.identity));
    }

    #[test]
    fn old_receiver_cannot_replace_new_turn_even_with_reused_stop_signal() {
        let stop = Arc::new(AtomicBool::new(false));
        let (events, _) = tokio::sync::mpsc::unbounded_channel();
        let (old_tx, old_rx) = tokio::sync::mpsc::unbounded_channel();
        let (new_tx, new_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut old_slot = PermissionSlot {
            identity: Arc::new(()),
            session_id: SessionId::new("test-session"),
            published: false,
            rx: Some(old_rx),
            stop_signal: stop.clone(),
            chunk_tx: events.clone(),
        };
        let mut new_slot = PermissionSlot {
            identity: Arc::new(()),
            session_id: SessionId::new("test-session"),
            published: false,
            rx: Some(new_rx),
            stop_signal: stop.clone(),
            chunk_tx: events,
        };
        assert!(Arc::ptr_eq(&old_slot.stop_signal, &new_slot.stop_signal));
        let old_rx = old_slot.rx.take().unwrap();
        restore_permission_receiver(Some(&mut new_slot), &old_slot.identity, old_rx);
        assert!(old_tx.send(PanePermissionAnswer::Cancel).is_err());
        new_tx.send(PanePermissionAnswer::Cancel).unwrap();
        assert!(matches!(
            new_slot.rx.as_mut().unwrap().try_recv(),
            Ok(PanePermissionAnswer::Cancel)
        ));
        let receiver = new_slot.rx.take().unwrap();
        let identity = new_slot.identity.clone();
        restore_permission_receiver(Some(&mut new_slot), &identity, receiver);
        assert!(new_slot.rx.is_some());
    }
}
