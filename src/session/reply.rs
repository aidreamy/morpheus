//! The reply attempt: one streaming try inside a turn.
//!
//! Session-agnostic and pure. A [`ReplyAttempt`] binds the attempt to a
//! transcript message (by ID, so it survives a reload), stages text and
//! reasoning deltas until the first visible one, and replaces a failed partial
//! in place when the provider retries mid-stream. It never performs telemetry,
//! persistence, speech or rendering: the surface reacts to the returned
//! [`ReplyEffect`].

use crate::types::{Message, MessageRole, Part, Session, TextPart, now_ms};

/// What one reduction did, for the surface to react to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyEffect {
    /// Nothing visible changed: an empty delta, or leading whitespace staged
    /// until real text arrives.
    Unchanged,
    /// Visible content changed: repaint.
    Changed,
    /// A new assistant message opened: repaint and record telemetry.
    Opened,
}

#[derive(Debug, Clone)]
enum Slot {
    /// The message this attempt is streaming into.
    Streaming(String),
    /// A failed partial the provider is retrying: the retried stream's first
    /// real delta replaces it in place (same message id and position).
    Retrying(String),
}

impl Slot {
    fn message_id(&self) -> &str {
        match self {
            Self::Streaming(id) | Self::Retrying(id) => id,
        }
    }
}

/// One streaming attempt: which transcript message it owns, plus the text and
/// reasoning staged before the first visible delta.
///
/// Stored per session by the caller (the TUI keys it by session id; the desktop
/// holds one per chat), so the module itself never sees a session identity.
#[derive(Debug, Default)]
pub struct ReplyAttempt {
    slot: Option<Slot>,
    leading_text: String,
    leading_reasoning: String,
    /// Last index the attempt's slot resolved to. Reused only while that
    /// transcript slot still holds the expected message id (a reload or a
    /// removal can move it); otherwise the ID search takes over.
    last_index: Option<usize>,
}

impl ReplyAttempt {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A new streaming attempt starts (`BeginAssistant`): what follows belongs
    /// to this attempt. A live streaming target is flushed and dropped so a
    /// fresh bubble opens; a retrying target is kept so the retried stream
    /// replaces it.
    pub fn begin(&mut self, session: &mut Session) {
        if matches!(self.slot, Some(Slot::Streaming(_))) {
            // The retiring attempt's staged trailing whitespace belongs to
            // it: flush it before the slot is dropped. The live coalescer
            // semantics are unchanged - only the timing of the flush moves.
            self.flush_staged(session);
            self.slot = None;
            self.last_index = None;
        }
        self.leading_text.clear();
        self.leading_reasoning.clear();
    }

    /// The provider retried a mid-stream failure (`ClearAssistant`): keep the
    /// partial in place and replace it when replacement text arrives.
    pub fn retry(&mut self) {
        match self.slot.take() {
            Some(Slot::Streaming(id)) => self.slot = Some(Slot::Retrying(id)),
            other => self.slot = other,
        }
        self.leading_text.clear();
        self.leading_reasoning.clear();
    }

    /// A tool call ends the current attempt: the answer is complete.
    ///
    /// A retried partial whose replacement arrived as a tool call (no text
    /// and no reasoning in between) can never re-stream, so it is discarded
    /// here instead of lingering on screen for the rest of the turn. The
    /// attempt boundary then resets, so text after the tool opens a fresh
    /// bubble.
    pub fn tool_call(&mut self, session: &mut Session) {
        self.finish(session);
        self.begin(session);
    }

    /// Append an answer delta.
    ///
    /// A whitespace run (leading or mid-stream) is staged and flushed in
    /// order with the next real delta (or by [`Self::finish`], when the
    /// stream ends on one): no empty bubble opens, the spinner never churns
    /// on noise, and no space is lost, so inter-word spacing, indentation
    /// and a trailing paragraph break survive.
    pub fn append(&mut self, text: &str, session: &mut Session) -> ReplyEffect {
        if text.is_empty() {
            return ReplyEffect::Unchanged;
        }
        if text.trim().is_empty() {
            self.leading_text.push_str(text);
            return ReplyEffect::Unchanged;
        }
        if !self.leading_text.is_empty() {
            self.leading_text.push_str(text);
        }
        let text = if self.leading_text.is_empty() {
            text.to_owned()
        } else {
            std::mem::take(&mut self.leading_text)
        };
        let (index, opened) = self.target(session);
        push_text(session, index, text);
        effect(opened)
    }

