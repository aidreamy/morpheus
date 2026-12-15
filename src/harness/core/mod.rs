use super::context;
use super::{agent_coworkers, background, guardrails, hooks, queued_input};
use super::{checkup, events};
#[allow(unused_imports)]
pub(crate) use loop_state::result_is_useless;
// Test-only re-export: the `harness::test` modules are siblings of `core`,
// so they cannot reach the private `guards` module to name a `ResumeCause`.
// Production code refers to it as `super::guards::ResumeCause` directly.
#[cfg(test)]
pub(crate) use guards::ResumeCause;
// Public re-exports: the TUI's idle wake sends the SAME pending-todos message
// the harness's natural-stop gate resumes a report-owing turn with - one
// source, two surfaces (see `guards::todo_rerun_message`).
#[allow(unused_imports)]
use super::context::error_catalog_window;
use super::context::{ContextManager, MAX_CONTEXT_TOKENS, MapRequest, RunOutcome};
use super::correction_memory::CorrectionMemory;
use super::tools;
use super::tools::MorpheusTools;
use super::tools::Tools as _;
use super::tools::{is_tool_disabled, write_single_tool};
use crate::mcp::{McpConfig, McpManager};
#[cfg(test)]
use aiface::NativeToolCall;
#[cfg(test)]
use aiface::connector::ChatMessage;
use aiface::connector::{ClaudeThinkingBlock, Connector, ToolCallMode};
pub use guards::{todo_rerun_message, todo_rerun_open_items};
use morpheus_sdk::extract_action::ToolCallData;
#[cfg(test)]
use morpheus_sdk::extract_action::ToolSchema;
use morpheus_tools::TOOL_FORMAT;
use morpheus_tools::lsp::Lsp;
use std::collections::{HashSet, VecDeque};
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use tokio::time::Duration;
pub(crate) use tool_routing::{is_manager_blocked_bash, is_manager_restricted};
pub use types::{ManualCompactionOutcome, Mode, StreamEvent};

mod types;

mod agent_loop;
mod build;
mod capabilities;
#[cfg(test)]
#[path = "../test/checkpoint_output.rs"]
mod checkpoint_output;
mod compaction;
mod computer_timing;
mod dispatch;
mod extraction;
mod guards;
mod limits;
mod loop_state;
mod map_reduce;
#[cfg(test)]
#[path = "../test/map_reduce_test.rs"]
mod map_reduce_test;
#[cfg(test)]
mod mock_support;
mod parallel;
mod prefix_cache;
mod prompt_context;
mod prompts;
mod snapshots;
mod stream;
mod subagent;
#[path = "../summarization.rs"]
mod summarization;
#[cfg(test)]
#[path = "../test/summary_failure_loop.rs"]
mod summary_failure_loop;
mod tool_catalog;
mod tool_routing;

#[allow(unused_imports)]
use compaction::MAX_COMPACTION_RETRIES;
#[allow(unused_imports)]
pub(crate) use compaction::annotate_summary_tool_set;
#[cfg(not(test))]
use compaction::discovered_context_window;
pub use compaction::wait_for_stop_signal;
use compaction::{
    CompactionErr, MAP_CONCURRENCY, MIN_SUMMARY_OUTPUT_HEADROOM, compaction_retry_backoff,
    looks_like_argument_error,
};

use prefix_cache::PrefixCacheProbe;
pub use tool_catalog::HarnessTool;
use tool_catalog::{PromptSystem, build_lsp, default_harness_tools};

