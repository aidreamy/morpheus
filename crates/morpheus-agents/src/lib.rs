//! Sub-agent integration: the ACP client, session state and event streams.
//!
//! This crate owns everything the Morpheus agent panel needs to drive
//! sub-agents: the `subagent_call` tool schema ([`SubAgent`]), the ACP client
//! that runs an external harness turn ([`acp`]), the typed event stream both
//! sub-agent flavors emit ([`events`], [`internal`]) and the display-only
//! reducer over it ([`activity`], [`turn_end`]), the review severity DSL
//! ([`severity`]) and the persisted per-agent model picks ([`model_picks`]).
//!
//! The model sees a single `subagent_call` tool, but the harness dispatches
//! it to two implementations (see [`SubAgent`]): an external agent harness,
//! with agent message chunks streamed in real time - only the LAST message
//! (post-tool-calls) becomes the returned report (see [`closure`]) - or,
//! when `agent` is omitted/empty, an internal agent (a nested harness that
//! reports only its final answer).
//!
//! External harnesses are driven through the
//! [Agent Client Protocol (ACP)](https://agentclientprotocol.com/) as a full
//! client turn (initialize → `session/new` or `session/resume` →
//! `session/prompt`), except OpenCode, whose own server is used natively (see
//! [`opencode`]) - the caller's API is identical either way.
//!
//! Two turn behaviors apply to the external path:
//!
//! - **Session resume by default** (Phase 4): the agent's most recent ACP
//!   session is reused on the next call (`continue_session`, omitted =
//!   resume), keeping the sub-agent's context across calls; `false` starts
//!   a brand-new session. A failed or timed-out turn stores nothing.
//! - **Cancellation** (Phase 5): the agent loop's shared stop flag is raced
//!   against the prompt await - a trigger sends `session/cancel` and the
//!   turn ends with the agent's own `StopReason::Cancelled`, preserving the
//!   output streamed so far.
//!
//! # Supported agents
//!
//! Each agent must speak ACP over stdio - the protocol contract replaces the
//! fragile per-CLI flag scraping. See [`acp::ACP_AGENTS`] for the registry.
//! Agents without ACP support are not registered.
//!
//! OpenCode is the exception: it also ships a documented HTTP server, and
//! [`opencode`] drives it natively (real tool names and diffs, todo plan,
//! token usage, command execution, model catalog, server-side abort and
//! resume). The ACP entry stays registered as the transport used when the
//! native path is disabled.
//!
//! | Name | ACP invocation |
//! |------|----------------|
//! | `gemini` | `gemini --experimental-acp` |
//! | `goose` | `goose acp` |
//! | `opencode` | native `opencode serve` session (see [`opencode`]; falls back to `opencode acp` when native is disabled) |
//! | `kilo` | `kilo acp` |
//! | `cline` | `cline --acp` |
//! | `devin` | `devin acp` |
//! | `claude` | `npx -y @agentclientprotocol/claude-agent-acp@latest` (official adapter) |
//! | `codex` | `npx -y @agentclientprotocol/codex-acp@latest` (official adapter) |
//! | `copilot` | `copilot --acp` |
//! | `qwen` | `qwen --acp` |

