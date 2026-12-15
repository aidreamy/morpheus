//! Lifecycle hooks - user-defined shell commands that fire around each tool
//! call (`PreToolUse` before, `PostToolUse` after a successful execution),
//! returning decisions that control agent behavior.
//!
//! Hooks are configured in `setup.json` (sections `PreToolUse` and
//! `PostToolUse`) and run via the system shell. Each hook receives the tool
//! name and input as a JSON payload on stdin (`tool_output` is also present
//! for post-execution hooks), and responds with a JSON decision on stdout.
//!
//! # Exit codes
//!
//! - `0` → parse stdout JSON for decision
//! - `2` → deny this tool call (stderr = reason)
//! - `49` → halt the entire turn (stderr = reason)
//! - other → non-blocking error, treated as `DecisionNone`
//!
//! # Stdout JSON
//!
//! ```json
//! {
//!   "decision": "allow|deny|none",
//!   "reason": "why blocked",
//!   "context": "extra text appended to tool result",
//!   "updated_input": {"command": "modified..."}
//! }
//! ```

use serde::{Deserialize, Serialize};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

// ── Constants ───────────────────────────────────────────────────────────────

/// Exit code that halts the entire turn (same as Crush).
const HALT_EXIT_CODE: i32 = 49;

/// Default timeout for hook execution (seconds).
const DEFAULT_TIMEOUT: u64 = 30;

// ── Config ──────────────────────────────────────────────────────────────────

/// A single hook configuration entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookConfig {
    /// Friendly display name (falls back to command when empty).
    #[serde(default)]
    pub name: String,
    /// Regex pattern tested against the tool name. Empty = match all.
    #[serde(default)]
    pub matcher: String,
    /// Shell command to execute.
    pub command: String,
    /// Timeout in seconds (default 30).
    #[serde(default)]
    pub timeout: Option<u64>,
}

impl HookConfig {
    fn display_name(&self) -> &str {
        if self.name.is_empty() {
            &self.command
        } else {
            &self.name
        }
    }

    fn timeout_duration(&self) -> Duration {
        Duration::from_secs(self.timeout.unwrap_or(DEFAULT_TIMEOUT))
    }
}

// ── Decision ────────────────────────────────────────────────────────────────

/// The outcome of a single hook execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HookDecision {
    /// Hook expressed no opinion.
    None,
    /// Hook explicitly allowed the action.
    Allow,
    /// Hook blocked the action.
    Deny,
}

impl std::fmt::Display for HookDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => write!(f, "none"),
            Self::Allow => write!(f, "allow"),
            Self::Deny => write!(f, "deny"),
        }
    }
}

// ── Results ─────────────────────────────────────────────────────────────────

/// Parsed output of a single hook execution.
#[derive(Debug, Clone)]
pub struct HookResult {
    pub decision: HookDecision,
    pub halt: bool,
    pub reason: String,
    pub context: String,
    pub updated_input: String,
}

impl Default for HookResult {
    fn default() -> Self {
        Self {
            decision: HookDecision::None,
            halt: false,
            reason: String::new(),
            context: String::new(),
            updated_input: String::new(),
        }
    }
}

/// Info about a single hook for display purposes.
#[derive(Debug, Clone, Serialize)]
pub struct HookInfo {
    pub name: String,
    pub matcher: String,
    pub decision: String,
    pub halt: bool,
    pub reason: String,
    pub input_rewrite: bool,
}

/// Combined outcome of all hooks for a single tool call.
#[derive(Debug, Clone)]
pub struct AggregateResult {
    pub decision: HookDecision,
    pub halt: bool,
    pub hook_count: usize,
    pub hooks: Vec<HookInfo>,
    pub reason: String,
    pub context: String,
    pub updated_input: String,
}

impl Default for AggregateResult {
    fn default() -> Self {
        Self {
            decision: HookDecision::None,
            halt: false,
            hook_count: 0,
            hooks: Vec::new(),
            reason: String::new(),
            context: String::new(),
            updated_input: String::new(),
        }
    }
}

// ── Stdout JSON parsing ─────────────────────────────────────────────────────

#[derive(Deserialize)]
struct StdoutEnvelope {
    #[serde(default)]
    decision: String,
    #[serde(default)]
    halt: bool,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    context: serde_json::Value,
    #[serde(default)]
    updated_input: serde_json::Value,
}

fn parse_decision(s: &str) -> HookDecision {
    match s.to_lowercase().as_str() {
        "allow" => HookDecision::Allow,
        "deny" => HookDecision::Deny,
        _ => HookDecision::None,
    }
}