pub(crate) use limits::{
    CONTEXT_WINDOW_MARKER, IMAGE_UNSUPPORTED_MARKER, INTERRUPTED_MARKER, ITERATION_RENEWALS,
    MAX_ITERATIONS, SUBAGENT_BLOCKED_TOOLS,
};
// Test-only: the veto-budget pin counts against this bound (the lib itself
// reads it from `limits::` directly), so the re-export must not exist in a
// production build - there it is an unused import.
#[cfg(test)]
pub(crate) use limits::{CHECKUP_VETO_BUDGET, TOOL_LOOP_RECOVERY_PROMPT};
use limits::{LOOP_DETECTION_WINDOW_SIZE, MAX_TOOL_RETRIES, SUBAGENT_INTERNAL_NOTE};
pub use prompts::{
    INSTRUCTIONS_ASK, INSTRUCTIONS_BUILD, INSTRUCTIONS_BUILD_BASE, INSTRUCTIONS_BUILD_SELF_REVIEW,
    INSTRUCTIONS_MANAGER, INSTRUCTIONS_SUBAGENT, INSTRUCTIONS_YOLO, INSTRUCTIONS_YOLO_BASE,
    INSTRUCTIONS_YOLO_CWD,
};

#[allow(clippy::struct_field_names)]
pub struct Harness {
    connector: Connector,
    /// MCP connections of this session. Owns every client; a failing server
    /// degrades to a `Failed` snapshot and never aborts the others. Not
    /// `Send` (like the prototype's clients), so the harness stays on the
    /// agent thread (`std::thread::spawn` + `block_on` in the TUI).
    mcp: McpManager,
    /// Registered MCP servers to connect. Populated via
    /// [`Self::with_mcp_config`] from the TUI's `Setup.mcp`.
    mcp_config: McpConfig,
    header_context: String,
    external_agent_cards: Option<String>,
    system_prompts: Vec<PromptSystem>,
    harness_tools: Vec<HarnessTool>,
    morpheus_tools: Option<MorpheusTools>,
    /// Image payload drained from the last Tier-1 dispatch (a
    /// `computer_screenshot`'s PNG, as base64 `ImageBlock`s). Consumed by
    /// [`Self::push_tool_history`] when it records that dispatch's result;
    /// dropped on any other path (hook halt, stop, MCP fallback), so the
    /// bytes can never leak onto a later tool result.
    pending_images: Vec<aiface::connector::ImageBlock>,
    /// Images attached to the CURRENT user turn (transport-only). Moved into
    /// `context_manager.user_images` at loop start.
    pub(crate) user_images: Vec<aiface::connector::ImageBlock>,
    mode: Mode,
    /// Override for the mode-based base instructions (see
    /// [`Self::with_instructions`]). The internal sub-agent uses its own
    /// prompt so it never inherits the main agent's review-loop mandate.
    instructions: Option<&'static str>,
    /// Shared stop signal from the TUI, checked during streaming.
    stop_signal: Option<Arc<AtomicBool>>,
    /// Event channel for streaming reasoning/thinking tokens to the TUI.
    /// Set by [`run_agent_loop`](Self::run_agent_loop); the stream loop uses
    /// it to emit [`HarnessEvent::Reasoning`] live while the model thinks.
    reasoning_tx: Option<tokio::sync::mpsc::UnboundedSender<super::events::HarnessEvent>>,
    /// Claude extended-thinking blocks captured from the CURRENT stream's
    /// final chunk (the turn ended with a tool call). Taken by
    /// [`Self::push_tool_history`] and attached to the tool-call turn so the
    /// follow-up request can replay them verbatim (the Anthropic API
    /// validates the signature and rejects missing blocks with 400). Reset at
    /// the start of every stream.
    pending_thinking_blocks: Vec<ClaudeThinkingBlock>,
    /// To stop the agent loop.
    pub(crate) stop: bool,
    /// Reasoning deltas accumulated for the CURRENT stream attempt. Cleared
    /// at every stream start and by a mid-stream reset, and recorded with the
    /// attempt's context item (`add_assistant_with_reasoning`) so a restored
    /// session rehydrates the thinking blocks. DISPLAY-ONLY payload - see
    /// `ContextItem::Assistant::reasoning`.
    attempt_reasoning: String,
    tool_issuer: VecDeque<ToolCallData>,
    /// Routing identity of the call currently being dispatched: set at the
    /// top of [`Self::dispatch_next`] (the SAME per-call ref the
    /// `ToolCall` event carries), read by the sub-agent dispatch arms to
    /// stamp every stream/report event. Cleared after the dispatch returns.
    /// Parallel sub-agent calls (same CLI or different) each hold a UNIQUE
    /// ref, so the TUI can pair a window's input echo with ITS OWN stream
    /// and report - the last-Running-window guess could cross-pair them.
    active_call_ref: Option<String>,
    /// The CURRENT loop's queued-input handle (`None` outside a running
    /// loop). Set at every `run_agent_loop*` entry so a blocking dispatch
    /// arm (the `agents_call` wait) can wake when the user queues a message
    /// - the queue belongs to the LOOP, not the harness, and a harness
    /// reused across loops must never read a previous loop's queue.
    loop_queued_input: Option<queued_input::QueuedInput>,
    /// Internal worker with its own background scope and no coworker access.
    nested: bool,
    /// Which loop this harness drives for the /agents coworker bridge
    /// ([`super::agent_coworkers::MAIN`] for the normal chat loop,
    /// [`super::agent_coworkers::PANE`] for the split's Morpheus pane loop). Tags
    /// every `agents_call` request so a background report is drained ONLY
    /// by the loop that asked for it - the two loops never run
    /// concurrently (the `/agents` gate refuses to open while the main
    /// loop works), but a delivery can outlive its requester's turn.
    coworkers_requester: &'static str,
    /// The registry id of the /agents coworker this harness itself runs in
    /// (`Some("morpheus")`, `Some("morpheus#2")`, …) when the loop IS a pane; `None`
    /// for the MAIN chat loop, which has no coworker. `agents_call` refuses to
    /// target this id: the pane would queue a turn behind the very turn
    /// making the call, deadlocking the wait.
    own_coworker_id: Option<String>,
    /// PreToolUse hooks runner (empty when no hooks are configured).
    hook_runner: Option<super::hooks::HookRunner>,