pub mod acp;
/// The sub-agent activity reducer: display state over the typed event
/// stream (the chronological mini-chat transcript one sub-agent session
/// shows while its turn runs, and the transcript its turn seals). Every
/// surface that shows an agent conversation shares this one reducer.
pub mod activity;
/// The turn's final-message accumulator: which streamed text is the report
/// the caller receives (the ACP analogue of the internal harness's
/// `ContextItem::Closure`). Market-standard contract: only the LAST message
/// returns to the parent; earlier narration stays in the live timeline.
pub mod closure;
/// Typed event stream mapped from the ACP `session/update` notifications:
/// the backend foundation for the TUI sub-agent box (Phase 3).
pub mod events;
/// Synthesis of typed events for the INTERNAL sub-agent (a nested harness):
/// maps the nested loop's plain event stream to the same
/// [`events::SubagentEvent`] stream the external ACP path emits, so both
/// sub-agent flavors render identically in the TUI box.
pub mod internal;
pub mod inventory;
pub mod model_picks;
/// Native OpenCode integration through `opencode serve` (its own documented
/// HTTP + SSE API) instead of the generic ACP translation. [`acp::call`],
/// [`acp::open_session`], [`acp::session_snapshot`] and [`acp::replay`]
/// route to it transparently when the agent is OpenCode and its CLI is
/// installed; see [`opencode`] for the layout and the escape hatch.
pub mod opencode;
/// Brand palettes of the supported ACP sub-agents, for the TUI to paint
/// each agent with its own logo colors. Pure RGB triples, no TUI
/// dependency - see [`palette`].
pub mod palette;
/// Kernel-pinned filesystem sandbox for the ACP `fs/*` handlers (Unix only;
/// other platforms use the validate-then-serve fallback in [`acp`]).
#[cfg(unix)]
pub mod sandbox;
/// Severity DSL for code-review reports: the `code_review` prompt contract
/// (`<!-- severity: ... -->` header) and its extraction. The header tints
/// the sub-agent box green/orange/red (the wire's middle value stays named
/// `yellow`; only the rendered color is orange) and is never rendered.
pub mod severity;
/// How one sub-agent turn ended: the vocabulary the event stream's readers
/// share - the report block, the coworker registry and the activity
/// reducer's turn-closing interface ([`activity::SubagentActivity`]).
pub mod turn_end;
pub mod types;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

pub use types::{SubAgentCallInput, SubAgentCallOutput};

/// MCP Tool description: name, description, and inputSchema as a JSON value.
///
/// Structural twin of `morpheus_tools::ToolDescription`: this crate stays
/// independent of the tools crate, and both crates describe tools with the
/// same [MCP Tool schema](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)
/// shape so a caller can pass either straight to an rmcp server.
pub type ToolDescription = serde_json::Value;

/// Tool for calling sub-agents.
///
/// A SINGLE visible tool dispatches to two implementations - the model
/// sees only one: an external ACP agent harness when `agent` is provided,
/// or an internal agent (a nested harness: fresh empty context,
/// auto-approve, no persistence, final report only) when `agent` is omitted
/// or empty. The harness routes the call; this struct owns the visible
/// schema, the optional description `note` (see [`set_note`](Self::set_note)),
/// and the cross-call memory: the last input message (retry support) and
/// the last ACP session id per agent (Phase 4 session resume).
///
/// Each instance keeps the last input message sent to a sub-agent, so a
/// retry after a failed call does not require re-writing the whole prompt,
/// plus the last ACP session id per agent name, so the next call with
/// `continue_session` (the default) resumes that session. The harness
/// creates one instance per agent loop, so neither ever leaks across
/// sessions and no explicit `clean()` is needed.
pub struct SubAgent {
    /// MCP Tool description for `call`.
    pub description_call: ToolDescription,
    /// Optional informational chunk interpolated naturally into the tool
    /// description (see [`set_note`](Self::set_note)).
    note: String,
    /// Last input message sent to a sub-agent in this session, reused when
    /// a call omits `input`.
    last_input: Mutex<Option<String>>,
    /// Sequence numbers of INFERRED code-review descriptions
    /// ([`Self::resolve_description`]): keeps `code-review-01`,
    /// `code-review-02`, ... unique across the session so parallel review
    /// subagents stay distinguishable in the right-panel list.
    inferred_reviews: Mutex<HashSet<usize>>,
    /// Last ACP session id per agent name (Phase 4): the session each
    /// harness returned from `session/new`, resumed by the next call with
    /// `continue_session` (the default) so the sub-agent keeps its context
    /// across calls. Failed turns store nothing - a session whose
    /// turn errored is not trusted.
    ///
    /// Behind an `Arc` so a BACKGROUND turn (spawned detached on the
    /// process-wide runtime, long after this dispatcher's borrow ends) can
    /// still record the session id its harness returned. The inner `Mutex`
    /// keeps every other access pattern unchanged.
    ///
    /// Concurrency invariant: the read-then-store-after-await pattern in
    /// the dispatch layer is safe because tool dispatch is sequential per
    /// agent loop and each harness owns its own `SubAgent` - a parallel
    /// dispatch change would need its own synchronization here. Background
    /// turns are the one deliberate exception: exactly ONE detached task
    /// stores per spawned turn (the store happens once, at turn end), and
    /// the dispatch path's busy guard (`background::running_task_for`)
    /// rejects a second background spawn for the same agent while one is
    /// running, so two turns never share (and interleave in) one remote
    /// session.
    last_session: Arc<Mutex<HashMap<String, String>>>,
}