fn parse_context(raw: &serde_json::Value) -> String {
    match raw {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(arr) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn parse_stdout(stdout: &str) -> HookResult {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return HookResult::default();
    }
    let Ok(envelope) = serde_json::from_str::<StdoutEnvelope>(trimmed) else {
        return HookResult::default();
    };
    HookResult {
        decision: parse_decision(&envelope.decision),
        halt: envelope.halt,
        reason: envelope.reason,
        context: parse_context(&envelope.context),
        updated_input: match envelope.updated_input {
            serde_json::Value::String(s) => s,
            serde_json::Value::Null => String::new(),
            other => other.to_string(),
        },
    }
}

// ── Aggregation ─────────────────────────────────────────────────────────────

/// Merge multiple `HookResult`s into a single `AggregateResult`.
///
/// Order matters: deny wins over allow, allow wins over none. Halt is
/// sticky. Reasons and context concatenate in order.
fn aggregate(results: &[(HookConfig, HookResult)], orig_input: &str) -> AggregateResult {
    let mut decision = HookDecision::None;
    let mut halt = false;
    let mut reasons = Vec::new();
    let mut contexts = Vec::new();
    let mut merged = orig_input.to_string();
    let mut any_patch = false;
    let mut hooks = Vec::new();

    for (cfg, result) in results {
        // Decision priority: deny > allow > none
        match result.decision {
            HookDecision::Deny => {
                decision = HookDecision::Deny;
                if !result.reason.is_empty() {
                    reasons.push(result.reason.clone());
                }
            }
            HookDecision::Allow => {
                if decision != HookDecision::Deny {
                    decision = HookDecision::Allow;
                }
            }
            HookDecision::None => {}
        }

        if result.halt {
            halt = true;
            if !result.reason.is_empty() && result.decision != HookDecision::Deny {
                reasons.push(result.reason.clone());
            }
        }

        if !result.context.is_empty() {
            contexts.push(result.context.clone());
        }

        if !result.updated_input.is_empty() {
            match shallow_merge(&merged, &result.updated_input) {
                Ok(next) => {
                    merged = next;
                    any_patch = true;
                }
                Err(e) => {
                    log::warn!("Hook updated_input patch rejected: {e}");
                }
            }
        }

        hooks.push(HookInfo {
            name: cfg.display_name().to_string(),
            matcher: cfg.matcher.clone(),
            decision: result.decision.to_string(),
            halt: result.halt,
            reason: result.reason.clone(),
            input_rewrite: !result.updated_input.is_empty(),
        });
    }

    AggregateResult {
        decision,
        halt,
        hook_count: results.len(),
        hooks,
        reason: reasons.join("\n"),
        context: contexts.join("\n"),
        updated_input: if any_patch { merged } else { String::new() },
    }
}

/// Shallow-merge a JSON patch onto a JSON base object.
fn shallow_merge(base: &str, patch: &str) -> Result<String, String> {
    let base_val: serde_json::Value = if base.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(base).map_err(|e| format!("base: {e}"))?
    };
    let patch_val: serde_json::Value =
        serde_json::from_str(patch).map_err(|e| format!("patch: {e}"))?;

    let base_obj = base_val.as_object().ok_or("base is not a JSON object")?;
    let patch_obj = patch_val.as_object().ok_or("patch is not a JSON object")?;

    let mut merged = base_obj.clone();
    for (k, v) in patch_obj {
        merged.insert(k.clone(), v.clone());
    }
    Ok(serde_json::to_string(&merged).unwrap_or_default())
}

// ── Events ──────────────────────────────────────────────────────────────────

/// Lifecycle points where hooks can fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    /// Before a tool call - can deny, allow or rewrite its input.
    PreToolUse,
    /// After a tool call completed successfully - can inject context into
    /// the result or halt the turn.
    PostToolUse,
}

impl HookEvent {
    /// Canonical event name surfaced to hook scripts (`MORPHEUS_EVENT` and the
    /// stdin payload) and used as the `setup.json` section key.
    pub const fn name(self) -> &'static str {
        match self {
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
        }
    }
}

// ── Runner ──────────────────────────────────────────────────────────────────

/// Compiled hook with pre-compiled regex matcher.
struct CompiledHook {
    config: HookConfig,
    matcher: Option<regex::Regex>,
}

impl CompiledHook {
    /// Regex match against the tool name; empty matcher = all tools.
    fn matches(&self, tool_name: &str) -> bool {
        self.matcher
            .as_ref()
            .is_none_or(|re| re.is_match(tool_name))
    }
}