    /// Language-server tooling for passive diagnostics injection after
    /// fs_write/fs_edit. `None` when `MORPHEUS_LSP=off` or no runtime.
    lsp: Option<Arc<Lsp>>,

    /// Monotonic counter for synthetic tool_call ids (inline JSON calls that
    /// the extractor emits without an id).
    tool_call_synthetic: u64,

    /// Single owner of the whole conversation (user prompts, assistant
    /// outputs, tool calls and results) before it reaches the LLM. Fresh
    /// content is compressed asynchronously; the budget bar reflects this
    /// manager's single token budget.
    pub context_manager: ContextManager,

    /// The EFFECTIVE omission set every surface reads (prompt header, native
    /// tool definitions, extractor and dispatch): the user's own disabled
    /// tools plus the ACTIVE model's capability gates (see
    /// [`capabilities::Harness::refresh_tool_omissions`]).
    disabled_tools: HashSet<String>,

    /// Tools explicitly disabled by the user via the Internal Tools screen -
    /// the source of truth [`Self::disabled_tools`] is derived from, kept
    /// separately so a capability recompute (fallback switch, learned
    /// verdict) never discards the user's choices.
    user_disabled_tools: HashSet<String>,

    /// How many consecutive tool calls have failed so far.
    /// Reset to 0 on the first successful dispatch.
    tool_failure_count: usize,

    /// How many tool calls failed extraction (invalid schema) in the current stream.
    /// Reset at the start of each [`stream_chat`](Self::stream_chat).
    tool_extraction_failure_count: usize,

    /// Raw JSON of the last failed tool call attempt, for correction feedback.
    last_failed_raw: String,

    /// The TYPED connector error of the last failed stream attempt, when the
    /// failure came from the connector itself. `stream_chat_with_messages`
    /// reports errors as strings (the loop compares marker constants, and the
    /// TUI renders plain text), which would erase the classification the
    /// resilience policy needs - `is_retryable_error` and
    /// `is_image_input_unsupported` only exist on the typed enum. Cleared at
    /// every stream start and taken by the loop's error handling.
    last_connector_error: Option<aiface::connector::ConnectorError>,

