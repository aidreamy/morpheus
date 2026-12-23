//! The sub-agent activity reducer: the chronological mini-chat one sub-agent
//! session shows while its turn runs, and the transcript it seals when the
//! turn ends.
//!
//! The reducer is display state over the typed [`SubagentEvent`] stream and
//! nothing else: it never touches a terminal, a protocol client or a session
//! handle. It used to live in the TUI's right panel, but the state itself
//! was never TUI-specific - only the renderers around it are. Keeping the
//! reducer here gives every surface that shows an agent conversation (the
//! right panel's pane mirror today, a persisted transcript tomorrow, a web
//! surface later) ONE implementation of "what does this event do to the
//! mini-chat", and lets the event stream and its reducer evolve together
//! instead of the TUI re-deriving the stream's semantics.
//!
//! The reducer is deliberately small and total:
//!
//! - [`SubagentActivity::apply`] is the stream interface: one event in,
//!   whether anything visible changed out (the caller auto-follows only
//!   then, so a no-op event never yanks the viewport).
//! - [`SubagentActivity::seal`] (and its completion/failure shorthands) is
//!   the turn-ending interface: it freezes the live timeline into the
//!   permanent transcript and stops any spinner.
//! - [`SubagentActivity::close_turn`] is the single turn-closing
//!   implementation shared by both render surfaces that show an agent
//!   conversation.

use crate::events::{PlanEntry, SubagentEvent, ToolCallStatus, ToolDiffSummary, ToolKind};
use crate::turn_end::AgentCoworkerTurnEnd;

/// One chronological entry of a running sub-agent's transcript (mini-chat):
/// entries are stored in ARRIVAL order and new ones push the older content
/// up, exactly like the main chat. Tool calls and the plan are updated in
/// place by later events without moving their position.
#[derive(Debug, Clone, PartialEq)]
pub enum SubagentTimelineEntry {
    /// A chunk (or run) of the sub-agent's message text.
    Message { text: String },
    /// The turn's terminal report (completed or partial turn), carrying the
    /// turn stamp so a render surface can tie that report's audio controls
    /// to this entry while it stays in the timeline. Failed turns keep the
    /// plain `Message` entry: there is no answer to speak.
    Report { text: String, turn: u64 },
    /// The sub-agent's thinking (rendered dimmed).
    Thought { text: String },
    /// A chunk (or run) of the USER's own message - history replay only
    /// (`SubagentEvent::UserMessage`): a live pane's prompt echoes through
    /// the pane input, so a live timeline never carries one.
    UserMessage { text: String },
    /// A chunk (or run) of an AGENT's input to the pane - a message another
    /// agent sent through `agents_call` (live-only, like `UserMessage`).
    /// Rendered with the agent rail (a distinct tone from the user's) so
    /// the user sees who is speaking.
    AgentMessage { text: String },
    /// A tool call: announced at its arrival position, patched in place by
    /// `ToolCallUpdate` events with the same id.
    Tool(SubagentToolCall),
    /// The sub-agent's plan: the ACP spec replaces it wholesale; the entry
    /// keeps the position where the plan was first announced.
    Plan { entries: Vec<PlanEntry> },
}

/// Live structured activity of one sub-agent session - the chronological
/// transcript the sub-agent box renders as a mini chat. A RUNNING session
/// grows it live; on completion it is SEALED into the permanent transcript
/// (see [`Self::seal`]) - reasoning, tool rows and narration survive,
/// only the final report text is dropped (the window's markdown body below
/// carries it). Persisted sessions keep rendering from the final JSON
/// envelope.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SubagentActivity {
    /// Transcript entries in arrival order; the newest is the LAST entry.
    pub timeline: Vec<SubagentTimelineEntry>,
    /// Latest usage snapshot: `(context_window, tokens_in_context)`.
    pub usage: Option<(u64, u64)>,
}

/// The affected position in a timeline, for views that measure rows separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityChange {
    Updated(usize),
    /// A new tail displaced the previous one and may have evicted older rows.
    Appended {
        removed_from_start: usize,
    },
    Usage,
}

/// One tool call announced by the sub-agent, kept up to date by
/// `ToolCallUpdate` events with the same id.
#[derive(Debug, Clone, PartialEq)]
pub struct SubagentToolCall {
    /// Unique id of the call within the session.
    pub id: String,
    /// Human-readable title (replaced by updates carrying one).
    pub title: String,
    /// Category of the tool (drives the short name marker when no real
    /// tool name is known).
    pub kind: ToolKind,
    /// The tool's REAL name (`fs_edit`, `find_grep`, …) when the event
    /// source carries one (the internal sub-agent does; an ACP harness's
    /// protocol has no tool name). The row labels itself with THIS - the
    /// same names the main chat's compact renderer shows - instead of the
    /// kind's generic short form. `None`: label by kind.
    pub tool: Option<String>,
    /// Lifecycle status (drives the spinner/✓/✗ marker).
    pub status: ToolCallStatus,
    /// Tail of the latest output text (content text, or a compact rendering
    /// of `raw_output` when no text block was sent).
    pub output_tail: Option<String>,
    /// Tracks whether the tail has been replaced by command output chunks.
    pub terminal_stream: bool,
    /// Compact diff summary when the update carried a `ToolCallContent::Diff`
    /// (file edits): rendered as one `path +N −M` line under the call.
    pub diff: Option<ToolDiffSummary>,
    /// The one input detail worth showing under the tool line (path, query,
    /// URL, command), extracted from the latest raw input when a key matches.
    pub detail: Option<String>,
}