fn compile(configs: &[HookConfig]) -> Vec<CompiledHook> {
    let mut hooks: Vec<CompiledHook> = configs
        .iter()
        .filter_map(|cfg| {
            let matcher = if cfg.matcher.is_empty() {
                None
            } else {
                match regex::Regex::new(&cfg.matcher) {
                    Ok(re) => Some(re),
                    Err(e) => {
                        log::warn!(
                            "Hook matcher failed to compile; skipping: {} ({e})",
                            cfg.matcher,
                        );
                        return None;
                    }
                }
            };
            Some(CompiledHook {
                config: cfg.clone(),
                matcher,
            })
        })
        .collect();

    // Deduplicate by command string (first wins).
    let mut seen = std::collections::HashSet::new();
    hooks.retain(|h| seen.insert(h.config.command.clone()));
    hooks
}

/// Executes hook commands and aggregates results.
///
/// Holds one compiled list per lifecycle event; both share the same
/// execution/decision machinery and differ only in when they fire and what
/// the stdin payload carries.
pub struct HookRunner {
    pre: Vec<CompiledHook>,
    post: Vec<CompiledHook>,
    cwd: String,
}

impl HookRunner {
    /// Create a runner from pre/post hook configs. Invalid matchers are
    /// skipped with a warning.
    pub fn new(pre: &[HookConfig], post: &[HookConfig], cwd: &str) -> Self {
        Self {
            pre: compile(pre),
            post: compile(post),
            cwd: cwd.to_string(),
        }
    }

    /// Returns true if no hooks are configured at all.
    pub fn is_empty(&self) -> bool {
        self.pre.is_empty() && self.post.is_empty()
    }

    pub(super) fn applies_to(&self, tool_name: &str) -> bool {
        self.pre
            .iter()
            .chain(&self.post)
            .any(|hook| hook.matches(tool_name))
    }

    /// Run all matching PreToolUse hooks for the given tool call.
    pub async fn run_pre(&self, tool_name: &str, tool_input: &str) -> AggregateResult {
        let matching: Vec<&CompiledHook> =
            self.pre.iter().filter(|h| h.matches(tool_name)).collect();
        if matching.is_empty() {
            return AggregateResult::default();
        }
        let payload = build_payload(HookEvent::PreToolUse, tool_name, tool_input, None);
        self.execute(&matching, &payload, tool_input).await
    }

    /// Run all matching PostToolUse hooks for a completed tool call. The
    /// raw tool output is exposed to scripts as `tool_output` in the stdin
    /// payload.
    pub async fn run_post(
        &self,
        tool_name: &str,
        tool_input: &str,
        tool_output: &str,
    ) -> AggregateResult {
        let matching: Vec<&CompiledHook> =
            self.post.iter().filter(|h| h.matches(tool_name)).collect();
        if matching.is_empty() {
            return AggregateResult::default();
        }
        let payload = build_payload(
            HookEvent::PostToolUse,
            tool_name,
            tool_input,
            Some(tool_output),
        );
        self.execute(&matching, &payload, tool_input).await
    }

    async fn execute(
        &self,
        hooks: &[&CompiledHook],
        payload: &str,
        orig_input: &str,
    ) -> AggregateResult {
        let mut results = Vec::with_capacity(hooks.len());
        // Commands may depend on effects produced by earlier configured hooks.
        for hook in hooks {
            let result = self.run_one(&hook.config, payload).await;
            results.push((hook.config.clone(), result));
        }
        aggregate(&results, orig_input)
    }

    async fn run_one(&self, config: &HookConfig, payload: &str) -> HookResult {
        let timeout = config.timeout_duration();
        let tool_name = extract_tool_name_from_payload(payload);

        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(&config.command)
            .current_dir(&self.cwd)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("MORPHEUS_EVENT", payload_event(payload))
            .env("MORPHEUS_TOOL_NAME", &tool_name);

        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(error) => {
                log::warn!("Hook failed to execute: {} ({error})", config.command);
                return HookResult::default();
            }
        };
        #[cfg(unix)]
        let mut process_group = HookProcessGroup(child.id());

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let send_payload = async {
            if let Some(mut stdin) = stdin {
                let _ = stdin.write_all(payload.as_bytes()).await;
            }
        };