    /// `finish_reason` of the most recently completed stream (e.g. `"stop"`,
    /// `"length"`). `"length"` means the provider cut the response at
    /// `max_tokens` - the loop must continue instead of treating the
    /// truncated turn as a finished one.
    last_finish_reason: Option<String>,
    /// Whether the most recently completed stream ended with a half-parsed
    /// construct still in flight (a validated tool call awaiting delivery or
    /// an unclosed JSON object). A stream in this state was CUT mid-tool-call
    /// regardless of what `finish_reason` claims - the natural-stop gate
    /// must treat the turn as truncated, never as finished. Set at stream
    /// end from the extractor, reset at every stream start.
    last_stream_unfinished: bool,

    /// Bounded, deduplicated memory of tool correction errors.
    /// Persists across agent loop iterations so the model never repeats the
    /// same mistake blindly.
    correction_memory: CorrectionMemory,
    /// Remaining natural-stop continuations granted by the deterministic
    /// nudges (reasoning-only retry, empty-response retry), per agent loop.
    /// Independent of
    /// `MAX_ITERATIONS` (which bounds ALL continuations): the nudges must
    /// stay scarce so a model that keeps insisting on stopping with open
    /// work still terminates visibly instead of looping to 100.
    stop_nudges_left: u32,

    /// Test-only override for the natural-stop nudge budget `run_agent_loop_inner`
    /// starts each ENTRY with. The budget is reset on every entry, so a test
    /// that wants to reach the "budget exhausted" branch cannot simply set
    /// `stop_nudges_left` - it seeds this instead.
    #[cfg(test)]
    stop_nudge_budget_override: Option<u32>,

    /// Remaining IMPROPER-STOP resumes granted to THIS loop when the loop
    /// owes a REPORT (a `/agents` morpheus coworker, or the internal sub-agent). See
    /// [`super::limits::COWORKER_RESUME_BUDGET`] for why such a loop continues
    /// where a chat turn does not, and why the bound is what makes the
    /// continuation safe. Pane resumes and tool-loop recovery share this
    /// budget when the turn owes a report.
    coworker_resumes_left: u32,

    /// Whether the tool-interaction loop detector's ONE bounded recovery
    /// ([`super::limits::TOOL_LOOP_RECOVERY_SHARE`]) is still available to
    /// this loop. The detector's window is NEVER reset: once this share is
    /// spent, the next firing of the SAME window stops the loop for real,
    /// so the recovery cannot become another unbounded loop.
    tool_loop_recovery_left: bool,

    /// Remaining checkup vetoes for THIS loop. The decision model's
    /// natural-stop veto used to answer only to `MAX_ITERATIONS` - a
    /// persistent model↔checkup disagreement re-sent the growing context up
    /// to 100 times. See [`super::limits::CHECKUP_VETO_BUDGET`]; exhausted,
    /// the model's stop stands with the verdict still recorded.
    checkup_vetoes_left: u32,

    /// Exact-prefix cache probe: the previous request's fingerprint and the
    /// running counters. See [`PrefixCacheProbe`].
    prefix_cache_probe: PrefixCacheProbe,
    /// Test-only record of every reasoning promotion the natural-stop gate
    /// performed, so tests can pin the one-turn promotion contract without
    /// intercepting the request wire. `pub(crate)` under `cfg(test)` only:
    /// the test modules are siblings of `core` and read the log directly.
    #[cfg(test)]
    pub(crate) promoted_reasoning_log: Vec<String>,

    /// Cache of permanently-allowed subagents (Allow chosen by user).
    /// Each entry is the agent name (e.g. "opencode", "claude").
    /// Once allowed, the subagent tool skips the permission dialog for
    /// the rest of the process lifetime.
    agent_permissions: HashSet<String>,