    /// Append a reasoning delta, with the same whitespace staging as
    /// [`Self::append`]. Reasoning stays contiguous and before the visible
    /// answer (`Message::push_reasoning` folds a late delta back).
    pub fn reasoning(&mut self, text: &str, session: &mut Session) -> ReplyEffect {
        if text.is_empty() {
            return ReplyEffect::Unchanged;
        }
        if text.trim().is_empty() {
            self.leading_reasoning.push_str(text);
            return ReplyEffect::Unchanged;
        }
        if !self.leading_reasoning.is_empty() {
            self.leading_reasoning.push_str(text);
        }
        let text = if self.leading_reasoning.is_empty() {
            text.to_owned()
        } else {
            std::mem::take(&mut self.leading_reasoning)
        };
        let (index, opened) = self.target(session);
        session.messages[index].push_reasoning(&text);
        effect(opened)
    }

    /// Terminal cleanup (`Done`/`Stopped`/`Error`), and the tool-call
    /// boundary: flush the whitespace staged by the last delta into the
    /// attempt's live message (a stream can END on a newline-only chunk -
    /// the break it sent must survive), then discard a retried partial whose
    /// replacement never arrived.
    pub fn finish(&mut self, session: &mut Session) {
        self.flush_staged(session);
        self.discard_retry(session);
    }

    /// Write the staged whitespace runs into the streaming target, if any.
    /// Only a live `Streaming` slot has content to receive them: a `Retrying`
    /// partial is either about to be replaced (its staging belongs to the
    /// failed stream) or discarded by [`Self::discard_retry`].
    fn flush_staged(&mut self, session: &mut Session) {
        if self.leading_text.is_empty() && self.leading_reasoning.is_empty() {
            return;
        }
        if !matches!(self.slot, Some(Slot::Streaming(_))) {
            return;
        }
        let Some(index) = self.message_index(session) else {
            return;
        };
        // Reasoning first: it stays contiguous and before the answer.
        let reasoning = std::mem::take(&mut self.leading_reasoning);
        if !reasoning.is_empty() {
            session.messages[index].push_reasoning(&reasoning);
        }
        let text = std::mem::take(&mut self.leading_text);
        if !text.is_empty() {
            push_text(session, index, text);
        }
    }

    /// Drop a retried partial whose replacement never arrived, restoring the
    /// old remove-on-reset semantics at the attempt's end.
    fn discard_retry(&mut self, session: &mut Session) {
        if matches!(self.slot, Some(Slot::Retrying(_))) {
            if let Some(index) = self.message_index(session) {
                session.messages.remove(index);
            }
            self.slot = None;
            self.last_index = None;
        }
    }

    /// Forget the attempt entirely (the turn is over).
    pub fn reset(&mut self) {
        self.slot = None;
        self.leading_text.clear();
        self.leading_reasoning.clear();
        self.last_index = None;
    }

    /// Index of the current attempt, including a partial staged for retry.
    pub fn message_index(&self, session: &Session) -> Option<usize> {
        let id = self.message_id()?;
        self.last_index
            .filter(|&index| {
                session
                    .messages
                    .get(index)
                    .is_some_and(|message| message.id == id)
            })
            .or_else(|| session.messages.iter().position(|message| message.id == id))
    }

    /// The id of the message this attempt is targeting (streaming into, or a
    /// retried partial), for the turn-end "did it produce text" check.
    #[must_use]
    pub fn message_id(&self) -> Option<&str> {
        self.slot.as_ref().map(Slot::message_id)
    }

    /// The id of the message this attempt is streaming into, for the surface's
    /// streaming-answer view. `None` while nothing streams or while a retried
    /// partial is only staged.
    #[must_use]
    pub fn streaming_message_id(&self) -> Option<&String> {
        match &self.slot {
            Some(Slot::Streaming(id)) => Some(id),
            _ => None,
        }
    }

    /// Resolve the attempt's message, creating one on the first real delta.
    /// Returns its index and whether it was opened now.
    fn target(&mut self, session: &mut Session) -> (usize, bool) {
        if let Some(slot) = &self.slot {
            let id = slot.message_id().to_owned();
            // Fast path: the cached slot still holds the expected message.
            // A reload or an earlier removal can shift the index, so the
            // cache is never trusted without checking the id.
            let index = self
                .last_index
                .filter(|&index| {
                    session
                        .messages
                        .get(index)
                        .is_some_and(|message| message.id == id)
                })
                .or_else(|| session.messages.iter().position(|m| m.id == id));
            if let Some(index) = index {
                if matches!(slot, Slot::Retrying(_)) {
                    session.messages[index].parts.clear();
                    self.slot = Some(Slot::Streaming(id));
                }
                self.last_index = Some(index);
                return (index, false);
            }
        }
        let index = session.messages.len();
        let id = format!("msg-{index}");
        session.messages.push(Message {
            id: id.clone(),
            role: MessageRole::Assistant,
            parts: Vec::new(),
            created_at: now_ms(),
            agent: None,
            model: None,
        });
        self.slot = Some(Slot::Streaming(id));
        self.last_index = Some(index);
        (index, true)
    }

