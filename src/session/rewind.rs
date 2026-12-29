//! Shared helpers for resetting an external primary chat context after a
//! history action (Revert, Fork, or `/undo`).
//!
//! A fresh provider session can be primed with a bounded summary of the kept
//! transcript, as in the external panes. Native forks can preserve the
//! provider's own context when its transcript matches the selected prefix.

use std::path::Path;

use morpheus_agents::activity::SubagentTimelineEntry;

use crate::{
    harness::context::{ContextItem, ContextManagerState},
    types::{Message, MessageRole, Part, Session, TextPart},
};

use super::execution::{AgentTransport, NativeFork, PrimaryHarness, PrimaryRewind};

const MAX_ENTRIES: usize = 12;
const MAX_LINE: usize = 200;

/// Keep only the newest entries of a chronological summary, one per line.
/// Shared by the primary chat and the `/agents` panes so both handoffs stay
/// bounded the same way.
pub fn bounded_summary(lines: Vec<String>) -> String {
    let skip = lines.len().saturating_sub(MAX_ENTRIES);
    lines.into_iter().skip(skip).collect::<Vec<_>>().join("\n")
}

/// The conversation transcript as a bounded summary for a fresh external
/// provider session: one prose line per kept user/assistant message, newest
/// last, with synthetic parts and non-text parts skipped.
pub fn conversation_summary(messages: &[Message]) -> String {
    let lines = messages
        .iter()
        .filter_map(conversation_line)
        .collect::<Vec<_>>();
    bounded_summary(lines)
}

fn conversation_line(message: &Message) -> Option<String> {
    let text = message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(part) if !part.synthetic => Some(part.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.trim().is_empty() {
        return None;
    }
    let prefix = match message.role {
        MessageRole::User => "user: ",
        MessageRole::Assistant => "reply: ",
    };
    let line = format!("{prefix}{text}");
    if line.chars().count() > MAX_LINE {
        let cut: String = line.chars().take(MAX_LINE).collect();
        return Some(format!("{cut}…"));
    }
    Some(line)
}

/// Choose the fork path from the parent's transport before clearing its binding.
pub(super) fn fork_rewind(parent: &Session, workspace: Option<&Path>) -> Option<PrimaryRewind> {
    match &parent.execution.primary_harness {
        PrimaryHarness::Morpheus => None,
        PrimaryHarness::External {
            transport: AgentTransport::Acp,
            ..
        } => {
            let summary = conversation_summary(&parent.messages);
            (!summary.is_empty()).then_some(PrimaryRewind::Summary { summary })
        }
        PrimaryHarness::External {
            transport: AgentTransport::Native,
            ..
        } => Some(match native_fork_for(parent, workspace) {
            Ok(fork) => PrimaryRewind::Fork { fork },
            Err(error) => PrimaryRewind::ForkUnavailable {
                fork_error: error.into(),
            },
        }),
    }
}

fn native_fork_for(parent: &Session, workspace: Option<&Path>) -> Result<NativeFork, &'static str> {
    let workspace = workspace.ok_or("The source provider workspace is unavailable.")?;
    let parent_session_id = parent
        .execution
        .primary_binding(workspace)
        .ok_or("The source conversation has no provider session in this workspace.")?;
    let kept_prompts = parent
        .messages
        .iter()
        .filter(|message| message.role == MessageRole::User)
        .map(|message| {
            let mut text = Vec::new();
            for part in &message.parts {
                match part {
                    Part::Text(part) if !part.synthetic => text.push(part.text.as_str()),
                    Part::Text(_) => {}
                    _ => return None,
                }
            }
            let text = text.join(" ");
            (!text.trim().is_empty()).then_some(text)
        })
        .collect::<Option<Vec<_>>>()
        .filter(|prompts| !prompts.is_empty())
        .ok_or("The selected history contains a prompt that cannot be matched to the provider transcript.")?;
    Ok(NativeFork {
        parent_session_id: parent_session_id.to_owned(),
        workspace: workspace.to_path_buf(),
        kept_prompts,
    })
}

/// The model-facing role and text of a timeline entry. Thoughts, tool rows
/// and plans are not conversation.
fn timeline_prose(entry: &SubagentTimelineEntry) -> Option<(MessageRole, &str)> {
    match entry {
        SubagentTimelineEntry::UserMessage { text }
        | SubagentTimelineEntry::AgentMessage { text } => Some((MessageRole::User, text)),
        SubagentTimelineEntry::Message { text }
        | SubagentTimelineEntry::Report { text, .. } => Some((MessageRole::Assistant, text)),
        _ => None,
    }
}