        // Bound the entire exchange, including a descendant holding a pipe
        // after the shell exits. Drain both pipes while writing the payload.
        let exchange = async {
            let ((), stdout, stderr) = tokio::join!(
                send_payload,
                read_hook_output(stdout),
                read_hook_output(stderr),
            );
            // Keep the group leader's PID reserved until its pipes close,
            // so a timeout only signals the group owned by this hook.
            (child.wait().await, stdout, stderr)
        };
        let (exit_code, stdout, stderr) = match tokio::time::timeout(timeout, exchange).await {
            Ok((Ok(status), stdout, stderr)) => {
                #[cfg(unix)]
                {
                    process_group.0 = None;
                }
                (status.code().unwrap_or(-1), stdout, stderr)
            }
            Ok((Err(error), ..)) => {
                log::warn!("Hook wait failed: {} ({error})", config.command);
                return HookResult::default();
            }
            Err(_) => {
                log::warn!("Hook timed out after {timeout:?}: {}", config.command);
                return HookResult::default();
            }
        };
        match exit_code {
            0 => parse_stdout(&stdout),
            2 => {
                let reason = if stderr.trim().is_empty() {
                    "blocked by hook".to_string()
                } else {
                    stderr.trim().to_string()
                };
                HookResult {
                    decision: HookDecision::Deny,
                    reason,
                    ..Default::default()
                }
            }
            HALT_EXIT_CODE => {
                let reason = if stderr.trim().is_empty() {
                    "turn halted by hook".to_string()
                } else {
                    stderr.trim().to_string()
                };
                HookResult {
                    decision: HookDecision::Deny,
                    halt: true,
                    reason,
                    ..Default::default()
                }
            }
            _ => {
                log::warn!("Hook failed with non-blocking error: exit={exit_code} stderr={stderr}");
                HookResult::default()
            }
        }
    }
}

async fn read_hook_output(pipe: Option<impl tokio::io::AsyncRead + Unpin>) -> String {
    let mut output = String::new();
    if let Some(mut pipe) = pipe {
        let _ = pipe.read_to_string(&mut output).await;
    }
    output
}

#[cfg(unix)]
struct HookProcessGroup(Option<u32>);

#[cfg(unix)]
impl Drop for HookProcessGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            // SAFETY: the child was spawned as leader of its own process group.
            // A negative PID targets that group so the hook's descendants exit.
            unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
        }
    }
}

// ── Payload ─────────────────────────────────────────────────────────────────