    /// Paths permanently approved via Allow (life of the process).
    /// The harness checks this BEFORE calling `check_tool_permission`:
    /// if all paths from a tool call are already approved, the dialog
    /// is skipped entirely. Paths approved via AllowOnce are NOT stored
    /// here - they are only added transiently to the morpheus-tools allowlist
    /// and removed after dispatch.
    approved_paths: HashSet<std::path::PathBuf>,

    /// Remaining fallback (provider, model) pairs to try if the current
    /// connector's API call fails.
    fallbacks: Vec<(String, String)>,
    /// The decision-model audit seam (`harness::checkup`). `None` when the
    /// binary has no ONNX runtime or the user never enabled the termination
    /// audit - the loop then behaves exactly as it always did.
    checkup: Option<Arc<dyn super::checkup::Checkup>>,
    /// The consumer floor for the termination audit: a `NotTerminated`
    /// verdict only continues the loop when its confidence reaches this
    /// threshold (from `setup.model_decision.termination.min_confidence`).
    checkup_min_confidence: f64,
    summarization_models: Vec<(String, String)>,
    summarization_connector: Option<Connector>,
    summarization_window: Option<usize>,
    compaction_interrupted: bool,
    #[cfg(test)]
    mock_compaction_models: Vec<(String, String)>,
    #[cfg(test)]
    mock_summarization_windows: std::collections::HashMap<String, usize>,

    /// Configured base URLs for local providers (provider → URL), used when
    /// building fallback connectors so they hit the user's server.
    local_base_urls: std::collections::HashMap<String, String>,

    /// Window size (tokens) parsed from the LAST context-window overflow
    /// error, stashed by [`Self::stream_chat_with_messages`] so the caller can
    /// size the hierarchical MapReduce contingency against a known window.
    /// Reset at the start of every stream.
    last_context_window: Option<usize>,

    /// Window size (tokens) of the ACTIVE model from the last successful
    /// context-window discovery. Together with [`Self::last_context_window`]
    /// it forms the KNOWN window that drives the hierarchical MapReduce
    /// contingency (see [`Self::known_checkpoint_window`]). Set at loop start and
    /// on fallback switches; `None` when discovery failed (unknown window →
    /// the split is sized against the token budget).
    discovered_window: Option<usize>,
    /// Whether discovered windows are resized to the reduced sweet-spot
    /// budget (`setup.effective_context`). `false` uses the full window.
    effective_context: bool,

    /// When the persistent context-overflow toast was last shown, for the
    /// throttling cooldown (see [`Self::notify_context_overflow`]).
    last_overflow_toast: Option<tokio::time::Instant>,

    /// Cadence of the periodic [`HarnessEvent::ContextSnapshot`] emissions
    /// (incremental persistence). A test setter shrinks it so a fast mock
    /// run still produces a snapshot per tool dispatch.
    snapshot_interval: std::time::Duration,

    /// How many consecutive generic (non-context-window) summarizer failures
    /// in the current compaction attempt - bounded by [`MAX_COMPACTION_RETRIES`].
    compaction_generic_retries: usize,