/// Keep a text tail bounded, cutting at a char boundary (`max` bytes of the
/// TAIL survive - the panel shows the most recent activity). Shared by the
/// reducer's archival bounds and the pane's echoed prompt, so the TUI keeps
/// ONE implementation of the tail boundary.
pub fn bounded_tail(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

/// Maximum bytes kept of one tool call's output tail.
const SUBAGENT_TOOL_TAIL_BYTES: usize = 4_000;

fn tool_tail(
    content: Option<&crate::events::ToolOutputBlock>,
    raw_output: Option<&serde_json::Value>,
) -> Option<String> {
    if let Some(content) = content.filter(|content| !content.text.is_empty()) {
        return Some(bounded_tail(&content.text, SUBAGENT_TOOL_TAIL_BYTES));
    }
    raw_output.map(|value| bounded_tail(&value.to_string(), SUBAGENT_TOOL_TAIL_BYTES))
}

/// Maximum bytes kept of one timeline text entry (message or thought) in
/// its ARCHIVAL phase. Chunks coalesce into one growing LIVE entry that is
/// deliberately NOT bounded here - the growing block must grow in HEIGHT
/// so the scroll follows its tail exactly like the main chat's reasoning
/// (see [`SubagentActivity::coalesce_stream_chunk`], the "sliding window"
/// regression note). The archival bound applies when the entry STOPS
/// streaming: demoted from the tail by a newer entry
/// ([`SubagentActivity::push_entry`]) or sealed at turn end
/// ([`SubagentActivity::seal`]). The bound applies to a freshly started
/// entry too (a single chunk may itself exceed the cap - ACP does not
/// bound `ContentBlock::Text`).
pub const SUBAGENT_TEXT_ENTRY_BYTES: usize = 8_000;
/// Maximum transcript entries kept live. A very long turn drops its OLDEST
/// entries - the box is a live mini-chat window, not a full archive.
pub const SUBAGENT_TIMELINE_MAX_ENTRIES: usize = 200;

/// Extract the one input detail worth showing under a tool line from a
/// sub-agent tool call's raw input JSON (the announcement's `raw_input`).
///
/// Generic over CLIs (no per-agent coupling): tool inputs across the ACP
/// agents consistently carry the interesting value under one of a small set
/// of common keys - a path (`path`/`file_path`/`file`), a search query
/// (`query`/`pattern`), a URL (`url`), or a command (`command`). Values are
/// single-line-trimmed and capped; nested values render compact. `None`
/// when the input is not a JSON object or none of the keys matched - the
/// compact JSON tail already shows in that case.
fn tool_input_detail(raw_input: &serde_json::Value) -> Option<String> {
    const DETAIL_KEYS: [&str; 7] = [
        "path",
        "file_path",
        "file",
        "query",
        "pattern",
        "url",
        "command",
    ];
    const MAX_DETAIL_CHARS: usize = 120;

    let object = raw_input.as_object()?;
    for key in DETAIL_KEYS {
        if let Some(found) = object.get(key) {
            let rendered = match found {
                serde_json::Value::String(s) => s.trim().to_string(),
                other => other.to_string(),
            };
            if rendered.is_empty() {
                continue;
            }
            // One line only: newlines would break the single-row layout.
            let mut line = rendered.lines().next().unwrap_or("").to_string();
            if line.chars().count() > MAX_DETAIL_CHARS {
                line = line.chars().take(MAX_DETAIL_CHARS).collect();
                line.push('…');
            }
            return Some(line);
        }
    }
    None
}

/// Which of the four chunk streams a coalescing chunk belongs to. The
/// coalescer (see [`SubagentActivity::coalesce_stream_chunk`]) merges a
/// chunk ONLY into a tail entry of the same stream - any other shape opens
/// a fresh entry at the tail, keeping the timeline chronological like the
/// chat. Four input kinds keep the agent narration, the dimmed reasoning,
/// the user's turns and other agents' inputs in separate growing rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamKind {
    /// The sub-agent's message text.
    Agent,
    /// The sub-agent's thinking.
    Thought,
    /// The user's own message (history replay only).
    User,
    /// An AGENT's input to the pane (`agents_call` - live only). Coalesces
    /// like the other input streams; renders with the agent rail.
    AgentInput,
}

impl SubagentActivity {
    /// Apply one typed sub-agent event to the timeline. Returns whether the
    /// event changed any VISIBLE state: the caller auto-follows the scroll
    /// only then (a no-op event such as `Mode` must not yank the viewport).
    ///
    /// The timeline is chronological (mini-chat): message and thought
    /// chunks COALESCE into the nearest matching tail entry (a stream of
    /// chunks is one growing transcript row, not one row per chunk - see
    /// [`Self::coalesce_stream_chunk`]), tool calls patch their
    /// announcement-position entry by id, and the plan replaces its
    /// existing entry in place - arrival order never changes.
    pub fn apply(&mut self, event: &SubagentEvent) -> bool {
        self.apply_with_change(event).is_some()
    }