/// Extract the tool name from a JSON payload string.
fn extract_tool_name_from_payload(payload: &str) -> String {
    serde_json::from_str::<serde_json::Value>(payload)
        .ok()
        .and_then(|v| v.get("tool_name").cloned())
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

/// Build the JSON payload piped to hook commands via stdin. `tool_output`
/// is present only for post-execution events.
fn build_payload(
    event: HookEvent,
    tool_name: &str,
    tool_input: &str,
    tool_output: Option<&str>,
) -> String {
    let tool_input_val: serde_json::Value =
        serde_json::from_str(tool_input).unwrap_or(serde_json::json!({}));
    let mut payload = serde_json::json!({
        "event": event.name(),
        "tool_name": tool_name,
        "tool_input": tool_input_val,
    });
    if let Some(output) = tool_output {
        payload["tool_output"] = serde_json::Value::String(output.to_string());
    }
    payload.to_string()
}

/// Event name carried inside a payload (used for `MORPHEUS_EVENT`).
fn payload_event(payload: &str) -> String {
    serde_json::from_str::<serde_json::Value>(payload)
        .ok()
        .and_then(|v| v.get("event").cloned())
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| HookEvent::PreToolUse.name().to_string())
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn hook_io_yields_to_the_turn_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let script = r#"cat > payload; while [ ! -f release ]; do sleep 0.01; done; printf '%s' '{"decision":"allow"}'"#;
        let config = HookConfig {
            name: "wait for runtime".into(),
            matcher: String::new(),
            command: script.into(),
            timeout: Some(3),
        };
        let runner = HookRunner::new(&[], &[config], dir.path().to_str().unwrap());
        let payload = "x".repeat(128 * 1024);
        let release = async {
            tokio::task::yield_now().await;
            tokio::fs::write(dir.path().join("release"), "")
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(runner.run_post("fs_read", "{}", &payload), release);
        assert_eq!(result.decision, HookDecision::Allow);
        let received = tokio::fs::read(dir.path().join("payload")).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&received).unwrap();
        assert_eq!(json["tool_output"], payload);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_covers_pipes_held_after_the_hook_shell_exits() {
        let dir = tempfile::tempdir().unwrap();
        let config = HookConfig {
            name: "background descendant".into(),
            matcher: String::new(),
            command: "sleep 5 & printf '%s' '{\"decision\":\"allow\"}'".into(),
            timeout: Some(1),
        };
        let runner = HookRunner::new(&[config], &[], dir.path().to_str().unwrap());
        let result = tokio::time::timeout(Duration::from_secs(3), runner.run_pre("fs_read", "{}"))
            .await
            .expect("descendant must not hold the hook open");
        assert_eq!(result.decision, HookDecision::None);
    }

    #[test]
    fn aggregate_empty() {
        let agg = aggregate(&[], "{}");
        assert_eq!(agg.decision, HookDecision::None);
        assert!(!agg.halt);
        assert_eq!(agg.hook_count, 0);
    }

    #[test]
    fn aggregate_allow_wins_over_none() {
        let results = vec![
            (
                HookConfig {
                    name: "a".into(),
                    matcher: String::new(),
                    command: "true".into(),
                    timeout: None,
                },
                HookResult {
                    decision: HookDecision::None,
                    ..Default::default()
                },
            ),
            (
                HookConfig {
                    name: "b".into(),
                    matcher: String::new(),
                    command: "true".into(),
                    timeout: None,
                },
                HookResult {
                    decision: HookDecision::Allow,
                    ..Default::default()
                },
            ),
        ];
        let agg = aggregate(&results, "{}");
        assert_eq!(agg.decision, HookDecision::Allow);
    }

    #[test]
    fn aggregate_deny_wins_over_allow() {
        let results = vec![
            (
                HookConfig {
                    name: "a".into(),
                    matcher: String::new(),
                    command: "true".into(),
                    timeout: None,
                },
                HookResult {
                    decision: HookDecision::Allow,
                    ..Default::default()
                },
            ),
            (
                HookConfig {
                    name: "b".into(),
                    matcher: String::new(),
                    command: "true".into(),
                    timeout: None,
                },
                HookResult {
                    decision: HookDecision::Deny,
                    reason: "blocked".into(),
                    ..Default::default()
                },
            ),
        ];
        let agg = aggregate(&results, "{}");
        assert_eq!(agg.decision, HookDecision::Deny);
        assert_eq!(agg.reason, "blocked");
    }

    #[test]
    fn aggregate_halt_is_sticky() {
        let results = vec![
            (
                HookConfig {
                    name: "a".into(),
                    matcher: String::new(),
                    command: "true".into(),
                    timeout: None,
                },
                HookResult {
                    decision: HookDecision::Allow,
                    ..Default::default()
                },
            ),
            (
                HookConfig {
                    name: "b".into(),
                    matcher: String::new(),
                    command: "true".into(),
                    timeout: None,
                },
                HookResult {
                    halt: true,
                    reason: "stop".into(),
                    ..Default::default()
                },
            ),
        ];
        let agg = aggregate(&results, "{}");
        assert!(agg.halt);
        assert_eq!(agg.reason, "stop");
    }

    #[test]
    fn parse_stdout_empty() {
        let r = parse_stdout("");
        assert_eq!(r.decision, HookDecision::None);
    }

    #[test]
    fn parse_stdout_allow() {
        let r = parse_stdout(r#"{"decision": "allow"}"#);
        assert_eq!(r.decision, HookDecision::Allow);
    }

    #[test]
    fn parse_stdout_deny_with_reason() {
        let r = parse_stdout(r#"{"decision": "deny", "reason": "nope"}"#);
        assert_eq!(r.decision, HookDecision::Deny);
        assert_eq!(r.reason, "nope");
    }

    #[test]
    fn shallow_merge_basic() {
        let base = r#"{"a": 1, "b": 2}"#;
        let patch = r#"{"b": 3, "c": 4}"#;
        let merged = shallow_merge(base, patch).unwrap();
        let val: serde_json::Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(val["a"], 1);
        assert_eq!(val["b"], 3);
        assert_eq!(val["c"], 4);
    }

    #[test]
    fn runner_deduplicates_by_command() {
        let pre = [
            HookConfig {
                name: "a".into(),
                matcher: String::new(),
                command: "echo allow".into(),
                timeout: None,
            },
            HookConfig {
                name: "b".into(),
                matcher: String::new(),
                command: "echo allow".into(), // duplicate
                timeout: None,
            },
        ];
        let runner = HookRunner::new(&pre, &[], "/tmp");
        assert_eq!(runner.pre.len(), 1);
    }

    #[test]
    fn runner_keeps_events_separate() {
        let pre = [HookConfig {
            name: "bash-only".into(),
            matcher: "bash".into(),
            command: "echo bash".into(),
            timeout: None,
        }];
        let post = [HookConfig {
            name: "reads".into(),
            matcher: "^fs_read$".into(),
            command: "echo reads".into(),
            timeout: None,
        }];
        let runner = HookRunner::new(&pre, &post, "/tmp");

        // Pre hooks never fire for post events and vice versa: matching is
        // scoped to the event's own list.
        assert!(runner.pre[0].matches("bash_run"));
        assert!(!runner.post[0].matches("bash_run"));
        assert!(runner.post[0].matches("fs_read"));
    }
}
