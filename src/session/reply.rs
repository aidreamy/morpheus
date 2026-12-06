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
}

impl ReplyAttempt {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A new streaming attempt starts (`BeginAssistant`): what follows belongs
    /// to this attempt. A live streaming target is dropped so a fresh bubble
    /// opens; a retrying target is kept so the retried stream replaces it.
    pub fn begin(&mut self) {
        if matches!(self.slot, Some(Slot::Streaming(_))) {
            self.slot = None;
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
        self.discard_retry(session);
        self.begin();
    }

    /// Append an answer delta.
    ///
    /// A whitespace run (leading or mid-stream) is staged and flushed in
    /// order with the next real delta: no empty bubble opens, the spinner
    /// never churns on noise, and no space is lost, so inter-word spacing
    /// and indentation survive.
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
        let parts = &mut session.messages[index].parts;
        if let Some(Part::Text(part)) = parts.last_mut() {
            part.text.push_str(&text);
        } else {
            parts.push(Part::Text(TextPart {
                text,
                synthetic: false,
            }));
        }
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

    /// Terminal cleanup (`Done`/`Stopped`/`Error`): a retried attempt whose
    /// replacement never arrived is discarded here, restoring the old
    /// remove-on-reset semantics at turn end.
    pub fn discard_retry(&mut self, session: &mut Session) {
        if let Some(Slot::Retrying(id)) = &self.slot {
            let id = id.clone();
            if let Some(index) = session.messages.iter().position(|m| m.id == id) {
                session.messages.remove(index);
            }
            self.slot = None;
        }
    }

    /// Forget the attempt entirely (the turn is over).
    pub fn reset(&mut self) {
        self.slot = None;
        self.leading_text.clear();
        self.leading_reasoning.clear();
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
            if let Some(index) = session.messages.iter().position(|m| m.id == id) {
                if matches!(slot, Slot::Retrying(_)) {
                    session.messages[index].parts.clear();
                    self.slot = Some(Slot::Streaming(id));
                }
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
        reply.begin();
        reply.append("Interrupted response", &mut session);
        let id = session.messages[1].id.clone();

        reply.retry();
        reply.begin();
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
        reply.begin();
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
        reply.begin();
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
    fn terminal_cleanup_discards_only_an_unreplaced_attempt() {
        let mut reply = ReplyAttempt::default();
        let mut session = empty_session();
        reply.append("Previous iteration", &mut session);
        reply.begin();
        reply.append("Interrupted response", &mut session);
        reply.retry();
        reply.discard_retry(&mut session);

        assert!(reply.streaming_message_id().is_none());
        assert_eq!(session.messages.len(), 1);
        assert_eq!(text(&session.messages[0]), "Previous iteration");
    }

    #[test]
    fn mid_stream_reset_keeps_the_partial_in_place() {
        let mut reply = ReplyAttempt::default();
        let mut session = empty_session();
        reply.begin();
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

        reply.begin();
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
        reply.discard_retry(&mut session);
        assert!(
            !session.messages.iter().any(|m| m.id == stale),
            "the never-re-streamed partial is pruned at turn end"
        );
        assert_eq!(session.messages.len(), 1);
    }

    #[test]
    fn reasoning_part_tracks_the_retried_attempt() {
        let mut reply = ReplyAttempt::default();
        let mut session = empty_session();
        reply.begin();
        reply.reasoning("thinking", &mut session);
        reply.retry();
        assert_eq!(reply.append(" ", &mut session), ReplyEffect::Unchanged);
        reply.begin();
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