    /// Apply an event and report the rows affected by the update.
    pub fn apply_with_change(&mut self, event: &SubagentEvent) -> Option<ActivityChange> {
        match event {
            SubagentEvent::Message { text } => self.coalesce_stream_chunk(text, StreamKind::Agent),
            SubagentEvent::Thought { text } => {
                self.coalesce_stream_chunk(text, StreamKind::Thought)
            }
            SubagentEvent::UserMessage { text } => {
                self.coalesce_stream_chunk(text, StreamKind::User)
            }
            SubagentEvent::AgentMessage { text } => {
                self.coalesce_stream_chunk(text, StreamKind::AgentInput)
            }
            SubagentEvent::ToolCall {
                id,
                title,
                kind,
                status,
                raw_input,
                tool,
                result,
            } => {
                let call = SubagentToolCall {
                    id: id.clone(),
                    title: title.clone(),
                    kind: *kind,
                    tool: tool.clone(),
                    status: *status,
                    // The raw input is usually a JSON object of parameters;
                    // keep its compact JSON form as the initial tail (a
                    // plain string renders as-is).
                    output_tail: result
                        .as_ref()
                        .and_then(|result| {
                            tool_tail(Some(&result.content), result.raw_output.as_ref())
                        })
                        .or_else(|| {
                            raw_input
                                .as_ref()
                                .map(|v| bounded_tail(&v.to_string(), SUBAGENT_TOOL_TAIL_BYTES))
                        }),
                    terminal_stream: false,
                    diff: result
                        .as_ref()
                        .and_then(|result| result.content.diff.clone()),
                    detail: raw_input.as_ref().and_then(tool_input_detail),
                };
                // A re-announcement of a known id patches in place; a new id
                // appends at the current position. The patch must NOT
                // discard progress accumulated by earlier ToolCallUpdates -
                // the output tail and the diff are the UPDATES' data.
                if let Some((index, existing)) =
                    self.timeline.iter_mut().enumerate().rev().find_map(
                        |(index, entry)| match entry {
                            SubagentTimelineEntry::Tool(c) if c.id == *id => Some((index, c)),
                            _ => None,
                        },
                    )
                {
                    existing.title = call.title;
                    existing.kind = call.kind;
                    // A source that names its tools keeps naming them: only
                    // a `Some` overwrites, so an envelope without names (or
                    // a later patch that dropped the field) never erases a
                    // known name back to the generic kind form.
                    if call.tool.is_some() {
                        existing.tool = call.tool;
                    }
                    existing.status = call.status;
                    // Seed the tail from the re-announced input only when
                    // nothing accumulated yet (the first announcement may
                    // have carried no raw input at all).
                    if existing.output_tail.is_none() {
                        existing.output_tail = call.output_tail;
                    }
                    if let Some(diff) = call.diff {
                        existing.diff = Some(diff);
                    }
                    if existing.detail.is_none() {
                        existing.detail = call.detail;
                    }
                    Some(ActivityChange::Updated(index))
                } else {
                    Some(ActivityChange::Appended {
                        removed_from_start: self.push_entry(SubagentTimelineEntry::Tool(call)),
                    })
                }
            }
            SubagentEvent::ToolCallUpdate {
                id,
                status,
                title,
                raw_output,
                content,
                properties,
                output_delta,
            } => {
                // Only a patch that actually changed the visible call counts
                // as an update (a no-op update must not yank the viewport).
                let mut changed = false;
                let (index, call) =
                    self.timeline
                        .iter_mut()
                        .enumerate()
                        .rev()
                        .find_map(|(index, entry)| match entry {
                            SubagentTimelineEntry::Tool(c) if c.id == *id => Some((index, c)),
                            _ => None,
                        })?;
                if let Some(status) = status
                    && call.status != *status
                {
                    call.status = *status;
                    changed = true;
                }
                if let Some(title) = title
                    && call.title != *title
                {
                    call.title = title.clone();
                    changed = true;
                }
                if let Some(properties) = properties {
                    if let Some(kind) = properties.kind
                        && call.kind != kind
                    {
                        call.kind = kind;
                        changed = true;
                    }
                    if let Some(tool) = &properties.tool
                        && call.tool.as_ref() != Some(tool)
                    {
                        call.tool = Some(tool.clone());
                        changed = true;
                    }
                    if let Some(input) = &properties.raw_input {
                        let detail = tool_input_detail(input);
                        if call.detail != detail {
                            call.detail = detail;
                            changed = true;
                        }
                    }
                }
                if let Some(tail) = tool_tail(
                    content.as_ref(),
                    if call.terminal_stream {
                        None
                    } else {
                        raw_output.as_ref()
                    },
                ) && call.output_tail.as_ref() != Some(&tail)
                {
                    call.output_tail = Some(tail);
                    changed = true;
                }
                if let Some(delta) = output_delta.as_ref().filter(|delta| !delta.is_empty()) {
                    if !call.terminal_stream {
                        call.output_tail = None;
                        call.terminal_stream = true;
                    }
                    let tail = call.output_tail.get_or_insert_with(String::new);
                    tail.push_str(delta);
                    *tail = bounded_tail(tail, SUBAGENT_TOOL_TAIL_BYTES);
                    changed = true;
                }
                if let Some(content) = content
                    && call.diff != content.diff
                {
                    call.diff = content.diff.clone();
                    changed = true;
                }
                changed.then_some(ActivityChange::Updated(index))
            }
            SubagentEvent::Plan { entries } => {
                // The ACP spec replaces the plan wholesale; the entry keeps
                // the position where the plan was first announced.
                if let Some((index, plan)) = self.timeline.iter_mut().enumerate().rev().find_map(
                    |(index, entry)| match entry {
                        SubagentTimelineEntry::Plan { entries } => Some((index, entries)),
                        _ => None,
                    },
                ) {
                    let changed = *plan != *entries;
                    *plan = entries.clone();
                    changed.then_some(ActivityChange::Updated(index))
                } else {
                    Some(ActivityChange::Appended {
                        removed_from_start: self.push_entry(SubagentTimelineEntry::Plan {
                            entries: entries.clone(),
                        }),
                    })
                }
            }
            SubagentEvent::Usage {
                context_window,
                tokens_in_context,
            } => {
                let next = Some((*context_window, *tokens_in_context));
                if self.usage != next {
                    self.usage = next;
                    Some(ActivityChange::Usage)
                } else {
                    None
                }
            }
            // No live-state impact; a renderer may show these in a header.
            SubagentEvent::Mode { .. } | SubagentEvent::SessionInfo { .. } => None,
            // `#[non_exhaustive]`: future variants are ignored safely.
            _ => None,
        }
    }

