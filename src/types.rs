use serde::{Deserialize, Serialize};

/// One persisted pane of the `/agents` split: which agent CLI it runs and -
/// once the pane completed a turn - WHICH ACP session to resume, so a
/// reopened session (or app) continues the SAME agent context instead of
/// forking a fresh one. Serialized untagged: `Name` is a bare JSON string,
/// byte-identical with the pre-binding histories; `Bound`/`Unbound` are
/// small objects only newer writers emit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AgentPaneRef {
    /// A pane carrying its own working-directory override (`/cwd`): the
    /// arbitrary directory the pane was pointed at, plus whatever the rest of
    /// its identity carries (a bound session, a worktree pin, its own mode).
    ///
    /// Declared FIRST because `cwd` is REQUIRED here: no pre-existing shape
    /// carries that key, so every legacy `${agent, session_id, worktree}`
    /// object fails this variant and still lands in its own, while a
    /// `/cwd`-carrying pane can never be swallowed by a variant that would
    /// drop the override on the next restart.
    WithCwd {
        agent: String,
        /// The pane's effective working-directory override (canonicalized
        /// when the command ran). Outranks the worktree pin.
        cwd: std::path::PathBuf,
        /// The bound ACP session, when the pane already ran.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// The worktree pin, when the pane is also isolated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<crate::git::worktree::PaneWorktree>,
        /// The pane's OWN harness mode, when the user gave it one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<crate::harness::Mode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instance_id: Option<String>,
        /// Whether an Issues report created this pane.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        issue_origin: bool,
    },
    /// An identified pane whose mode can still follow the primary chat.
    Identified {
        agent: String,
        instance_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<crate::git::worktree::PaneWorktree>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<crate::harness::Mode>,
        /// Whether an Issues report created this pane.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        issue_origin: bool,
    },
    /// A freshly picked pane that never ran yet: just the agent name. The
    /// next turn creates a new session and the pane promotes to `Bound`.
    Name(String),
    /// A pane that carries its OWN harness mode (the user pressed Tab on it).
    /// The mode is per-pane state that has to outlive the process, so it rides
    /// the pane identity exactly like the worktree pin does - a restart
    /// otherwise dropped every pane back to the session mode.
    ///
    /// Declared AFTER [`Self::Name`] and BEFORE [`Self::Bound`]: the untagged
    /// representation takes the first variant that fits, and `mode` here is
    /// REQUIRED - so a legacy `Bound` object (no mode) fails this shape and
    /// still lands in `Bound`, while a mode-carrying object can never be
    /// swallowed by its `Bound` twin.
    WithMode {
        agent: String,
        /// The bound ACP session, when the pane already ran.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// The worktree pin, when the pane is isolated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<crate::git::worktree::PaneWorktree>,
        mode: crate::harness::Mode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instance_id: Option<String>,
        /// Whether an Issues report created this pane.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        issue_origin: bool,
    },
    /// A pane with a durable agent context: `session_id` is the ACP session
    /// id the pane resumes on its next dispatch (its independent instance -
    /// two Claude panes carry two distinct ids).
    Bound {
        agent: String,
        session_id: String,
        /// The worktree the pane is pinned to, when isolated. `#[serde(default)]`
        /// keeps the untagged enum backward compatible: histories written before
        /// worktrees load with `None` (the pane shares the session's cwd), and
        /// `skip_serializing_if` keeps un-worktree'd panes byte-identical with
        /// pre-feature writes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<crate::git::worktree::PaneWorktree>,
    },
    /// A pane with NO agent session but WITH a worktree pin: either a pane
    /// the user isolated before its first turn, or a pane that was REWOUND.
    /// A rewind abandons the agent session (ACP cannot truncate) and the
    /// abandoned id must never be resumed, but the pin outlives both - a
    /// plain `Name` would drop it and silently move the pane back to the
    /// session cwd on the next restart.
    ///
    /// The pin is REQUIRED, not optional: an object with only a name stays
    /// data corruption (`Name` is the string shape), and it keeps this
    /// variant from swallowing the `Bound`-objects-without-session shapes
    /// the untagged repr must keep rejecting.
    ///
    /// Kept AFTER [`Self::Bound`]: the untagged representation ignores
    /// unknown fields, so a `Bound` object would otherwise match here.
    Unbound {
        agent: String,
        worktree: crate::git::worktree::PaneWorktree,
    },
}

/// How many pending-todos auto-wakes the main agent may receive before the
/// user's input must intervene. The changed-listing dedup alone cannot bound
/// an agent that rewrites its open items every turn (a status toggle or a
/// reworded description reads as "changed"), so the budget caps the synthetic
/// turns exactly the way `COWORKER_RESUME_BUDGET` caps the pane resumes. Any
/// non-wake loop start (a user prompt, a queued message, a wake promise)
/// resets the counter - fresh steering outranks the stale list.
pub const TODO_WAKE_BUDGET: u32 = 2;