    #[cfg(test)]
    pub(crate) mock_chat_response: Option<Result<String, String>>,
    /// Test-only queue of mock CHAT (summarizer) responses, consumed one per
    /// call and falling back to [`Self::mock_chat_response`] when empty. Lets
    /// a test drive a SEQUENCE of summarizer outcomes - e.g. a single-shot
    /// compaction overflow that reports its window, followed by the split
    /// chunks' successes (the reactive fork).
    #[cfg(test)]
    pub(crate) mock_chat_queue: VecDeque<Result<String, String>>,
    /// Per-map delay used to prove ordinal-stable out-of-order completion.
    #[cfg(test)]
    pub(crate) mock_map_delay_queue: VecDeque<u64>,
    #[cfg(test)]
    pub(crate) mock_stream_queue: VecDeque<Result<Vec<String>, String>>,
    /// Test-only queue of mock REASONING chunks, consumed one queue entry per
    /// mock stream (parallel to `mock_stream_queue`): each entry's strings are
    /// emitted as `HarnessEvent::Reasoning` deltas and accumulated on
    /// `attempt_reasoning` exactly like the real stream path, so tests can
    /// drive the reasoning-persistence contract end to end.
    #[cfg(test)]
    pub(crate) mock_reasoning_queue: VecDeque<Vec<String>>,
    /// Test-only per-token pause (ms) applied by the mock stream so tests
    /// can interleave with it - e.g. set the stop signal mid-stream and
    /// assert the loop stops instead of completing the turn.
    #[cfg(test)]
    pub(crate) mock_stream_delay_ms: u64,
    /// Test-only queue of NATIVE (structured) tool calls, consumed one list
    /// per stream right after its string tokens. Lets a test drive a real
    /// provider-delivered `tool_calls`/`tool_use`/`functionCall` through the
    /// same validation and dispatch path the
    /// real-stream branch uses.
    #[cfg(test)]
    pub(crate) mock_native_stream_queue: VecDeque<Vec<NativeToolCall>>,
    /// Per-stream mock `finish_reason` values, consumed one per stream so a
    /// test can simulate a single truncated response followed by a normal one.
    #[cfg(test)]
    pub(crate) mock_finish_reasons: VecDeque<Option<String>>,
    /// Per-stream mock reset markers, consumed one per stream: `true` makes
    /// the mock path emit [`StreamEvent::Reset`] before the tokens, driving
    /// the same discard-then-restart flow the SDK's mid-stream retry emits.
    #[cfg(test)]
    pub(crate) mock_stream_resets: VecDeque<bool>,
    /// Test-only queue of TYPED connector errors, consumed one per mock
    /// stream BEFORE the scripted string response: lets a test drive the real
    /// classification (`is_image_input_unsupported`, `is_retryable_error`)
    /// and recovery policies without a provider.
    #[cfg(test)]
    mock_connector_error_queue: VecDeque<aiface::connector::ConnectorError>,
    /// Test-only backoff override for the loop-level retry of transient
    /// connector failures. The production pacing is aiface's own
    /// `retry_delay`/`jittered` (5s → 10s); a test sets this to zero so the
    /// retry contract is exercised without sleeping.
    #[cfg(test)]
    loop_retry_delay: Option<std::time::Duration>,
    #[cfg(test)]
    pub(crate) test_tools: Vec<ToolSchema>,
}