    /// Seal the live timeline into the window's PERMANENT transcript:
    /// completion and failure no longer wipe it. Wiping erased the
    /// sub-agent's reasoning and tool narration the moment its report
    /// arrived - exactly when the user tried to re-read them. The sealed
    /// transcript keeps rendering under the echoed prompt, above the body,
    /// on every finished window.
    ///
    /// `completed` picks the two per-path details:
    /// - The final Message entry. On completion the report body rendered
    ///   below usually IS that text (the `TurnClosure` contract - the
    ///   report is the last message segment), so keeping it would print
    ///   the answer twice: the entry is dropped WHEN its text is actually
    ///   contained in `report_body`. A body that does not carry it keeps
    ///   the entry - a background failure notification ("no output was
    ///   produced"), a report truncated past the message, a turn that
    ///   ended right after a tool call (the closure's `previous`
    ///   fallback). On failure the body is the harness error and the
    ///   transcript is all that remains of the sub-agent's work - every
    ///   entry stays.
    /// - Calls still `InProgress` never received their result update
    ///   before the turn ended; they seal `Completed` on success (the
    ///   result usually raced behind the report event - the harness pairs
    ///   every call with a result) and `Failed` on failure - either way
    ///   they stop spinning on a finished window. Plan entries keep their
    ///   last status: one left InProgress at turn end reflects the
    ///   sub-agent's own final state, and fabricating a Completed mark
    ///   would misreport unfinished work.
    pub fn seal(&mut self, completed: bool, report_body: Option<&str>) {
        // Only the CURRENT turn's streamed answer may dedupe against the
        // report. The opening input entry (`open_turn_input`) is the turn
        // boundary: a turn that streamed no `Message` (tool-only work) must
        // leave the PREVIOUS turn's archived answer untouched. Without an
        // opening input (a history replay) the whole timeline is searched,
        // preserving the legacy behavior.
        let turn_start = self
            .timeline
            .iter()
            .rposition(|e| {
                matches!(
                    e,
                    SubagentTimelineEntry::UserMessage { .. }
                        | SubagentTimelineEntry::AgentMessage { .. }
                )
            })
            .map_or(0, |pos| pos + 1);
        if completed
            && let Some(pos) = self.timeline[turn_start..]
                .iter()
                .rposition(|e| matches!(e, SubagentTimelineEntry::Message { .. }))
                .map(|pos| pos + turn_start)
        {
            // Same raw stream on both sides: the entry holds the message's
            // UNCLAMPED live text (the flow contract - no demotion happened
            // since it streamed), the body its full text, so containment
            // holds on the normal path - and degrades to KEEPING the entry,
            // never to losing content. A body carrying only the entry's
            // eventual 8k tail would flip the check to "kept" (the answer
            // would print twice): no current caller does that -
            // `seal_completed` receives the full final output before any
            // truncation.
            let in_body = match (&self.timeline[pos], report_body) {
                (SubagentTimelineEntry::Message { text }, Some(body)) => body.contains(text.trim()),
                _ => false,
            };
            if in_body {
                self.timeline.remove(pos);
            }
        }
        for entry in &mut self.timeline {
            if let SubagentTimelineEntry::Tool(call) = entry
                && call.status == ToolCallStatus::InProgress
            {
                call.status = if completed {
                    ToolCallStatus::Completed
                } else {
                    ToolCallStatus::Failed
                };
            }
            // Archival phase: the turn ended, every entry stops streaming.
            // The live tail grew UNBOUNDED while it streamed (the flow
            // contract); now it compresses to its 8k archival tail - a
            // discrete, one-time layout step, the same shape every other
            // entry already carries. Idempotent (a no-op under the cap).
            Self::clamp_entry_text(entry);
        }
    }