impl AgentPaneRef {
    /// The agent CLI this pane runs.
    #[must_use]
    pub fn agent(&self) -> &str {
        match self {
            Self::Name(agent) => agent,
            Self::Bound { agent, .. }
            | Self::Unbound { agent, .. }
            | Self::WithCwd { agent, .. }
            | Self::Identified { agent, .. }
            | Self::WithMode { agent, .. } => agent,
        }
    }

    /// The bound ACP session id, when the pane already ran once.
    #[must_use]
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Name(_) | Self::Unbound { .. } => None,
            Self::Bound { session_id, .. } => Some(session_id),
            Self::WithMode { session_id, .. }
            | Self::WithCwd { session_id, .. }
            | Self::Identified { session_id, .. } => session_id.as_deref(),
        }
    }

    /// The pane's OWN harness mode, when the user gave it one. `None` = the
    /// pane inherits the session mode.
    #[must_use]
    pub fn mode(&self) -> Option<crate::harness::Mode> {
        match self {
            Self::Name(_) | Self::Bound { .. } | Self::Unbound { .. } => None,
            Self::WithMode { mode, .. } => Some(*mode),
            Self::WithCwd { mode, .. } | Self::Identified { mode, .. } => *mode,
        }
    }

    /// Stable profile identity for preferences recorded before a model is known.
    #[must_use]
    pub fn instance_id(&self) -> Option<&str> {
        match self {
            Self::Identified { instance_id, .. } => Some(instance_id),
            Self::WithMode { instance_id, .. } | Self::WithCwd { instance_id, .. } => {
                instance_id.as_deref()
            }
            _ => None,
        }
    }

    /// The worktree the pane is pinned to, when isolated. `None` for a
    /// name-only pane and for a [bound](Self::Bound) pane written before
    /// worktrees existed (the `#[serde(default)]` field loads as `None`
    /// there). Survives a rewind ([`Self::Unbound`]).
    #[must_use]
    pub fn worktree(&self) -> Option<&crate::git::worktree::PaneWorktree> {
        match self {
            Self::Name(_) => None,
            Self::Bound { worktree, .. } => worktree.as_ref(),
            Self::Unbound { worktree, .. } => Some(worktree),
            Self::WithMode { worktree, .. }
            | Self::WithCwd { worktree, .. }
            | Self::Identified { worktree, .. } => worktree.as_ref(),
        }
    }

    /// The pane's own working-directory override (`/cwd`), when set. It wins
    /// over the worktree pin in the pane's effective cwd.
    #[must_use]
    pub fn cwd(&self) -> Option<&std::path::Path> {
        match self {
            Self::WithCwd { cwd, .. } => Some(cwd),
            _ => None,
        }
    }

    /// Whether an Issues report created this pane.
    #[must_use]
    pub fn issue_origin(&self) -> bool {
        match self {
            Self::WithCwd { issue_origin, .. }
            | Self::Identified { issue_origin, .. }
            | Self::WithMode { issue_origin, .. } => *issue_origin,
            _ => false,
        }
    }

    /// Mark this pane's Issues origin, keeping every other part of its
    /// identity. Only the mode-carrying shapes hold the flag, since a pane
    /// created by an Issues report always carries its own mode.
    #[must_use]
    pub fn with_issue_origin(self, issue_origin: bool) -> Self {
        match self {
            Self::WithCwd {
                agent,
                cwd,
                session_id,
                worktree,
                mode,
                instance_id,
                ..
            } => Self::WithCwd {
                agent,
                cwd,
                session_id,
                worktree,
                mode,
                instance_id,
                issue_origin,
            },
            Self::Identified {
                agent,
                instance_id,
                session_id,
                worktree,
                mode,
                ..
            } => Self::Identified {
                agent,
                instance_id,
                session_id,
                worktree,
                mode,
                issue_origin,
            },
            Self::WithMode {
                agent,
                session_id,
                worktree,
                mode,
                instance_id,
                ..
            } => Self::WithMode {
                agent,
                session_id,
                worktree,
                mode,
                instance_id,
                issue_origin,
            },
            other => other,
        }
    }

    /// This pane REBOUND to the session its first turn created, pinned to
    /// `worktree` (the live pane's pin wins over the persisted one). A pane
    /// with a mode of its own stays [`Self::WithMode`]: binding a session
    /// must never drop the mode the user picked for the pane.
    #[must_use]
    pub fn bound_to(
        &self,
        session_id: String,
        worktree: Option<crate::git::worktree::PaneWorktree>,
    ) -> Self {
        let issue_origin = self.issue_origin();
        if let Some(cwd) = self.cwd() {
            return Self::WithCwd {
                agent: self.agent().to_string(),
                cwd: cwd.to_path_buf(),
                session_id: Some(session_id),
                worktree,
                mode: self.mode(),
                instance_id: self.instance_id().map(str::to_owned),
                issue_origin,
            };
        }
        if let Some(instance_id) = self.instance_id() {
            return Self::Identified {
                agent: self.agent().to_owned(),
                instance_id: instance_id.to_owned(),
                session_id: Some(session_id),
                worktree,
                mode: self.mode(),
                issue_origin,
            };
        }
        match self.mode() {
            Some(mode) => Self::WithMode {
                agent: self.agent().to_string(),
                session_id: Some(session_id),
                worktree,
                mode,
                instance_id: self.instance_id().map(str::to_owned),
                issue_origin,
            },
            None => Self::Bound {
                agent: self.agent().to_string(),
                session_id,
                worktree,
            },
        }
    }
    /// This pane with `cwd` as its `/cwd` override (or without one when
    /// `None`), preserving every other part of its identity: the bound
    /// session, the worktree pin and the pane's own mode. Used by the TUI's
    /// metadata write-back after a `/cwd` change.
    #[must_use]
    pub fn with_cwd(&self, cwd: Option<std::path::PathBuf>) -> Self {
        let agent = self.agent().to_string();
        let issue_origin = self.issue_origin();
        if let Some(cwd) = cwd {
            return Self::WithCwd {
                agent,
                cwd,
                session_id: self.session_id().map(str::to_string),
                worktree: self.worktree().cloned(),
                mode: self.mode(),
                instance_id: self.instance_id().map(str::to_owned),
                issue_origin,
            };
        }
        if let Some(instance_id) = self.instance_id() {
            return Self::Identified {
                agent,
                instance_id: instance_id.to_owned(),
                session_id: self.session_id().map(str::to_owned),
                worktree: self.worktree().cloned(),
                mode: self.mode(),
                issue_origin,
            };
        }
        if let Some(mode) = self.mode() {
            return Self::WithMode {
                agent,
                session_id: self.session_id().map(str::to_owned),
                worktree: self.worktree().cloned(),
                mode,
                instance_id: self.instance_id().map(str::to_owned),
                issue_origin,
            };
        }
        if let Some(session_id) = self.session_id() {
            return Self::Bound {
                agent,
                session_id: session_id.to_string(),
                worktree: self.worktree().cloned(),
            };
        }
        match self.worktree() {
            Some(worktree) => Self::Unbound {
                agent,
                worktree: worktree.clone(),
            },
            None => Self::Name(agent),
        }
    }
}