impl Default for SubAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl SubAgent {
    /// The inferred description label for the Nth code-review subagent
    /// (`code-review-01`, `code-review-02`, ...): the label a review call
    /// shows in the right-panel list when it omitted `description` (the
    /// harness numbers its own inferences; the TUI reconstructs the label
    /// for persisted windows from the queue position).
    #[must_use]
    pub fn inferred_review_label(n: usize) -> String {
        format!("code-review-{n:02}")
    }

    /// Create a new `SubAgent` with a tool description tailored to
    /// only the ACP agent harnesses that are actually installed in PATH.
    /// Detection runs once per process (cached by `detect_installed()`).
    #[must_use]
    pub fn new() -> Self {
        Self {
            description_call: Self::build_tool_description(""),
            note: String::new(),
            last_input: Mutex::new(None),
            inferred_reviews: Mutex::new(HashSet::new()),
            last_session: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Set an informational chunk that is interpolated NATURALLY into the
    /// tool description (inside the description prose - not prepended as a
    /// notice). The harness uses this to tell the model that omitting
    /// `agent` routes the call to an internal agent instead of an external
    /// ACP harness.
    ///
    /// Rebuilds [`Self::description_call`] with the new chunk; an empty
    /// chunk keeps the original description byte-for-byte.
    pub fn set_note(&mut self, note: impl Into<String>) {
        self.note = note.into().trim().to_string();
        self.description_call = Self::build_tool_description(&self.note);
    }

    /// Build the full tool description (prose + input schema), tailoring the
    /// agent list to the ACP harnesses actually installed in PATH, and
    /// interpolating the given `note` into the description's natural flow.
    ///
    /// # Panics
    ///
    /// Panics if an agent returned by [`acp::all_agent_names`] is not present
    /// in either the built-in table or the user-registered registry. This is
    /// a logic invariant - the name list only returns registered agents.
    #[allow(clippy::expect_used, clippy::format_collect)]
    fn build_tool_description(note: &str) -> ToolDescription {
        // Installation is cached for built-ins and checked on demand for
        // user registrations; every name here exists in the registries.
        let registered = acp::all_agent_names();
        let installed: Vec<&str> = registered
            .iter()
            .copied()
            .filter(|name| {
                acp::detect_installed().contains(name) || acp::custom_agent_installed(name)
            })
            .collect();

        // The note lands as the tail of the FIRST paragraph, so it reads as
        // part of the instructions ("...return its output. When the `agent`
        // argument is omitted or empty, ...") instead of a prepended notice.
        // An empty note reproduces the original text exactly.
        let note = if note.is_empty() {
            String::new()
        } else {
            format!(" {note}")
        };
        let common = format!(
            "Call a supported agent ACP harness with the given input message and \
             return its output.{note}\n\
             `input` is optional: if omitted, the last message sent to a \
             sub-agent in this session is reused automatically, so a failed \
             call can be retried without re-writing the prompt. If no \
             sub-agent has been called yet, an error is returned."
        );
        let usage = "## When to use\n\
                     - Use `subagent_call` with `agent` (and optionally `input`) \
                     to delegate a task to another agent ACP harness.\n\
                     - Omit `input` to reuse the last message sent to a sub-agent.\n\
                     - Consecutive calls to the same agent resume that agent's \
                     most recent session by default, keeping its context (ideal \
                     for review/iteration follow-ups). Pass `continue_session: \
                     false` when the new task is unrelated and needs clean context.\n\
                     - Omit `agent` (or pass an empty string) to call the internal \
                     agent instead of an external ACP harness.\n\
                     - Sub-agent calls run in the BACKGROUND: the call returns a \
                     `task_id` immediately and the final report is delivered later as \
                     an automated completion notification. Query progress with \
                     `subagent_status`. Keep spawns focused: prefer 3–5 parallel \
                     sub-agents.\n\
                     - Use `bash_run` for regular shell commands. \
                     These are separate tools with different purposes.";
        // `run_in_background` was removed from the tool description (the
        // argument no longer exists). Kept commented for easy restore.
        // - Set `run_in_background: true` to spawn the sub-agent without
        // blocking: the call returns a `task_id` immediately and the final
        // report is delivered later as an automated completion notification.
        // Query progress with `subagent_status`. Keep background spawns
        // focused: prefer 3–5 parallel sub-agents, and use the synchronous
        // mode when you need the result before continuing.

        let description = if installed.is_empty() {
            // No agents installed - the LLM will see this and likely
            // avoid calling the tool, but the error message is helpful.
            format!(
                "{common}\n\
                 ## Supported agents\n\
                 (None detected - install one of the ACP-capable agents \
                  (gemini, goose, opencode, kilo, claude, codex) and restart morpheus.)\n\
                 {usage}"
            )
        } else {
            // Two ALIGNED columns - agent name, then its launch line - no
            // markdown backticks: the width is the longest name in the
            // list, so every invocation starts on the same column.
            let name_w = installed.iter().map(|name| name.len()).max().unwrap_or(0);
            let agents_desc = installed
                .iter()
                .map(|name| {
                    let entry = acp::find_agent(name).expect("installed agent must be registered");
                    let invocation = entry.invocation();
                    format!("- {name:<name_w$}  {invocation}\n", name_w = name_w)
                })
                .collect::<String>();

            format!(
                "{common}\n\
                 ## Supported agents\n\
                 {agents_desc}\n\
                 {usage}"
            )
        };

        let enum_values: Vec<serde_json::Value> = if installed.is_empty() {
            // Even with no agents detected, keep the full enum so the
            // LLM can still attempt the tool if we missed one.
            acp::all_agent_names()
                .iter()
                .map(|name| serde_json::Value::String((*name).to_string()))
                .collect()
        } else {
            installed
                .iter()
                .map(|n| serde_json::Value::String(n.to_string()))
                .collect()
        };

        serde_json::json!({
            "name": "subagent_call",
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent": {
                        "type": "string",
                        "description": "The agent ACP harness to call. Optional: if omitted (or empty), an internal agent with an empty context runs the task instead and returns only its final report.",
                        "enum": enum_values,
                    },
                    "input": {
                        "type": "string",
                        "description": "The message to send to the sub-agent as input. Optional: if omitted (or empty), the last message sent to a sub-agent in this session is reused automatically, so a failed call can be retried without re-writing the prompt. If no sub-agent has been called yet, an error is returned.",
                    },
                    "description": {
                        "type": "string",
                        "description": "Short task description for the subagent list entry in the right panel (`agent description tool spinner`). Use 1 to 3 words. For code review subagents, the task description is optional but recommended; for other tasks, it is required.",
                    },
                    "code_review": {
                        "type": "boolean",
                        "description": "Set to true when the task is a CODE REVIEW. The sub-agent's final report then starts with a `<!-- severity: green|yellow|red -->` header consumed by the client: it tints the sub-agent box (green = at most cosmetic details, yellow = minor issues / bad practice, red = something critical found). Ignored for non-review tasks. Optional, defaults to false.",
                    },
                    "continue_session": {
                        "type": "boolean",
                        "description": "Resume the agent's most recent session, keeping its context (default). Set false to start a brand-new session when the new task is unrelated and needs clean context.",
                    },
                    // `run_in_background` was removed from the schema: calls
                    // are now always background by default. Kept commented for
                    // easy restore.
                    // "run_in_background": {
                    //     "type": "boolean",
                    //     "description": "Set true to spawn the sub-agent WITHOUT blocking: the call returns a task_id immediately and the final report is delivered later as an automated completion notification. Query progress with the subagent_status tool. Omitted or false (default): the call blocks until the sub-agent finishes and returns its report directly.",
                    // },
                },
                "required": [],
            },
        })
    }

    /// Resolve the effective task description for a subagent list entry.
    ///
    /// Non-empty `description` values pass through. When omitted (or empty)
    /// a CODE REVIEW call infers `"{agent} code-review-{n}"` - `n` is the
    /// count of already-inferred descriptions this session, so parallel or
    /// sequential review subagents stay distinguishable. Non-review calls
    /// get an error: without a description the right-panel list entry
    /// carries no information about what the subagent is doing.
    ///
    /// # Errors
    ///
    /// Returns an error when a non-code-review call omits the description.
    #[allow(clippy::unwrap_used)]
    pub fn resolve_description(
        &self,
        description: Option<String>,
        code_review: bool,
    ) -> Result<String, String> {
        if let Some(text) = description {
            let text = text.trim().to_string();
            if !text.is_empty() {
                return Ok(text);
            }
        }
        if code_review {
            // Count only INFERRED descriptions, so explicitly named review
            // subagents do not advance the sequence. The agent name is NOT
            // part of the inferred text: the list entry prepends it.
            let n = self.inferred_reviews.lock().unwrap().len() + 1;
            self.inferred_reviews.lock().unwrap().insert(n);
            Ok(Self::inferred_review_label(n))
        } else {
            Err(
                "subagent_call requires a 'description' argument for non-code-review \
                 tasks: a short summary of the work the sub-agent is doing (shown in \
                 the right-panel subagent list)."
                    .to_string(),
            )
        }
    }

    /// Resolve the effective input message for a sub-agent call.
    ///
    /// When `input` is provided (and non-empty), it is stored as the last
    /// message sent to a sub-agent in this session and returned. When
    /// omitted, the stored message is reused so the calling agent does not
    /// have to re-write a long prompt after a failed call.
    ///
    /// # Errors
    ///
    /// Returns an error if `input` is omitted and no message is stored yet
    /// (i.e. no sub-agent has been called in this session).
    ///
    /// # Panics
    ///
    /// Panics if the internal mutex is poisoned (only possible if another
    /// thread panicked while holding the lock).
    #[allow(clippy::unwrap_used)]
    pub fn resolve_input(&self, input: Option<String>) -> Result<String, String> {
        match input {
            Some(text) => {
                let text = text.trim().to_string();
                if text.is_empty() {
                    self.stored_input()
                } else {
                    *self.last_input.lock().unwrap() = Some(text.clone());
                    Ok(text)
                }
            }
            None => self.stored_input(),
        }
    }

    /// Return the stored last input message, or an error explaining that
    /// there is no message in sub-agent storage yet.
    fn stored_input(&self) -> Result<String, String> {
        self.last_input.lock().unwrap().clone().ok_or_else(|| {
            "subagent_call was called without an 'input' argument, but there is \
                 no stored sub-agent message in this session yet. Provide an 'input' \
                 argument to send the first message."
                .to_string()
        })
    }

    /// Store the ACP session id a harness returned for `agent` (Phase 4).
    ///
    /// Only successful turns are stored: a failed or timed-out turn leaves
    /// the previous id untouched (so `None` from [`stored_session`] makes
    /// the next call open a fresh session, and an older id that a failed
    /// turn ran on is retried on the next default call - a stale one
    /// self-heals via the `session/new` fallback in
    /// [`open_or_resume_session`]).
    #[allow(clippy::unwrap_used)]
    pub fn store_session(&self, agent: &str, session_id: String) {
        self.last_session
            .lock()
            .unwrap()
            .insert(agent.to_string(), session_id);
    }

    /// Cloneable recorder of the ACP session map, for BACKGROUND turns.
    ///
    /// A background `subagent_call` spawns a detached task and returns
    /// immediately, so it cannot call [`Self::store_session`] after the
    /// (much later) turn ends - the dispatcher borrow is long gone. The
    /// detached task keeps this handle and records the session id at turn
    /// end, exactly where the synchronous path would. Sharing the same
    /// `Arc<Mutex<..>>` keeps background and synchronous bookkeeping in ONE
    /// map, so `resume_id` sees both.
    #[must_use]
    pub fn session_recorder(&self) -> Arc<Mutex<HashMap<String, String>>> {
        Arc::clone(&self.last_session)
    }

    /// The session id to resume for `agent`, when `continue_session` is
    /// requested and one is stored. `None` → the caller opens a fresh
    /// session (first call for this agent, or no id has ever been stored -
    /// failed turns do not clear a previously stored id).
    #[allow(clippy::unwrap_used)]
    pub fn stored_session(&self, agent: &str) -> Option<String> {
        self.last_session.lock().unwrap().get(agent).cloned()
    }

    /// The `resume` argument for [`acp::call`](crate::acp::call):
    /// the stored session id when `continue_session` is requested
    /// (resume-by-default), `None` for the opt-out (`continue_session:
    /// false`) or when nothing is stored yet. Keeping the flag→id decision
    /// here makes the opt-out mapping unit-testable; the dispatch layer
    /// just forwards the result.
    #[allow(clippy::unwrap_used)]
    pub fn resume_id(&self, agent: &str, continue_session: bool) -> Option<String> {
        if continue_session {
            self.stored_session(agent)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod test;