    /// `seal(true, body)` at the completion path: the report body carries
    /// the final message, so the transcript seals without it - unless the
    /// body does not actually contain that text (see [`Self::seal`]).
    pub fn seal_completed(&mut self, report_body: &str) {
        self.seal(true, Some(report_body));
    }

    /// `seal(false, _)` at the failure path: the body is the harness
    /// error, so the transcript seals in FULL.
    pub fn seal_failed(&mut self) {
        self.seal(false, None);
    }

    /// Merge one streamed message/thought chunk into the timeline.
    ///
    /// The mini-chat contract is CHRONOLOGICAL: a stream chunk coalesces
    /// into the timeline's TAIL entry only when it is the same kind (a run
    /// of deltas of one stream is one growing row); anything else - a
    /// different stream kind, a tool/plan entry, a turn input - opens a
    /// FRESH entry at the tail. The newest content is always the LAST
    /// entry, and the box scrolls in arrival order exactly like the chat.
    ///
    /// The coalescer once scanned BACK to the nearest same-kind entry,
    /// because a model that interleaves reasoning and text deltas inside
    /// one response then opened a new sub-block per alternation (the
    /// "reasoning in columns" report - rows using a fraction of the
    /// width). But the backscan let a new reasoning chunk cross the
    /// narration that followed the previous reasoning burst and merge into
    /// the OLD thought block ABOVE it: the conclusion stayed pinned low
    /// while newer reasoning rendered higher - the mini-chat read
    /// backwards. Chronological order is the contract the chat itself
    /// keeps; per-alternation entries are the faithful transcript of an
    /// interleaved stream, each wrapped full-width.
    ///
    /// A whitespace-only chunk NEVER opens a fresh entry - it may only
    /// merge into a matching tail. This is the same rule the chat's
    /// `Token` handler applies ("leading whitespace before any text must
    /// never open a blank bubble"): providers emit stray blank chunks
    /// BEFORE the reasoning starts, and the invisible entry opened by one
    /// let a later merge capture the answer's text INTO that
    /// pre-reasoning row. A newline-carrying whitespace delta still
    /// MERGES into a matching tail - paragraph breaks mid-stream are real
    /// content (the chat keeps the same distinction).
    ///
    /// Returns whether VISIBLE text changed: `false` for a whitespace-only
    /// chunk with no matching open entry, so the caller does not yank the
    /// viewport on an invisible no-op.
    fn coalesce_stream_chunk(&mut self, text: &str, kind: StreamKind) -> Option<ActivityChange> {
        // TAIL-ONLY coalescing: only the timeline's LAST entry may absorb a
        // chunk, and only when it is the same stream kind. Any other shape -
        // a different kind, a tool/plan entry, a turn input - opens a fresh
        // entry at the tail. The newest content is therefore always the last
        // entry, and the box scrolls in arrival order like the chat.
        if let Some(acc) = self.timeline.last_mut().and_then(|entry| match entry {
            SubagentTimelineEntry::Message { text: acc } if kind == StreamKind::Agent => Some(acc),
            SubagentTimelineEntry::Thought { text: acc } if kind == StreamKind::Thought => {
                Some(acc)
            }
            SubagentTimelineEntry::UserMessage { text: acc } if kind == StreamKind::User => {
                Some(acc)
            }
            SubagentTimelineEntry::AgentMessage { text: acc } if kind == StreamKind::AgentInput => {
                Some(acc)
            }
            _ => None,
        }) {
            acc.push_str(text);
            // The LIVE tail is NEVER bounded here: the growing entry must
            // keep growing in HEIGHT, exactly like the chat's `Reasoning`
            // part (the whole text is kept and re-measured every frame).
            // Bounding a coalescing entry turns it into a SLIDING WINDOW -
            // every delta cuts the head and appends the tail, the block's
            // height stays capped, the scroll stops moving, the content
            // above stays static, and the reasoning text slides UP inside
            // its own constant-height band and vanishes at the block's top
            // edge instead of expurging the flow above it (the "reasoning
            // rolando e sumindo" pane bug). The 8k archival bound applies
            // when the entry STOPS streaming - see `push_entry` and `seal`.
            return Some(ActivityChange::Updated(self.timeline.len() - 1));
        }
        // Whitespace-only chunks never OPEN an entry: an invisible blank row
        // would sit before the reasoning it precedes and a later merge would
        // capture the answer text into it, inverting the displayed order. A
        // newline-carrying whitespace delta must still MERGE into an open
        // tail entry - paragraph breaks mid-stream are real content (the
        // chat keeps the same distinction). Nothing visible changed, so the
        // caller must not auto-scroll for it.
        if text.trim().is_empty() {
            return None;
        }
        // The birth chunk is NOT clamped: the entry opens as the live tail
        // and must keep its full content (a single oversized delta included)
        // so the block grows with it, exactly like the chat. The archival
        // clamp lands when the entry is DEMOTED (see `push_entry`) or the
        // turn seals (see `seal`).
        let removed_from_start = self.push_entry(match kind {
            StreamKind::Agent => SubagentTimelineEntry::Message {
                text: text.to_string(),
            },
            StreamKind::Thought => SubagentTimelineEntry::Thought {
                text: text.to_string(),
            },
            StreamKind::User => SubagentTimelineEntry::UserMessage {
                text: text.to_string(),
            },
            StreamKind::AgentInput => SubagentTimelineEntry::AgentMessage {
                text: text.to_string(),
            },
        });
        Some(ActivityChange::Appended { removed_from_start })
    }