impl Harness {
    /// Builds the system header for the LLM.
    ///
    /// Concatenates mode-specific instructions, system prompts, harness tools, system tools,
    /// and MCP server tools - all rendered inline with full name, description, and input schema.
    pub fn format_header_context(&mut self) -> &str {
        let mut out = String::new();

        let instructions = match self.instructions {
            Some(ins) => ins,
            None => match self.mode {
                // Build/Command keep the unmodified Build prompt; Yolo is
                // the same text interpolated with the cwd-containment
                // block - tool freedom is intended, directory drift is
                // not (worktree-pinned loops tended to wander back to
                // the main repository without it).
                Mode::Build | Mode::Command => INSTRUCTIONS_BUILD,
                Mode::Yolo => INSTRUCTIONS_YOLO,
                Mode::Manager => INSTRUCTIONS_MANAGER,
                Mode::Ask => INSTRUCTIONS_ASK,
            },
        };
        let _ = write!(out, "{instructions}");
        // The tool-call delivery mode decides BOTH the prompt instruction
        // and the header schemas - the two paths are mutually exclusive (see
        // `ToolCallMode`):
        // - `Native` (default, like crush): the model uses the platform's
        //   structured function calling. The prompt forbids JSON-in-text, and
        //   the schemas live ONLY in the request's native `tools` array -
        //   re-sending them in the system prompt would duplicate every
        //   schema on each request (~4.3k tokens of the measured header).
        // - `Inline`: the model writes `{"name", "arguments"}` JSON into its
        //   text response (the extractor parses it). The full `Schema: {...}`
        //   dump stays in the header, and the request carries no native
        //   `tools` (see the caller gates) so the API can never produce
        //   structured tool calls - the two paths never cross.
        let include_inline_schemas = self.connector.tool_call_mode() == ToolCallMode::Inline;
        let tool_format = if include_inline_schemas {
            TOOL_FORMAT
        } else {
            morpheus_tools::TOOL_FORMAT_NATIVE
        };
        let _ = write!(out, "## Tool Format\n{tool_format}");
        for prompt in &self.system_prompts {
            let _ = write!(out, "## System: {}\n{}\n\n", prompt.title, prompt.text);
        }

        // The plan tools are only exposed in Build/Yolo modes. Teach the
        // agent the structured TODO workflow: create the full plan in a
        // single `plan_todo_write` call, then drive it by rewriting the
        // list with updated statuses during execution.
        if !matches!(self.mode, Mode::Ask) {
            let _ = write!(
                out,
                "## System: Plan\n\
                 Plan the full TODO list up front: create it with a single \
                 `plan_todo_write` call (flat list, one task per entry; use the \
                 optional per-item `key` so sibling tasks can reference each \
                 other in `depends_on` within the same call). During execution, \
                 change a task's status (start, complete, cancel) by rewriting \
                 the full list with the updated status; exactly one task may be \
                 in-progress at a time.\n\n"
            );
        }

        let _ = write!(out, "## Tools\n\n");
        let _ = write!(out, "### Harness Tools\n\n");
        for tool in &self.harness_tools {
            if self.disabled_tools.contains(&tool.name) {
                continue;
            }
            if include_inline_schemas {
                let schema = serde_json::to_string_pretty(&tool.input_schema).unwrap_or_default();
                let _ = write!(
                    out,
                    "### {}\n{}\nSchema: {}\n\n",
                    tool.name, tool.description, schema,
                );
            } else {
                let _ = write!(out, "### {}\n{}\n\n", tool.name, tool.description);
            }
        }
        if let Some(ref morpheus) = self.morpheus_tools {
            let _ = write!(out, "### System Tools\n\n");
            match self.mode {
                // Yolo/Command dispatch without an interactive approval dialog,
                // and Build asks per-call (the guardrail denies coordinate
                // forms and approves the tree-grounded ones), so every mode
                // sees the full toolset.
                Mode::Build => morpheus.write_tool_descriptions_enabled(
                    &mut out,
                    &self.disabled_tools,
                    include_inline_schemas,
                ),
                Mode::Yolo | Mode::Command => morpheus.write_tool_descriptions_enabled(
                    &mut out,
                    &self.disabled_tools,
                    include_inline_schemas,
                ),
                // Manager reuses the enabled writer (a deny-list filter would
                // duplicate the tool list) and skips the write tools inline.
                Mode::Manager => morpheus
                    .tool_descriptions()
                    .iter()
                    .filter(|desc| {
                        let name = desc["name"].as_str().unwrap_or_default();
                        !is_tool_disabled(name, &self.disabled_tools)
                            && !is_manager_restricted(name)
                    })
                    .for_each(|desc| {
                        write_single_tool(&mut out, desc, include_inline_schemas);
                    }),
                Mode::Ask => morpheus.write_tool_descriptions_filtered(
                    &mut out,
                    &self.disabled_tools,
                    include_inline_schemas,
                ),
            }
        }

        // MCP tools stay hidden in Ask mode: the read-only planning agent
        // must not see tools whose safety is unknown.
        if !matches!(self.mode, Mode::Ask) {
            for (server, tools) in self.mcp.tools_by_server() {
                let visible: Vec<_> = tools
                    .into_iter()
                    .filter(|tool| !self.disabled_tools.contains(tool.name.as_ref()))
                    .collect();
                if visible.is_empty() {
                    continue;
                }
                let _ = write!(out, "### MCP Server: {server}\n\n");
                for tool in visible {
                    let desc = tool.description.as_deref().unwrap_or_default();
                    if include_inline_schemas {
                        let schema =
                            serde_json::to_string_pretty(&*tool.input_schema).unwrap_or_default();
                        let _ = write!(
                            out,
                            "- **{name}**: {desc}\n  Schema: {schema}\n",
                            name = tool.name
                        );
                    } else {
                        let _ = writeln!(out, "- **{name}**: {desc}", name = tool.name);
                    }
                }
            }
        }

        // Notify the model when the effective tool set changed since its last
        // turn (mode switch, disabled-tool change, or MCP server drift): it
        // would otherwise keep calling tools from its previous repertoire
        // and accumulate confusing failures.
        let current = self.effective_tool_names();
        if let Some(tools) = &self.morpheus_tools {
            let parallel: Vec<_> = current
                .iter()
                .filter(|name| {
                    self.permits_parallel_read(name) && tools.parallel_read(name).is_some()
                })
                .map(String::as_str)
                .collect();
            if !parallel.is_empty() {
                let _ = writeln!(
                    out,
                    "\nRequest independent searches with {} in the same response. \
                     Wait for results before making a call that depends on them.\n",
                    parallel.join(", ")
                );
            }
        }
        if let Some(prior) = self.context_manager.last_tool_set().map(<[String]>::to_vec) {
            let removed: Vec<&String> = prior.iter().filter(|n| !current.contains(n)).collect();
            let added: Vec<&String> = current.iter().filter(|n| !prior.contains(n)).collect();
            if !removed.is_empty() || !added.is_empty() {
                let _ = writeln!(out, "\n## Tool Availability Changed\n");
                if !removed.is_empty() {
                    let list = removed
                        .iter()
                        .map(|n| format!("`{n}`"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let _ = writeln!(out, "- No longer available; do not call: {list}.");
                }
                if !added.is_empty() {
                    let list = added
                        .iter()
                        .map(|n| format!("`{n}`"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let _ = writeln!(out, "- Now available: {list}.");
                }
            }
        }
        // NOTE: the /agents coworkers listing does NOT live in the header
        // anymore. It moved to the context manager's TAIL (see
        // `ContextManager::set_coworkers_block`): the system prompt is prefix
        // position 0, so a coworker binding/unbinding re-rendered this block
        // mid-session and invalidated the provider's exact-prefix cache
        // for the WHOLE conversation on every such change. The tail costs
        // only itself - the same contract the corrections and TODO blocks
        // already follow.

        self.context_manager.set_last_tool_set(current);

        self.header_context = out;
        &self.header_context
    }
    /// Send a chat completion and return the full response as a single string.
    ///
    /// Use this when streaming is not enabled - the model's reply is collected
    /// entirely and returned as `Result<String, String>`.
    ///
    /// # Errors
    ///
    /// Returns an error if the connector call fails.
    pub async fn chat(&mut self, input: &str) -> Result<String, String> {
        #[cfg(test)]
        if let Some(response) = self.next_mock_chat() {
            let raw = response?;
            let mut extractor = self.build_extractor();
            return Ok(self.process_extraction(&raw, &mut extractor));
        }

        let context = self.build_chat_context();

        let out = self
            .connector
            .chat_with_system(input, &context)
            .await
            .map_err(|e| e.to_string())?;

        // Inline mode: parse tool calls out of the model's text. Native mode
        // (default): the text is the answer - never parsed, matching the
        // crush contract (tool calls arrive only as structured parts, which
        // the non-streaming `chat` path does not surface).
        if self.connector.tool_call_mode() == ToolCallMode::Inline {
            let mut extractor = self.build_extractor();
            let result = self.process_extraction(out.message(), &mut extractor);
            self.last_failed_raw = extractor.take_last_failed_raw();
            Ok(result)
        } else {
            Ok(out.message().to_string())
        }
    }
}