/// A pane timeline through `through` as a forked conversation: one message and
/// one context item per prose entry, so the store records the boundaries a
/// fork later resolves. Shared by the TUI and the GUI panes.
pub fn timeline_prefix(
    timeline: &[SubagentTimelineEntry],
    through: usize,
) -> (Vec<Message>, ContextManagerState) {
    let mut messages: Vec<Message> = Vec::new();
    let mut items: std::collections::VecDeque<ContextItem> = std::collections::VecDeque::new();
    let mut next_id = 1u64;
    for entry in timeline.iter().take(through.saturating_add(1)) {
        let Some((role, text)) = timeline_prose(entry) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        let id = next_id;
        next_id += 1;
        items.push_back(match role {
            MessageRole::User => ContextItem::User {
                id,
                original: text.to_owned(),
                synthetic: false,
            },
            MessageRole::Assistant => ContextItem::Assistant {
                id,
                original: text.to_owned(),
                closable: false,
                reasoning: None,
            },
        });
        messages.push(Message {
            id: format!("msg-{}", messages.len()),
            role,
            parts: vec![Part::Text(TextPart {
                text: text.to_owned(),
                synthetic: false,
            })],
            created_at: 0,
            agent: None,
            model: None,
        });
    }
    (
        messages,
        ContextManagerState {
            items,
            next_id,
            ..Default::default()
        },
    )
}

/// One handoff summary line for a timeline entry. Tool rows count (their
/// detail is the work); thoughts and plans do not.
fn timeline_summary_line(entry: &SubagentTimelineEntry) -> Option<String> {
    let mut line = match entry {
        SubagentTimelineEntry::UserMessage { text } => format!("user: {}", text.trim()),
        SubagentTimelineEntry::AgentMessage { text } => format!("agent: {}", text.trim()),
        SubagentTimelineEntry::Message { text } | SubagentTimelineEntry::Report { text, .. } => {
            format!("reply: {}", text.trim())
        }
        SubagentTimelineEntry::Tool(call) => {
            let detail = call.detail.as_deref().unwrap_or_default();
            format!("tool {}: {}", call.title.trim(), detail.trim())
        }
        _ => return None,
    };
    line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > MAX_LINE {
        let cut: String = line.chars().take(MAX_LINE).collect();
        line = format!("{cut}…");
    }
    (!line.trim_end().ends_with(':')).then_some(line)
}

/// The bounded handoff summary of a kept timeline, newest last: what a fresh
/// session is primed with after a rewind or a workspace move.
pub fn timeline_summary(timeline: &[SubagentTimelineEntry]) -> String {
    bounded_summary(timeline.iter().filter_map(timeline_summary_line).collect())
}

/// The one-shot handoff block prepended to the next external prompt after the
/// provider session was abandoned.
pub fn rewind_prompt_block(summary: &str) -> String {
    format!(
        "[conversation rewound] The user rolled this conversation back to an \
         earlier point. Everything after that point was discarded - treat the \
         history below as the whole conversation so far:\n\n{summary}\n\n"
    )
}

/// Abandon the bound external primary session and schedule the kept transcript
/// summary for the next turn. Returns `false` for a Morpheus primary chat
/// (nothing to abandon or prime).
pub fn prepare_external_rewind(session: &mut Session, workspace: &Path, summary: String) -> bool {
    if session.execution.primary_harness == PrimaryHarness::Morpheus {
        return false;
    }
    session.execution.clear_primary_binding(workspace);
    session.execution.set_primary_rewind(Some(summary));
    true
}

/// Move an external primary chat to another workspace without losing its
/// context: abandon the provider bindings for both the old and the destination
/// workspace, and prime the next fresh provider session with the conversation
/// summary. A Morpheus primary keeps its own context and needs no handoff;
/// returns `false` when nothing changed.
pub fn prepare_external_workspace_move(
    session: &mut Session,
    from: &Path,
    to: &Path,
) -> bool {
    if session.execution.primary_harness == PrimaryHarness::Morpheus
        || crate::git::worktree::same_path(from, to)
    {
        return false;
    }
    session.execution.clear_primary_binding(from);
    session.execution.clear_primary_binding(to);
    let summary = conversation_summary(&session.messages);
    session.execution.set_primary_rewind(Some(summary));
    true
}