    /// Apply the archival 8k bound to ONE timeline entry's text payload.
    /// Tool/plan entries carry no free text to bound. The bound marks the
    /// entry's ARCHIVAL phase - see [`Self::push_entry`] and [`Self::seal`]
    /// for where it applies; the LIVE tail is never clamped here.
    ///
    /// The asymmetry is intentional: stream chunks open their entry
    /// UNCLAMPED at birth ([`Self::coalesce_stream_chunk`] - the growing
    /// block must grow in height like the chat) and clamp only when they
    /// STOP streaming, while `open_turn_input`'s inputs arrive WHOLE (never
    /// streamed, never coalesced) and are clamped at birth directly there.
    fn clamp_entry_text(entry: &mut SubagentTimelineEntry) {
        match entry {
            SubagentTimelineEntry::Message { text }
            | SubagentTimelineEntry::Report { text, .. }
            | SubagentTimelineEntry::Thought { text }
            | SubagentTimelineEntry::UserMessage { text }
            | SubagentTimelineEntry::AgentMessage { text } => {
                *text = bounded_tail(text, SUBAGENT_TEXT_ENTRY_BYTES);
            }
            SubagentTimelineEntry::Tool(_) | SubagentTimelineEntry::Plan { .. } => {}
        }
    }

    /// Append one transcript entry, bounding the timeline: a very long turn
    /// could otherwise grow it without limit, so the OLDEST entries are
    /// dropped (the box shows the live mini-chat; the final report still
    /// carries the complete content once the turn ends).
    fn push_entry(&mut self, entry: SubagentTimelineEntry) -> usize {
        // The entry being DEMOTED from the tail position ends its streamed
        // phase at this exact moment: whatever it accumulated live (and
        // grew unbounded - the flow contract above) compresses to its 8k
        // tail here, ONCE, as a discrete step - the same archive shape
        // every other entry in the timeline carries. The NEW entry is NOT
        // clamped at birth: it is the live tail now and must keep its full
        // first chunk (a single oversized delta included) so the block
        // grows with its whole content, like the chat.
        if let Some(prev) = self.timeline.last_mut() {
            Self::clamp_entry_text(prev);
        }
        self.timeline.push(entry);
        let removed = self
            .timeline
            .len()
            .saturating_sub(SUBAGENT_TIMELINE_MAX_ENTRIES);
        self.timeline.drain(..removed);
        removed
    }

    /// Open a turn with the caller's input text: a FRESH `UserMessage` (the
    /// user's own prompt) or `AgentMessage` (another agent's `agents_call`
    /// input) entry, NEVER coalesced into an older one. Tail-only
    /// coalescing in [`Self::coalesce_stream_chunk`] never merges across a
    /// shape mismatch, so the fresh entry ALSO shields the previous turn:
    /// the next answer's chunks stop at it instead of merging into the
    /// older block (a plain `apply` here would merge consecutive
    /// tool-less turns' inputs into a single row - "foobar" for prompts
    /// "foo" then "bar" - and the following answer would join them). A
    /// later chunk of the SAME turn still merges into this entry through
    /// the normal `apply` path. Whitespace-only input opens nothing (the
    /// same invisible-row guard `coalesce_stream_chunk` keeps).
    pub fn open_turn_input(&mut self, text: &str, user: bool) {
        if text.trim().is_empty() {
            return;
        }
        let text = bounded_tail(text, SUBAGENT_TEXT_ENTRY_BYTES);
        self.push_entry(if user {
            SubagentTimelineEntry::UserMessage { text }
        } else {
            SubagentTimelineEntry::AgentMessage { text }
        });
    }