/// Ergonomics for the common fresh-pick construction: a bare name becomes
/// an unbound `Name` pane (`"claude".into()`), so call sites read exactly
/// like the pre-binding string lists.
impl From<&str> for AgentPaneRef {
    fn from(agent: &str) -> Self {
        Self::Name(agent.to_string())
    }
}

/// One `/agents` pane the user HID (Ctrl+D on the focused pane) but did
/// NOT delete: the pane's durable identity plus the position it occupied in
/// the visible pane list when it was hidden, so a later restore (Ctrl+Z)
/// puts it back where it was. Hiding only moves a pane ref out of
/// `Session::agents_panes` into `Session::agents_hidden` - the session file
/// keeps the pane, its bound agent session is never deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenPane {
    /// The hidden pane's identity (agent CLI + bound session when it ran).
    pub pane: AgentPaneRef,
    /// Index the pane occupied in the visible list when it was hidden. Used
    /// to re-insert it at (or as close as possible to) its old slot.
    #[serde(default)]
    pub index: usize,
    /// The hidden pane's LIVE object identity (`AgentPane::id`) at hide
    /// time - the same u64 every pane event is stamped with. A turn that
    /// was still running when the pane was hidden finishes LATER, and its
    /// terminal binding arrives against an id that answers to no visible
    /// pane: this is the bridge that lets the App's absorb pass promote the
    /// hidden entry to `Bound { session_id }` instead of dropping the
    /// fact. `0` = unknown (sessions persisted before the field: the
    /// binding fact is discarded, exactly the pre-fix behavior).
    #[serde(default)]
    pub pane_id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub messages: Vec<Message>,
    /// Unix timestamp in milliseconds when the session was created.
    pub created_at: u64,
    /// Whether the title was generated by the LLM.
    pub title_generated: bool,
    /// Provider of the last model used in this session. Persisted by metadata
    /// deltas so the model is restored when the session is reopened.
    pub provider: Option<String>,
    /// The last model used in this session. Persisted by metadata deltas.
    pub model: Option<String>,
    /// Reasoning effort (`None` = model default) for the last model used in
    /// this session. Persisted by metadata deltas.
    pub reasoning: Option<String>,
    /// The `/agents` split-pane mode left OPEN on this session: `Some(panes)`
    /// carries the chosen pane set (morpheus only when the user marked it) so
    /// reopening the session restores the mode with the SAME panes - and,
    /// for panes that already ran, the SAME agent sessions (`AgentPaneRef` is
    /// serialized untagged: a bare name is byte-identical with the
    /// pre-binding histories, so old sessions load as fresh `Name` panes).
    /// Persisted by metadata deltas; only the mode and bindings are durable -
    /// running turns never are.
    #[serde(default)]
    pub agents_panes: Option<Vec<crate::types::AgentPaneRef>>,
    /// Whether the `/agents` split-screen MODE itself was left open - the
    /// companion of `agents_panes`, which also persists while the mode is
    /// closed (a parked split keeps its pane set + bindings for a later
    /// re-entry, but only `true` here restores the SPLIT SCREEN). Persisted
    /// with the session's regular saves.
    #[serde(default)]
    pub agents_mode_open: bool,
    /// The `/agents` panes the user HID (Ctrl+D on the focused pane) but
    /// did NOT delete: a LIFO stack, last entry = most recently hidden.
    /// Nothing is removed from the session history - hiding only moves a
    /// pane ref out of `agents_panes` into this stack; Ctrl+Z pops the last
    /// and re-inserts it at its recorded position. Persisted by metadata
    /// deltas alongside `agents_panes`.
    #[serde(default)]
    pub agents_hidden: Vec<HiddenPane>,
    /// Durable user-input history for this session: every prompt the user
    /// actually sent - to the main agent, to a queued message and to an
    /// `/agents` pane - in send order, oldest first. Ctrl+↑/↓ walks it.
    ///
    /// A pane dispatch belongs to ANOTHER agent's conversation and never
    /// enters this transcript, so without this list it lived only in the
    /// running process and disappeared on restart (or on the first session
    /// switch). Persisted by metadata deltas - the append case carries just
    /// the newest entries, so a file grows by one short delta per prompt.
    /// UI-only bookkeeping - never model-facing data.
    #[serde(default)]
    pub input_history: Vec<String>,
    /// Legacy display bookkeeping: message id → context-manager item ids.
    /// New history boundaries are recorded as explicit context deltas, so a
    /// display-only save cannot erase the semantic view identity. This field
    /// remains for compatibility with older histories and UI rendering; it is
    /// never model-facing data.
    #[serde(default)]
    pub ctx_ids: std::collections::HashMap<String, Vec<u64>>,
    /// The worktree binding of the MAIN agent (normal chat, no `/agents`
    /// split), from `/worktree add`. `None` while the main agent works in
    /// the session's startup cwd. The main agent is addressable by no pane
    /// id, so `agents_worktree` can never target it - this binding is
    /// reachable ONLY through the user's slash command. Persisted so a
    /// reopened session keeps its isolation; `exit` clears it, returning
    /// the main agent to `AppState::working_directory` (the process cwd,
    /// stored once at startup and never mutated, so it IS the original).
    #[serde(default)]
    pub main_agent_worktree: Option<crate::git::worktree::PaneWorktree>,
    #[serde(default)]
    pub execution: crate::session::execution::SessionExecution,
}