    /// An attempt already bound to `message_id`, streaming into it: for a
    /// surface that restores a session mid-stream (or hands the attempt a
    /// message it already knows). The normal path is [`Self::begin`] plus
    /// [`Self::append`], which opens the message itself.
    #[must_use]
    pub fn for_message(message_id: &str) -> Self {
        Self {
            slot: Some(Slot::Streaming(message_id.to_owned())),
            ..Self::default()
        }
    }
}

/// Append `text` to the message at `index`: grow its trailing text part, or
/// open a new one when the last part is something else (a tool call, or the
/// reasoning block that precedes the answer).
fn push_text(session: &mut Session, index: usize, text: String) {
    let parts = &mut session.messages[index].parts;
    if let Some(Part::Text(part)) = parts.last_mut() {
        part.text.push_str(&text);
    } else {
        parts.push(Part::Text(TextPart {
            text,
            synthetic: false,
        }));
    }
}

fn effect(opened: bool) -> ReplyEffect {
    if opened {
        ReplyEffect::Opened
    } else {
        ReplyEffect::Changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_session() -> Session {
        Session {
            id: "s1".into(),
            title: String::new(),
            messages: Vec::new(),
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
        }
    }

    fn text(message: &Message) -> &str {
        let Part::Text(part) = &message.parts[0] else {
            panic!("expected an assistant text part");
        };
        &part.text
    }

    #[test]
    fn retry_replaces_its_partial_message_after_the_first_visible_delta() {
        let mut reply = ReplyAttempt::default();
        let mut session = empty_session();
        reply.append("Previous iteration", &mut session);
        reply.begin(&mut session);
        reply.append("Interrupted response", &mut session);
        let id = session.messages[1].id.clone();

        reply.retry();
        reply.begin(&mut session);
        assert_eq!(reply.append("    ", &mut session), ReplyEffect::Unchanged);
        assert_eq!(text(&session.messages[1]), "Interrupted response");
        assert_eq!(reply.append("code", &mut session), ReplyEffect::Changed);
        reply.append("\nnext line", &mut session);

        assert_eq!(session.messages.len(), 2);
        assert_eq!(text(&session.messages[0]), "Previous iteration");
        assert_eq!(session.messages[1].id, id);
        assert_eq!(text(&session.messages[1]), "    code\nnext line");
    }

    #[test]
    fn a_tool_call_discards_an_unreplaced_retry_and_opens_a_new_bubble() {
        let mut reply = ReplyAttempt::default();
        let mut session = empty_session();
        reply.begin(&mut session);
        reply.append("Interrupted response", &mut session);
        reply.retry();
        let stale = session.messages[0].id.clone();

        reply.tool_call(&mut session);
        assert!(
            !session.messages.iter().any(|m| m.id == stale),
            "a partial whose replacement arrived as a tool call is discarded"
        );

        reply.append("after the tool", &mut session);
        assert_eq!(session.messages.len(), 1);
        assert_eq!(text(&session.messages[0]), "after the tool");
    }

    #[test]
    fn reasoning_precedes_answer_and_retry_replaces_the_entire_attempt() {
        let mut reply = ReplyAttempt::default();
        let mut session = empty_session();
        reply.reasoning("first", &mut session);
        reply.append("answer", &mut session);
        reply.reasoning(" later", &mut session);
        assert!(
            matches!(&session.messages[0].parts[0], Part::Reasoning(part) if part.text == "first later")
        );
        assert!(matches!(&session.messages[0].parts[1], Part::Text(part) if part.text == "answer"));

        reply.retry();
        reply.begin(&mut session);
        reply.reasoning("replacement", &mut session);
        reply.append("new answer", &mut session);
        assert_eq!(session.messages.len(), 1);
        assert!(
            matches!(&session.messages[0].parts[0], Part::Reasoning(part) if part.text == "replacement")
        );
        assert!(
            matches!(&session.messages[0].parts[1], Part::Text(part) if part.text == "new answer")
        );
    }

    #[test]
    fn preserves_whitespace_and_text_across_reasoning_deltas() {
        let mut reply = ReplyAttempt::default();
        let mut session = empty_session();
        assert_eq!(reply.append(" ", &mut session), ReplyEffect::Unchanged);
        assert_eq!(reply.reasoning("\n", &mut session), ReplyEffect::Unchanged);
        reply.reasoning("hello", &mut session);
        reply.reasoning(" ", &mut session);
        reply.reasoning("world", &mut session);
        reply.append("answer", &mut session);
        assert!(
            matches!(&session.messages[0].parts[0], Part::Reasoning(part) if part.text == "\nhello world")
        );
        assert!(
            matches!(&session.messages[0].parts[1], Part::Text(part) if part.text == " answer")
        );
    }

    #[test]
    fn finish_discards_only_an_unreplaced_attempt() {
        let mut reply = ReplyAttempt::default();
        let mut session = empty_session();
        reply.append("Previous iteration", &mut session);
        reply.begin(&mut session);
        reply.append("Interrupted response", &mut session);
        reply.retry();
        reply.finish(&mut session);

        assert!(reply.streaming_message_id().is_none());
        assert_eq!(session.messages.len(), 1);
        assert_eq!(text(&session.messages[0]), "Previous iteration");
    }

    #[test]
    fn mid_stream_reset_keeps_the_partial_in_place() {
        let mut reply = ReplyAttempt::default();
        let mut session = empty_session();
        reply.begin(&mut session);
        reply.reasoning("thinking hard", &mut session);
        reply.reasoning(" about the task", &mut session);
        let staged = session.messages[0].id.clone();

        reply.retry();
        assert_eq!(
            session.messages.len(),
            1,
            "a mid-stream reset must not remove the in-progress bubble"
        );
        assert_eq!(session.messages[0].id, staged);

        // A leading noise chunk neither opens nor wipes the staged partial.
        assert_eq!(reply.append(" ", &mut session), ReplyEffect::Unchanged);
        assert!(
            matches!(&session.messages[0].parts[0], Part::Reasoning(part) if part.text.contains("thinking hard"))
        );
    }

    #[test]
    fn a_new_attempt_opens_a_new_bubble_and_its_reset_stages_that_message() {
        let mut reply = ReplyAttempt::default();
        let mut session = empty_session();
        reply.append("first", &mut session);
        assert_eq!(session.messages.len(), 1);

        reply.begin(&mut session);
        reply.append("second attempt partial", &mut session);
        assert_eq!(
            session.messages.len(),
            2,
            "a new attempt opens a new bubble"
        );
        let stale = session.messages[1].id.clone();

        reply.retry();
        assert_eq!(
            session.messages.len(),
            2,
            "the staged partial stays until the turn ends"
        );
        reply.finish(&mut session);
        assert!(
            !session.messages.iter().any(|m| m.id == stale),
            "the never-re-streamed partial is pruned at turn end"
        );
        assert_eq!(session.messages.len(), 1);
    }

    #[test]
    fn a_stream_ending_on_a_break_keeps_it() {
        let mut reply = ReplyAttempt::default();
        let mut session = empty_session();
        reply.begin(&mut session);
        reply.append("Hello", &mut session);

        // The break is staged while the stream runs (it never opens a bubble
        // on its own), and the turn ends right after it.
        assert_eq!(reply.append("\n\n", &mut session), ReplyEffect::Unchanged);
        assert_eq!(text(&session.messages[0]), "Hello");

        reply.finish(&mut session);
        assert_eq!(
            text(&session.messages[0]),
            "Hello\n\n",
            "a trailing break must survive the attempt's end"
        );
    }

    #[test]
    fn a_new_attempt_flushes_the_retired_streams_staged_break() {
        let mut reply = ReplyAttempt::default();
        let mut session = empty_session();
        reply.begin(&mut session);
        reply.append("Hello", &mut session);
        // The break is staged on the live attempt.
        assert_eq!(reply.append("\n\n", &mut session), ReplyEffect::Unchanged);

        // The next attempt retires the streaming slot: its staged break must
        // land in the old message before the slot is dropped.
        reply.begin(&mut session);
        assert_eq!(text(&session.messages[0]), "Hello\n\n");
        assert!(reply.streaming_message_id().is_none());

        reply.append("next", &mut session);
        assert_eq!(session.messages.len(), 2);
        assert_eq!(text(&session.messages[1]), "next");
    }

    #[test]
    fn reasoning_part_tracks_the_retried_attempt() {
        let mut reply = ReplyAttempt::default();
        let mut session = empty_session();
        reply.begin(&mut session);
        reply.reasoning("thinking", &mut session);
        reply.retry();
        assert_eq!(reply.append(" ", &mut session), ReplyEffect::Unchanged);
        reply.begin(&mut session);
        reply.reasoning("retried thought", &mut session);
        assert_eq!(session.messages.len(), 1);
        assert!(
            matches!(&session.messages[0].parts[0], Part::Reasoning(part) if part.text == "retried thought")
        );
        reply.append("the answer", &mut session);
        assert!(
            session.messages[0]
                .parts
                .iter()
                .any(|p| matches!(p, Part::Text(t) if t.text == "the answer"))
        );
    }
}
