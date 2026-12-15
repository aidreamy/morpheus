//! How one sub-agent turn ended - the vocabulary shared by the typed event
//! stream's readers.
//!
//! Every reader of [`AgentCoworkerTurnEnd`] is a sub-agent consumer: the
//! report block a requester receives, the `agents_call` registry, and the
//! activity reducer's turn-closing interface
//! ([`crate::activity::SubagentActivity::close_turn`]). It used to live in
//! the harness because the coworker loops close turns, but that put the
//! reducer on the wrong side of the dependency: a display-only transcript
//! cannot depend on a harness. The harness now consumes this enum and
//! re-exports it, so the `morpheus::harness::agent_coworkers` paths stay
//! the same and the vocabulary lives beside the streams that carry it.

/// How one coworker turn ended - the ONE vocabulary shared by the coworker UI
/// (`AgentsPaneDone::stop_reason`), the `agents_call` registry and the
/// report block its requester reads. Two invariants this type exists to
/// enforce:
///
/// - **`cancelled` means an explicit interruption** (e.g. the user's Ctrl+X
///   or the Manager's `agents_stop`). It is
///   never a bucket for "the loop gave up". A turn that ended on its own
///   without a report is [`Self::Incomplete`] - a defect to surface, not a
///   cancellation to hide behind. The old code collapsed both into one
///   `cancelled` string and a single "stopped or errored" message, which
///   made an improper stop read exactly like a deliberate user interrupt.
/// - **A coworker turn always produces a report.** When the loop closed without
///   a closure, the coworker's last assistant text is delivered as
///   [`Self::Partial`]: the requester paid for a turn (background
///   `agents_call` conversations wait on it) and must receive whatever it
///   produced.
///
/// The wire spelling is snake_case (`as_str`) because it is persisted in
/// `SubAgentCallOutput.stop_reason` and compared by
/// [`crate::activity::SubagentActivity::close_turn`]; the [`Self::parse`]
/// direction is deliberately total (unknown → [`Self::EndTurn`])
/// so a future variant from a newer build never traps an older reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentCoworkerTurnEnd {
    /// The loop closed with its final text (a real `Closure`).
    #[default]
    EndTurn,
    /// A FALLBACK report: the loop closed without a closure, so the last
    /// assistant text is delivered instead. It may well describe pending
    /// work ("now I'll edit core.rs") - the requester is told so.
    Partial,
    /// No report text exists at all: the loop closed with nothing written
    /// (an empty/exhausted stream, a guard stop over pure tool work).
    /// Never a legitimate end state for a coworker turn.
    Incomplete,
    /// The turn failed (connector error, spawn failure, panic).
    Error,
    /// The turn was explicitly interrupted or the coworker was removed.
    Cancelled,
}

impl AgentCoworkerTurnEnd {
    /// The persisted/wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EndTurn => "end_turn",
            Self::Partial => "partial",
            Self::Incomplete => "incomplete",
            Self::Error => "error",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parse the wire spelling. Total by design (see the type docs).
    ///
    /// Accepts BOTH vocabularies that reach this type: the morpheus-coworker one
    /// ([`Self::as_str`]) and the ACP `StopReason` one the external agents
    /// report (`crate::acp`, `stop_reason_str`). The ACP side matters as
    /// much as the local one - external coworkers are the majority - and
    /// its truncation shapes are NOT `end_turn`:
    ///
    /// - `max_tokens` / `max_turn_requests` → [`Self::Partial`]: the agent
    ///   ran out of budget mid-work. There IS text, and it may well be a
    ///   narration of work it never got to do - exactly the case the
    ///   requester must be warned about. Mapping these to `EndTurn` (the
    ///   catch-all) would present a truncated report as a conclusion to
    ///   every ACP requester.
    /// - `refusal` stays [`Self::EndTurn`]: a refusal is a deliberate,
    ///   terminal answer. `Partial` would tell the requester to send
    ///   `continue`, i.e. to re-ask something the agent already declined.
    ///
    /// An unknown spelling still reads as [`Self::EndTurn`]: a completed
    /// turn is the only reading that never fabricates a failure.
    #[must_use]
    pub fn parse(reason: &str) -> Self {
        match reason {
            "partial" | "max_tokens" | "max_turn_requests" => Self::Partial,
            "incomplete" => Self::Incomplete,
            "error" => Self::Error,
            "cancelled" => Self::Cancelled,
            _ => Self::EndTurn,
        }
    }

    /// Whether the transcript must seal as FAILED: every entry is kept and
    /// the marker is prefixed. [`Self::Partial`] is deliberately NOT a
    /// failure - it carries a real report whose text already streamed into
    /// the timeline, so it must dedupe like a completed turn.
    #[must_use]
    pub const fn is_failure(self) -> bool {
        matches!(self, Self::Incomplete | Self::Error | Self::Cancelled)
    }

    /// Whether the turn gets a `[turn <reason>]` marker at all. Only a clean
    /// `end_turn` renders its report bare.
    #[must_use]
    pub const fn is_marked(self) -> bool {
        !matches!(self, Self::EndTurn)
    }
}