impl Session {
    /// Assign a unique, stable `tool_call_id` to every tool part that lacks
    /// one. The id is derived from the message id and part index, so it is
    /// deterministic across reloads (a restored session re-derives the same
    /// keys) and unique per part - two bash boxes in one session never share
    /// an expansion key.
    ///
    /// This is the identity backbone for per-tool-box UI state (expand/
    /// collapse, LSP-notes toggle, spinners): without it, legacy parts created
    /// before ids were assigned would all fall back to the same per-tool-type
    /// constant key and toggle together.
    pub fn ensure_tool_call_ids(&mut self) {
        for msg in &mut self.messages {
            for (pi, part) in msg.parts.iter_mut().enumerate() {
                if let Part::Tool(t) = part
                    && t.tool_call_id
                        .as_deref()
                        .is_none_or(|id| id.trim().is_empty())
                {
                    t.tool_call_id = Some(format!("tc-{}-{pi}", msg.id));
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub role: MessageRole,
    pub parts: Vec<Part>,
    pub created_at: u64,
    pub agent: Option<String>,
    pub model: Option<String>,
}

impl Message {
    /// Append a reasoning delta while keeping all reasoning contiguous and
    /// ordered before the visible answer. If the answer (a `Text` part) has
    /// already started streaming, the delta is folded back into the last
    /// `Reasoning` part that precedes it instead of spawning a new Thought
    /// block after the answer.
    pub fn push_reasoning(&mut self, text: &str) {
        if let Some(text_idx) = self.parts.iter().position(|p| matches!(p, Part::Text(_))) {
            match (0..text_idx)
                .rev()
                .find(|&i| matches!(self.parts[i], Part::Reasoning(_)))
            {
                Some(i) => {
                    if let Part::Reasoning(rp) = &mut self.parts[i] {
                        rp.text.push_str(text);
                    }
                }
                None => self.parts.insert(
                    text_idx,
                    Part::Reasoning(ReasoningPart {
                        text: text.to_string(),
                        collapsed: true,
                    }),
                ),
            }
        } else if matches!(self.parts.last(), Some(Part::Reasoning(_))) {
            if let Some(Part::Reasoning(rp)) = self.parts.last_mut() {
                rp.text.push_str(text);
            }
        } else {
            self.parts.push(Part::Reasoning(ReasoningPart {
                text: text.to_string(),
                collapsed: true,
            }));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Part {
    Text(TextPart),
    Tool(ToolPart),
    Reasoning(ReasoningPart),
    File(FilePart),
    /// A context-compaction status line: the "Summarizing" box for the LLM
    /// compaction, carrying a live stopwatch while it runs.
    Compaction(CompactionPart),
    /// A weights-install progress line in the chat: the decision-model
    /// mirror download the agent loop runs on first use. Rendered with the
    /// same bar component as the context budget; stays in the transcript
    /// after it finishes and scrolls up with the chat like any message.
    Install(InstallPart),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextPart {
    pub text: String,
    pub synthetic: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolPart {
    pub tool: String,
    pub input: serde_json::Value,
    pub output: Option<String>,
    pub status: ToolStatus,
    pub tool_call_id: Option<String>,
    pub is_start: bool,
    pub is_streaming: bool,
    /// Cached line count for streaming tools (glob/grep) to avoid O(n) recounting
    #[serde(skip)]
    pub cached_line_count: Option<u32>,
    /// Passive LSP findings collected by the fs tool that produced this part
    /// (errors red, warnings yellow, rendered below the output block).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lsp_notes: Option<morpheus_tools::fs::LspNotes>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolStatus {
    Running,
    Completed,
    Failed(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReasoningPart {
    pub text: String,
    pub collapsed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilePart {
    pub filename: String,
    pub mime: String,
    /// Base64 payload for inline images kept in the display history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_data: Option<std::sync::Arc<str>>,
}

/// A context-compaction status line in the chat: the LLM "Summarizing" box.
/// Persisted with the session like any other part.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionPart {
    /// Which compaction phase this line reports (always [`CompactionPhase::Llm`]).
    pub phase: CompactionPhase,
    /// Wall-clock unix millis when the phase started (persisted so a restored
    /// session can still show a coherent elapsed time).
    pub started_at: u64,
    /// Final elapsed millis when the phase finished; `None` while running.
    pub elapsed_ms: Option<u64>,
    /// The streamed text of the summarizer: the tokens accumulate here and the
    /// "Summarizing" box renders them (collapsed = bounded preview that
    /// visually scrolls up, expanded = full growing body).
    #[serde(default)]
    pub text: String,
}

/// The only context-compaction phase a [`CompactionPart`] reports: the LLM
/// compaction (the last-resort fallback, driven by the harness). The model call
/// can take seconds, so its line carries a live stopwatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompactionPhase {
    Llm,
}

/// A weights-install progress line in the chat ([`Part::Install`]): the
/// decision-model mirror download the agent loop runs on first use.
/// Persisted with the session like any other part, so a restored session
/// replays the line (finished bars stay visible in the transcript).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallPart {
    /// The model's user-facing name (`Laya`, `Laya-Multilingual`, …) -
    /// the line addresses the model by it ("installing Laya ▓▓▓…").
    /// `default` keeps sessions persisted before this field loadable.
    #[serde(default)]
    pub model: String,
    /// Bytes received across every file of the install.
    pub bytes_done: u64,
    /// Total bytes announced so far (grows as further files start).
    pub bytes_total: u64,
    /// `Some(elapsed_ms)` when the install reached a terminal state -
    /// finished (verified) or failed; `None` while running. Mirrors
    /// [`CompactionPart::elapsed_ms`]: the terminal event freezes the line.
    pub elapsed_ms: Option<u64>,
    /// How the install ended. `None` while running; set together with
    /// `elapsed_ms` by the terminal event.
    pub failed: Option<bool>,
    /// Wall-clock unix millis when the line opened (persisted so a restored
    /// session still renders a coherent elapsed time).
    pub started_at: u64,
}

impl InstallPart {
    /// A fresh running install line.
    pub fn running() -> Self {
        Self {
            model: String::new(),
            bytes_done: 0,
            bytes_total: 0,
            elapsed_ms: None,
            failed: None,
            started_at: now_ms(),
        }
    }

    pub fn is_running(&self) -> bool {
        self.elapsed_ms.is_none()
    }
}

impl CompactionPart {
    /// A fresh running phase line (stopwatch active).
    pub fn running(phase: CompactionPhase) -> Self {
        Self {
            phase,
            started_at: now_ms(),
            elapsed_ms: None,
            text: String::new(),
        }
    }

    pub fn is_running(&self) -> bool {
        self.elapsed_ms.is_none()
    }
}

/// Current wall-clock time in unix milliseconds (used by the stopwatch).
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// What the agent is doing right now while its loop runs. Drives the
/// agent spinner's label: the equalizer pulse stays the same, the text
/// beside it reflects the current activity.
///
/// Derived directly from the harness events the TUI already consumes -
/// no extra state channel: `Reasoning` → [`AgentActivity::Pondering`],
/// a `ToolCall` → [`AgentActivity::for_tool`], a `Token` / loop start →
/// [`AgentActivity::Working`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentActivity {
    /// Default state: the model is streaming a response or between steps.
    Working,
    /// The model is emitting a reasoning block.
    Pondering,
    /// A web tool (`web_search`, `web_fetch`) is running.
    Searching,
    /// A recall tool (`recall_search`) is running.
    Recalling,
}

impl AgentActivity {
    /// Label shown next to the spinner pulse.
    pub const fn label(self) -> &'static str {
        match self {
            AgentActivity::Working => "working",
            AgentActivity::Pondering => "pondering",
            AgentActivity::Searching => "searching",
            AgentActivity::Recalling => "recalling",
        }
    }

    /// Animated glyphs shown beside the activity label.
    pub const fn glyphs(self) -> &'static [&'static str] {
        match self {
            Self::Working => &["·", "•", "●", "•", "·"],
            Self::Pondering => &["+", "×", "+", "·", "·"],
            Self::Searching => &["›", "»", "›"],
            Self::Recalling => &["↶", "↺", "↶"],
        }
    }

    /// The activity induced by a running tool call. Unknown tools keep the
    /// generic working state.
    pub fn for_tool(tool: &str) -> Self {
        match tool {
            "web_search" | "web_fetch" => AgentActivity::Searching,
            "recall_search" => AgentActivity::Recalling,
            _ => AgentActivity::Working,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStatus {
    Idle,
    Working,
    Retry {
        message: String,
        action: Option<serde_json::Value>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg() -> Message {
        Message {
            id: "m".into(),
            role: MessageRole::Assistant,
            parts: vec![],
            created_at: 0,
            agent: None,
            model: None,
        }
    }

    #[allow(dead_code)] // parity with the bin's former root-level allow
    fn reasoning(text: &str) -> Part {
        Part::Reasoning(ReasoningPart {
            text: text.to_string(),
            collapsed: true,
        })
    }

    fn text(text: &str) -> Part {
        Part::Text(TextPart {
            text: text.to_string(),
            synthetic: false,
        })
    }

    fn tool() -> Part {
        Part::Tool(ToolPart {
            tool: "read".into(),
            input: serde_json::json!({}),
            output: None,
            status: ToolStatus::Running,
            tool_call_id: None,
            is_start: true,
            is_streaming: false,
            cached_line_count: None,
            lsp_notes: None,
        })
    }

    #[test]
    fn ensure_tool_call_ids_fills_blanks_keeps_real_and_is_deterministic() {
        let mut session = Session {
            id: "s1".into(),
            title: "t".into(),
            created_at: 0,
            title_generated: false,
            provider: None,
            model: None,
            reasoning: None,
            agents_panes: None,
            agents_mode_open: false,
            agents_hidden: Vec::new(),
            input_history: Vec::new(),
            ctx_ids: Default::default(),
            main_agent_worktree: None,
            execution: Default::default(),
            messages: vec![
                Message {
                    id: "msg-0".into(),
                    role: MessageRole::Assistant,
                    parts: vec![
                        text("hi"),
                        tool(), // no id → must be derived
                        tool(), // no id → must be derived, distinct from above
                    ],
                    created_at: 0,
                    agent: None,
                    model: None,
                },
                Message {
                    id: "msg-1".into(),
                    role: MessageRole::Assistant,
                    parts: vec![
                        Part::Tool(ToolPart {
                            tool: "read".into(),
                            input: serde_json::json!({}),
                            output: None,
                            status: ToolStatus::Completed,
                            tool_call_id: Some("call-42".into()),
                            is_start: true,
                            is_streaming: false,
                            cached_line_count: None,
                            lsp_notes: None,
                        }),
                        Part::Tool(ToolPart {
                            tool: "read".into(),
                            input: serde_json::json!({}),
                            output: None,
                            status: ToolStatus::Completed,
                            tool_call_id: Some("   ".into()),
                            is_start: true,
                            is_streaming: false,
                            cached_line_count: None,
                            lsp_notes: None,
                        }),
                    ],
                    created_at: 0,
                    agent: None,
                    model: None,
                },
            ],
        };

        session.ensure_tool_call_ids();

        let ids = |s: &Session| {
            s.messages
                .iter()
                .flat_map(|m| m.parts.iter())
                .filter_map(|p| match p {
                    Part::Tool(t) => t.tool_call_id.clone(),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        // Deterministic tc-{msg.id}-{pi} for blanks; existing id untouched;
        // whitespace-only id rescued; siblings never share a key.
        assert_eq!(
            ids(&session),
            vec![
                "tc-msg-0-1".to_string(),
                "tc-msg-0-2".to_string(),
                "call-42".to_string(),
                "tc-msg-1-1".to_string(),
            ]
        );

        // Idempotent: a second pass (e.g. re-loading a session) must not
        // renumber or overwrite anything.
        let before = ids(&session);
        session.ensure_tool_call_ids();
        assert_eq!(ids(&session), before);
    }

    #[test]
    fn reasoning_after_answer_folds_back_into_prior_thought() {
        let mut m = msg();
        m.push_reasoning("R1");
        m.parts.push(text("T1"));
        m.push_reasoning("R2");
        // Mirror the Token handler: append to the trailing text part.
        if let Some(Part::Text(t)) = m.parts.last_mut() {
            t.text.push_str("T2");
        } else {
            m.parts.push(text("T2"));
        }

        assert_eq!(m.parts.len(), 2);
        match (&m.parts[0], &m.parts[1]) {
            (Part::Reasoning(r), Part::Text(t)) => {
                assert_eq!(r.text, "R1R2");
                assert_eq!(t.text, "T1T2");
            }
            other => panic!("expected [Reasoning, Text], got {other:?}"),
        }
    }

    #[test]
    fn reasoning_between_tool_calls_stays_separate() {
        let mut m = msg();
        m.push_reasoning("R1");
        m.parts.push(tool());
        m.push_reasoning("R2");

        assert_eq!(m.parts.len(), 3);
        assert!(matches!(m.parts[0], Part::Reasoning(_)));
        assert!(matches!(m.parts[1], Part::Tool(_)));
        match &m.parts[2] {
            Part::Reasoning(r) => assert_eq!(r.text, "R2"),
            other => panic!("expected trailing Reasoning, got {other:?}"),
        }
    }

    #[test]
    fn reasoning_after_answer_without_prior_thought_inserts_before_text() {
        let mut m = msg();
        m.parts.push(text("T1"));
        m.push_reasoning("R1");

        assert_eq!(m.parts.len(), 2);
        assert!(matches!(m.parts[0], Part::Reasoning(_)));
        assert!(matches!(m.parts[1], Part::Text(_)));
        match &m.parts[0] {
            Part::Reasoning(r) => assert_eq!(r.text, "R1"),
            other => panic!("expected Reasoning before text, got {other:?}"),
        }
    }

    #[test]
    fn consecutive_reasoning_appends_to_trailing_thought() {
        let mut m = msg();
        m.push_reasoning("R1");
        m.push_reasoning("R2");

        assert_eq!(m.parts.len(), 1);
        match &m.parts[0] {
            Part::Reasoning(r) => assert_eq!(r.text, "R1R2"),
            other => panic!("expected single Reasoning, got {other:?}"),
        }
    }

    // ---- AgentPaneRef session binding ----

    #[test]
    fn legacy_pane_lists_deserialize_as_fresh_name_panes() {
        // Old histories (and old MetadataDelta payloads) stored a pane set
        // as plain strings. The untagged repr must still accept those
        // bytes, byte-for-byte, and load them as unbound `Name` panes.
        let legacy = r#"["morpheus","claude"]"#;
        let refs: Vec<AgentPaneRef> = serde_json::from_str(legacy).expect("legacy payload");
        assert_eq!(refs[0].agent(), "morpheus");
        assert_eq!(refs[0].session_id(), None);
        assert_eq!(refs[1].agent(), "claude");

        // A full Session written by the pre-binding code reopens fine too.
        let old_session = format!(
            r#"{{"id":"s","title":"","messages":[],"created_at":0,"title_generated":false,
                "provider":null,"model":null,"reasoning":null,"agents_panes":{legacy},"ctx_ids":{{}}}}"#
        );
        let session: Session = serde_json::from_str(&old_session).expect("legacy session");
        let panes = session.agents_panes.expect("mode left open");
        assert_eq!(panes.len(), 2);
        assert!(matches!(panes[0], AgentPaneRef::Name(_)));
    }

    #[test]
    fn bound_panes_round_trip_and_reject_string_shapes() {
        let refs = vec![
            AgentPaneRef::Name("claude".to_string()),
            AgentPaneRef::Bound {
                agent: "claude".to_string(),
                session_id: "sess-42".to_string(),
                worktree: None,
            },
        ];
        let json = serde_json::to_string(&refs).expect("serialize");
        // The fresh pane serializes as a bare string (legacy-compatible
        // writes); the bound one as its key/value object.
        assert!(
            json.contains(r#""claude","#),
            "Name stays a bare string: {json:?}"
        );
        let back: Vec<AgentPaneRef> = serde_json::from_str(&json).expect("round trip");
        assert_eq!(back, refs);
        assert_eq!(back[1].session_id(), Some("sess-42"));

        // An object WITHOUT the session id can never pass for `Bound` -
        // and there is no string fallback inside it, so a malformed shape
        // is data corruption, not a legacy list.
        assert!(serde_json::from_str::<AgentPaneRef>(r#"{"agent":"claude"}"#).is_err());
    }

    /// The worktree binding persists on the bound pane ref and stays
    /// backward compatible: a `Bound` object written before worktrees (no
    /// `worktree` key) loads with `None`, and a pane WITHOUT a worktree
    /// serializes byte-identically with the pre-feature writes (the field
    /// is skipped, not written as `null`).
    #[test]
    fn worktree_binding_round_trips_and_stays_legacy_compatible() {
        let pinned = AgentPaneRef::Bound {
            agent: "claude".to_string(),
            session_id: "sess-42".to_string(),
            worktree: Some(crate::git::worktree::PaneWorktree {
                path: "/tmp/morpheus-worktrees/fix-issue".into(),
                branch: "fix-issue".to_string(),
                name: "fix-issue".to_string(),
                assigned_by: crate::git::worktree::AssignedBy::User,
            }),
        };
        let json = serde_json::to_string(&pinned).expect("serialize");
        assert!(json.contains("worktree"), "{json:?}");
        assert!(json.contains("assigned_by"), "{json:?}");
        let back: AgentPaneRef = serde_json::from_str(&json).expect("round trip");
        assert_eq!(back, pinned);
        assert_eq!(
            back.worktree().map(|w| w.branch.as_str()),
            Some("fix-issue")
        );

        // Pre-feature bytes: no `worktree` key → loads as `None`, untagged
        // enum unaffected.
        let legacy_bound = r#"{"agent":"claude","session_id":"sess-9"}"#;
        let old: AgentPaneRef = serde_json::from_str(legacy_bound).expect("legacy bound");
        assert_eq!(old.session_id(), Some("sess-9"));
        assert!(
            old.worktree().is_none(),
            "legacy bound pane has no worktree"
        );

        // A worktree-less pane writes WITHOUT the key (not as null), so its
        // bytes stay identical with pre-feature writers.
        let bare = AgentPaneRef::Bound {
            agent: "kilo".to_string(),
            session_id: "sess-1".to_string(),
            worktree: None,
        };
        let bare_json = serde_json::to_string(&bare).expect("serialize bare");
        assert!(
            !bare_json.contains("worktree"),
            "None must be skipped, not serialized as null: {bare_json:?}"
        );
    }

    /// A sessionless pane keeps its worktree pin through the round trip: a
    /// pane whose rewind abandoned the agent session (and a pane isolated
    /// before its first turn) has nothing to resume, and the bare `Name`
    /// shape would drop the pin on the next restart.
    #[test]
    fn unbound_pane_keeps_its_worktree_pin() {
        let pinned = AgentPaneRef::Unbound {
            agent: "claude".to_string(),
            worktree: crate::git::worktree::PaneWorktree {
                path: "/tmp/morpheus-worktrees/fix".into(),
                branch: "fix".to_string(),
                name: "fix".to_string(),
                assigned_by: crate::git::worktree::AssignedBy::User,
            },
        };
        let json = serde_json::to_string(&pinned).expect("serialize");
        let back: AgentPaneRef = serde_json::from_str(&json).expect("round trip");
        assert_eq!(back, pinned);
        assert_eq!(back.session_id(), None, "no session to resume");
        assert_eq!(back.worktree().map(|w| w.branch.as_str()), Some("fix"));
        assert_eq!(back.agent(), "claude");
        // An object without the pin is still data corruption, never an
        // unbound pane: the required field keeps the untagged repr strict.
        assert!(serde_json::from_str::<AgentPaneRef>(r#"{"agent":"claude"}"#).is_err());
    }

    /// A `/cwd` override survives the round trip with the rest of the pane
    /// identity, and a plain bound pane is never mistaken for one: `cwd` is
    /// the required discriminator of the new shape.
    #[test]
    fn cwd_override_round_trips_and_preserves_the_rest_of_the_identity() {
        let pinned = AgentPaneRef::WithCwd {
            agent: "claude".to_string(),
            cwd: "/tmp/other-project".into(),
            session_id: Some("sess-7".to_string()),
            worktree: None,
            mode: Some(crate::harness::Mode::Ask),
            instance_id: Some("test-pane-7".into()),
            issue_origin: true,
        };
        let json = serde_json::to_string(&pinned).expect("serialize");
        assert!(json.contains("\"cwd\""), "{json:?}");
        let back: AgentPaneRef = serde_json::from_str(&json).expect("round trip");
        assert_eq!(back, pinned);
        assert_eq!(back.cwd(), Some(std::path::Path::new("/tmp/other-project")));
        assert_eq!(back.session_id(), Some("sess-7"));
        assert_eq!(back.mode(), Some(crate::harness::Mode::Ask));
        assert!(back.issue_origin());

        // Applying/clearing the override preserves every other field.
        let cleared = pinned.with_cwd(None);
        assert_eq!(cleared.cwd(), None);
        assert_eq!(cleared.session_id(), Some("sess-7"));
        assert_eq!(cleared.mode(), Some(crate::harness::Mode::Ask));
        assert_eq!(cleared.instance_id(), Some("test-pane-7"));
        assert!(cleared.issue_origin());
        let rebound = cleared.bound_to("sess-8".into(), None);
        assert_eq!(rebound.instance_id(), Some("test-pane-7"));
        assert!(rebound.issue_origin());

        // Legacy bound bytes still land in `Bound` (no cwd key).
        let legacy = serde_json::from_str::<AgentPaneRef>(r#"{"agent":"claude","session_id":"s"}"#)
            .expect("legacy bound");
        assert!(matches!(legacy, AgentPaneRef::Bound { .. }));
        assert_eq!(legacy.cwd(), None);
    }
}