    /// Close a turn: seal the live timeline, then append the turn's terminal
    /// report as its LAST entry - the single turn-closing implementation for
    /// BOTH render surfaces that show an agent conversation:
    ///
    /// - the `/agents` live pane (`AgentPane::finish_turn`), and
    /// - the right panel's pane mirror, which inherits the CLOSED timeline
    ///   through the pane sync and must never re-derive the closure itself
    ///   (a mirror that rewrote the report into a separate window body
    ///   rendered that body below the NEXT turn's input - the read order
    ///   inverted: input above the previous turn's output. Keeping the
    ///   report inside the chronological timeline is what makes the
    ///   multi-turn mirror read like the chat).
    ///
    /// `end` picks the two per-path details (the same rule
    /// `AgentsPaneDone` applies):
    /// - `failed` = `error` | `cancelled`. On failure the body is the
    ///   harness error and the transcript is all that remains of the
    ///   agent's work - every entry stays, and the report lands prefixed
    ///   with `[turn <reason>]`.
    /// - On success the streamed report usually IS the last Message entry
    ///   (the `TurnClosure` contract), so `seal` drops that entry when its
    ///   text is contained in `output` - otherwise the answer would print
    ///   twice. A body that does not carry it (a turn that ended right
    ///   after a tool call, a truncated report) keeps the entry: degrades
    ///   to keeping, never to losing content. Calls still `InProgress` seal
    ///   `Completed` on success / `Failed` on failure.
    ///
    /// The appended entry is bounded like every timeline text entry (a
    /// single chunk may itself exceed the cap - see
    /// [`bounded_tail`]/`SUBAGENT_TEXT_ENTRY_BYTES`).
    pub fn close_turn(&mut self, output: &str, end: AgentCoworkerTurnEnd, turn: u64) {
        let failed = end.is_failure();
        self.seal(!failed, Some(output));
        // A failure is not an answer to speak: its harness error stays a
        // plain `Message` entry (the same shape it always had).
        if failed {
            let marker = if end.is_marked() {
                format!("\n\n[turn {}] {output}", end.as_str())
            } else {
                output.to_string()
            };
            self.apply(&SubagentEvent::Message { text: marker });
            return;
        }
        // A `partial` report is NOT a failure (its text already streamed and
        // must dedupe above) but it IS marked: the reader has to be able to
        // tell "the pane finished" from "the pane was cut off and this is
        // what it had". `end_turn` stays bare - the normal case carries no
        // noise.
        //
        // After `seal` dropped the streamed copy, the report lands as its
        // OWN archival `Report` entry - never through the live coalescer,
        // which would append it to a preceding `Message` tail (an earlier
        // turn's answer). The marker is preserved verbatim; only the report
        // body is truncated to the entry budget it leaves available.
        let text = if end == AgentCoworkerTurnEnd::Partial {
            let marker = format!("\n\n[turn {}] ", end.as_str());
            let budget = SUBAGENT_TEXT_ENTRY_BYTES.saturating_sub(marker.len());
            format!("{marker}{}", bounded_tail(output, budget))
        } else if end.is_marked() {
            format!("\n\n[turn {}] {output}", end.as_str())
        } else {
            bounded_tail(output, SUBAGENT_TEXT_ENTRY_BYTES)
        };
        self.push_entry(SubagentTimelineEntry::Report { text, turn });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_call_event(id: &str, title: &str) -> SubagentEvent {
        SubagentEvent::ToolCall {
            id: id.to_string(),
            title: title.to_string(),
            kind: ToolKind::Read,
            status: ToolCallStatus::InProgress,
            tool: None,
            raw_input: Some(serde_json::json!({"path": "a.txt"})),
            result: None,
        }
    }

    /// The dedup is CONTAINMENT-based: the final Message entry is dropped
    /// only when the report body actually carries its text. A body that
    /// does not (the TurnClosure fallback shape - a body that is not the
    /// timeline's last message) keeps the entry instead of losing content.
    #[test]
    fn seal_keeps_the_final_message_when_the_body_does_not_carry_it() {
        let mut activity = SubagentActivity::default();
        activity.apply(&SubagentEvent::Message {
            text: "earlier narration".to_string(),
        });
        // A tool call between the two messages forces separate entries
        // (consecutive Message chunks coalesce into one growing entry).
        activity.apply(&tool_call_event("c1", "Reading a"));
        activity.apply(&SubagentEvent::Message {
            text: "the real final message".to_string(),
        });

        // The body is something else entirely (closure fallback, truncated
        // report): no dedup - every entry stays.
        activity.seal(true, Some("a different body"));
        assert_eq!(activity.timeline.len(), 3);
        assert!(matches!(
            &activity.timeline[2],
            SubagentTimelineEntry::Message { text } if text == "the real final message"
        ));

        // The body IS the final message: it dedupes away (the narration and
        // the tool row stay; the InProgress call sealed Completed on the
        // pass above).
        activity.seal(true, Some("the real final message"));
        assert_eq!(activity.timeline.len(), 2);
        assert!(matches!(
            &activity.timeline[0],
            SubagentTimelineEntry::Message { text } if text == "earlier narration"
        ));
        assert!(matches!(
            &activity.timeline[1],
            SubagentTimelineEntry::Tool(call) if call.status == ToolCallStatus::Completed
        ));
    }

    /// `close_turn` closes the transcript according to the END it carries:
    /// a `partial` report is NOT a failure (its streamed text dedupes and
    /// the open call seals Completed) but lands with a `[turn partial]`
    /// marker, while an `error` report seals as a failure (entries stay,
    /// the call seals Failed) and lands with a `[turn error]` marker. A
    /// clean `end_turn` appends the report bare.
    #[test]
    fn close_turn_marks_the_partial_and_error_reports() {
        // Partial: the report text already streamed into the last message,
        // so it dedupes; the call seals Completed and the report lands
        // marked as partial in a fresh entry after the tool row.
        let mut activity = SubagentActivity::default();
        activity.open_turn_input("do the work", true);
        activity.apply(&tool_call_event("c1", "Reading a"));
        activity.apply(&SubagentEvent::Message {
            text: "the partial report".to_string(),
        });
        activity.close_turn("the partial report", AgentCoworkerTurnEnd::Partial, 7);
        assert_eq!(activity.timeline.len(), 3);
        assert!(matches!(
            &activity.timeline[1],
            SubagentTimelineEntry::Tool(call) if call.status == ToolCallStatus::Completed
        ));
        assert!(matches!(
            &activity.timeline[2],
            SubagentTimelineEntry::Report { text, turn }
                if text == "\n\n[turn partial] the partial report" && *turn == 7
        ));

        // Error: a failure keeps every entry (no dedupe) and seals the
        // open call Failed; the report lands marked as an error.
        let mut activity = SubagentActivity::default();
        activity.open_turn_input("do the work", true);
        activity.apply(&tool_call_event("c1", "Reading a"));
        activity.close_turn("the harness error", AgentCoworkerTurnEnd::Error, 8);
        assert_eq!(activity.timeline.len(), 3);
        assert!(matches!(
            &activity.timeline[1],
            SubagentTimelineEntry::Tool(call) if call.status == ToolCallStatus::Failed
        ));
        assert!(matches!(
            &activity.timeline[2],
            SubagentTimelineEntry::Message { text }
                if text == "\n\n[turn error] the harness error"
        ));

        // A clean end_turn appends the report bare (no marker).
        let mut activity = SubagentActivity::default();
        activity.open_turn_input("do the work", true);
        activity.close_turn("the report", AgentCoworkerTurnEnd::EndTurn, 9);
        assert!(matches!(
            activity.timeline.last(),
            Some(SubagentTimelineEntry::Report { text, turn }) if text == "the report" && *turn == 9
        ));
    }

    #[test]
    fn close_turn_partial_appends_its_own_entry_without_touching_the_previous_answer() {
        let mut activity = SubagentActivity::default();
        // Previous turn already archived: prompt + answer.
        activity.open_turn_input("first", true);
        activity.apply(&SubagentEvent::Message {
            text: "first answer".to_string(),
        });
        activity.close_turn("first answer", AgentCoworkerTurnEnd::EndTurn, 1);

        // The current turn streamed no Message (tool-only work) and closes
        // partial with the SAME text as the previous answer: turn-scoped
        // deduplication must not mistake that archived answer for the current
        // stream, and the marked report must be a fresh entry rather than
        // merging into it.
        activity.open_turn_input("second", true);
        activity.apply(&tool_call_event("c1", "Reading a"));
        activity.close_turn("first answer", AgentCoworkerTurnEnd::Partial, 2);

        assert!(activity.timeline.iter().any(|e| matches!(
            e,
            SubagentTimelineEntry::Report { text, .. } if text == "first answer"
        )));
        assert!(matches!(
            activity.timeline.last(),
            Some(SubagentTimelineEntry::Report { text, turn })
                if text == "\n\n[turn partial] first answer" && *turn == 2
        ));
        assert!(matches!(
            &activity.timeline[activity.timeline.len() - 2],
            SubagentTimelineEntry::Tool(call) if call.status == ToolCallStatus::Completed
        ));
    }

    #[test]
    fn close_turn_partial_keeps_a_retained_message_and_appends_its_report() {
        let mut activity = SubagentActivity::default();
        activity.open_turn_input("turn", true);
        activity.apply(&SubagentEvent::Message {
            text: "streamed tail".to_string(),
        });

        // The report does not carry the streamed text, so `seal` keeps the
        // Message; the marked partial must still land as its own entry.
        activity.close_turn("different partial", AgentCoworkerTurnEnd::Partial, 3);

        assert!(activity.timeline.iter().any(|e| matches!(
            e,
            SubagentTimelineEntry::Message { text } if text == "streamed tail"
        )));
        assert!(matches!(
            activity.timeline.last(),
            Some(SubagentTimelineEntry::Report { text, .. })
                if text == "\n\n[turn partial] different partial"
        ));
        assert_eq!(
            activity
                .timeline
                .iter()
                .filter(|e| matches!(
                    e,
                    SubagentTimelineEntry::Message { .. } | SubagentTimelineEntry::Report { .. }
                ))
                .count(),
            2,
            "the retained stream and the marked report stay separate entries"
        );
    }

    #[test]
    fn tool_input_detail_extracts_common_keys() {
        assert_eq!(
            tool_input_detail(&serde_json::json!({"path": "src/main.rs"})),
            Some("src/main.rs".to_string())
        );
        assert_eq!(
            tool_input_detail(&serde_json::json!({"query": "find the bug"})),
            Some("find the bug".to_string())
        );
        assert_eq!(
            tool_input_detail(&serde_json::json!({"url": "https://example.com"})),
            Some("https://example.com".to_string())
        );
        // Key priority: path before file.
        assert_eq!(
            tool_input_detail(&serde_json::json!({"path": "a", "file": "b"})),
            Some("a".to_string())
        );
        // Non-object / no match / empty value → None.
        assert_eq!(tool_input_detail(&serde_json::json!("plain")), None);
        assert_eq!(tool_input_detail(&serde_json::json!({"other": 1})), None);
        assert_eq!(tool_input_detail(&serde_json::json!({"path": ""})), None);
    }

    #[test]
    fn tool_input_detail_is_single_line_and_capped() {
        let multiline = serde_json::json!({"command": "one\ntwo\nthree"});
        assert_eq!(tool_input_detail(&multiline), Some("one".to_string()));
        let long = "x".repeat(300);
        let detail = tool_input_detail(&serde_json::json!({"path": long})).unwrap();
        assert!(detail.chars().count() <= 121); // 120 + the ellipsis
        assert!(detail.ends_with('…'));
    }
}
