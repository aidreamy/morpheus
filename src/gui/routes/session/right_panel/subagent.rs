use std::{ops::Range, sync::Arc};

use gpui::{Context, Div, FontWeight, Image, Stateful, div, prelude::*, px};
use morpheus::{
    harness::context::ContextManagerState,
    types::{Message, ToolStatus},
};
use morpheus_agents::{
    SubAgentCallOutput,
    activity::{ActivityChange, SubagentActivity, SubagentTimelineEntry, SubagentToolCall},
    events::{SubagentEvent, ToolCallStatus, ToolKind},
};
use serde_json::Value;

use crate::{
    component::agent_logo,
    theme::Theme,
    ui::button,
    util::{markdown, selectable::Text},
};

use super::super::{Chat, tool_render, transcript};

#[derive(Default)]
pub(in crate::routes::session) struct Subagents {
    entries: Vec<Entry>,
}

struct Entry {
    call_ref: Option<String>,
    agent: String,
    description: String,
    input: String,
    status: ToolStatus,
    background_task: Option<String>,
    final_stream_received: bool,
    report: String,
    activity: Activity,
}

#[derive(Default)]
pub(in crate::routes::session) struct Activity {
    blocks: Vec<ActivityBlock>,
}

struct ActivityBlock {
    // Only the last block can grow or evict entries, so earlier starts stay valid.
    start: usize,
    first_row_id: usize,
    content: Block,
}

enum Block {
    Prompt {
        text: String,
        images: Vec<Arc<Image>>,
        /// True for the user's own prompts. Prompts that other agents sent
        /// through a coworker call are not the user's input, so they never
        /// offer Revert or Fork.
        user: bool,
    },
    Reply(SubagentActivity),
}

#[derive(Default)]
pub(in crate::routes::session) struct RowsChanged {
    pub(in crate::routes::session) removed: Range<usize>,
    pub(in crate::routes::session) remeasure: Option<usize>,
}

pub(in crate::routes::session) const REPLY_GAP: f32 = 8.;

impl Subagents {
    pub(super) fn has_entries(&self) -> bool {
        !self.entries.is_empty()
    }

    pub(in crate::routes::session) fn start(&mut self, input: &Value, call_ref: Option<String>) {
        self.entries.push(Entry {
            call_ref,
            agent: input["agent"]
                .as_str()
                .filter(|agent| !agent.is_empty())
                .unwrap_or("internal")
                .into(),
            description: input["description"].as_str().unwrap_or_default().into(),
            input: input["input"].as_str().unwrap_or_default().into(),
            status: ToolStatus::Running,
            background_task: None,
            final_stream_received: false,
            report: String::new(),
            activity: Activity::default(),
        });
    }

    fn running(&mut self, call_ref: Option<&str>, agent: Option<&str>) -> Option<&mut Entry> {
        if let Some(id) = call_ref {
            return self.entries.iter_mut().rev().find(|entry| {
                entry.call_ref.as_deref() == Some(id) && entry.status == ToolStatus::Running
            });
        }
        let mut entries = self.entries.iter_mut().filter(|entry| {
            entry.status == ToolStatus::Running && agent.is_none_or(|agent| entry.agent == agent)
        });
        let entry = entries.next()?;
        entries.next().is_none().then_some(entry)
    }

    pub(in crate::routes::session) fn activity(
        &mut self,
        call_ref: Option<&str>,
        event: SubagentEvent,
    ) -> bool {
        self.running(call_ref, None)
            .is_some_and(|entry| entry.activity.apply(event).is_some())
    }

    pub(in crate::routes::session) fn stream(
        &mut self,
        call_ref: Option<&str>,
        agent: Option<&str>,
        output: &str,
        finished: bool,
    ) -> bool {
        let Some(entry) = self.running(call_ref, agent) else {
            return false;
        };
        if finished {
            entry.final_stream_received = true;
            entry.set_report(output);
            if entry.background_task.is_some() {
                entry.set_status(ToolStatus::Completed);
            }
        } else {
            let _ = entry.activity.push_text(output);
        }
        true
    }

    pub(in crate::routes::session) fn complete(
        &mut self,
        call_ref: Option<&str>,
        agent: Option<&str>,
        result: Result<&str, &str>,
    ) {
        let Some(entry) = self.running(call_ref, agent) else {
            return;
        };
        match result {
            Err(error) => entry.set_status(ToolStatus::Failed(error.to_owned())),
            Ok(output) => match serde_json::from_str::<SubAgentCallOutput>(output) {
                Ok(envelope) if envelope.stop_reason == "spawned" => {
                    entry.background_task = envelope
                        .output
                        .split_once("(task_id: ")
                        .and_then(|(_, tail)| tail.split_once(')'))
                        .map(|(id, _)| id.to_owned())
                        .or_else(|| entry.call_ref.clone());
                    if entry.final_stream_received {
                        entry.set_status(ToolStatus::Completed);
                    }
                }
                Ok(envelope) => {
                    entry.set_report(&envelope.output);
                    let status = if envelope.stop_reason == "end_turn" {
                        ToolStatus::Completed
                    } else {
                        ToolStatus::Failed(envelope.stop_reason.replace('_', " "))
                    };
                    entry.set_status(status);
                }
                Err(_) => {
                    entry.set_report(output);
                    entry.set_status(ToolStatus::Completed);
                }
            },
        }
    }

    pub(in crate::routes::session) fn notification(
        &mut self,
        call_ref: Option<&str>,
        output: &str,
    ) -> bool {
        let Some((task, rest)) = output
            .strip_prefix("[automated notification] Background sub-agent ")
            .and_then(|body| body.split_once(" (agent="))
        else {
            return false;
        };
        let Some((_, rest)) = rest.split_once(')') else {
            return false;
        };
        let (status, report) = if rest.starts_with(" completed.") {
            (
                ToolStatus::Completed,
                rest.split_once("Final report:\n").map(|(_, report)| report),
            )
        } else if rest.starts_with(" failed") {
            (
                ToolStatus::Failed(rest.lines().next().unwrap_or_default().trim().to_owned()),
                rest.split_once("Last available output:\n")
                    .map(|(_, report)| report),
            )
        } else {
            return false;
        };
        let Some(entry) = self.entries.iter_mut().rev().find(|entry| {
            entry.status == ToolStatus::Running
                && (entry.background_task.as_deref() == Some(task)
                    || call_ref.is_some_and(|id| entry.call_ref.as_deref() == Some(id)))
        }) else {
            return false;
        };
        if let Some(report) = report {
            entry.set_report(report);
        }
        entry.set_status(status);
        true
    }

    pub(in crate::routes::session) fn interrupt(&mut self, reason: &str) {
        for entry in &mut self.entries {
            if entry.status == ToolStatus::Running && entry.background_task.is_none() {
                entry.set_status(ToolStatus::Failed(reason.to_owned()));
            }
        }
    }

    pub(in crate::routes::session) fn step(&self, current: usize, forward: bool) -> usize {
        let last = self.entries.len().saturating_sub(1);
        if forward {
            current.saturating_add(1).min(last)
        } else {
            current.saturating_sub(1)
        }
    }

    pub(in crate::routes::session) fn cycle_queue(
        &self,
        current: Option<usize>,
        forward: bool,
    ) -> Option<usize> {
        let mut names: Vec<_> = self
            .entries
            .iter()
            .map(|entry| entry.agent.as_str())
            .collect();
        names.sort_unstable();
        names.dedup();
        if names.is_empty() {
            return None;
        }
        let from = current.and_then(|index| self.entries.get(index));
        let next = from
            .and_then(|entry| names.iter().position(|name| *name == entry.agent))
            .map_or_else(
                || if forward { names.len() - 1 } else { 0 },
                |index| (index + if forward { 1 } else { names.len() - 1 }) % names.len(),
            );
        if names.len() == 1 && from.is_some() {
            return current;
        }
        self.entries
            .iter()
            .rposition(|entry| entry.agent == names[next])
    }

    pub(super) fn render(
        &self,
        theme: &Theme,
        selection: Option<usize>,
        cx: &mut Context<Chat>,
    ) -> Div {
        if let Some((index, entry)) =
            selection.and_then(|index| self.entries.get(index).map(|entry| (index, entry)))
        {
            return div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    button(theme, "subagent-back", "Back to list").on_click(cx.listener(
                        |chat, _, window, cx| {
                            chat.right_panel.subagent_selection = None;
                            chat.right_panel.subagent_focus.focus(window, cx);
                            cx.notify();
                        },
                    )),
                )
                .child(entry.render(theme, index));
        }
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .when(self.entries.is_empty(), |section| {
                section.child(
                    div()
                        .text_color(theme.muted)
                        .child("No subagents have run."),
                )
            })
            .children(self.entries.iter().enumerate().rev().map(|(index, entry)| {
                div()
                    .id(("subagent-row", index))
                    .cursor_pointer()
                    .tab_index(0)
                    .rounded(px(6.))
                    .p(px(8.))
                    .bg(theme.surface)
                    .hover({
                        let hover = theme.hover;
                        move |style| style.bg(hover)
                    })
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(agent_logo::display(theme, &entry.agent, px(16.))),
                            )
                            .child(tool_render::status(theme, &entry.status)),
                    )
                    .child(div().truncate().text_color(theme.muted).child(
                        if entry.description.is_empty() {
                            entry.input.clone()
                        } else {
                            entry.description.clone()
                        },
                    ))
                    .on_click(cx.listener(move |chat, _, window, cx| {
                        chat.right_panel.subagent_selection = Some(index);
                        chat.right_panel.subagent_focus.focus(window, cx);
                        cx.notify();
                    }))
            }))
    }
}

impl Activity {
    fn push_block(&mut self, content: Block) {
        self.blocks.push(ActivityBlock {
            start: self.len(),
            first_row_id: self
                .blocks
                .last()
                .map_or(0, |block| block.first_row_id + block.len()),
            content,
        });
    }

    pub(in crate::routes::session) fn push_prompt(
        &mut self,
        text: String,
        images: Vec<Arc<Image>>,
    ) {
        self.push_block(Block::Prompt {
            text,
            images,
            user: true,
        });
    }

    fn push_agent_prompt(&mut self, text: String) {
        self.push_block(Block::Prompt {
            text,
            images: Vec::new(),
            user: false,
        });
    }

    /// The prompt text of `row`, when the row starts one of the user's own
    /// prompts. Other rows (agent replies, tool calls, prompts from another
    /// agent) have no message actions.
    pub(in crate::routes::session) fn prompt(&self, row: usize) -> Option<&str> {
        match self.block_at(row).map(|block| (block, &block.content)) {
            Some((block, Block::Prompt { text, user: true, .. })) if block.start == row => {
                Some(text)
            }
            _ => None,
        }
    }

    /// Drop the user prompt at `row` and everything after it from the pane's
    /// timeline. Returns false when the row is not a user prompt, so a
    /// refusal never truncates anything.
    pub(in crate::routes::session) fn rewind(&mut self, row: usize) -> bool {
        let Some(index) = self.blocks.iter().position(|block| block.start == row) else {
            return false;
        };
        if !matches!(
            self.blocks[index].content,
            Block::Prompt { user: true, .. }
        ) {
            return false;
        }
        self.blocks.truncate(index);
        true
    }

    /// The pane's rows through `last_row` as timeline entries: a prompt block
    /// owns one row, a reply block one per entry.
    fn timeline(&self, last_row: usize) -> Vec<SubagentTimelineEntry> {
        let mut entries = Vec::new();
        for block in &self.blocks {
            if block.start > last_row {
                break;
            }
            match &block.content {
                Block::Prompt { text, user, .. } => entries.push(if *user {
                    SubagentTimelineEntry::UserMessage { text: text.clone() }
                } else {
                    SubagentTimelineEntry::AgentMessage { text: text.clone() }
                }),
                Block::Reply(reply) => entries.extend(
                    reply
                        .timeline
                        .iter()
                        .enumerate()
                        .take_while(|(index, _)| block.start + index <= last_row)
                        .map(|(_, entry)| entry.clone()),
                ),
            }
        }
        entries
    }

    /// The rows before `row` as the handoff summary a fresh agent session is
    /// primed with after a revert.
    pub(in crate::routes::session) fn summary(&self, before: usize) -> String {
        if before == 0 {
            return String::new();
        }
        morpheus::session::rewind::timeline_summary(&self.timeline(before - 1))
    }

    /// The pane through `row` as a forked conversation (see
    /// [`morpheus::session::rewind::timeline_prefix`]).
    pub(in crate::routes::session) fn prefix(
        &self,
        through: usize,
    ) -> (Vec<Message>, ContextManagerState) {
        let timeline = self.timeline(through);
        let last = timeline.len().saturating_sub(1);
        morpheus::session::rewind::timeline_prefix(&timeline, last)
    }

    fn block_at(&self, row: usize) -> Option<&ActivityBlock> {
        let index = self.blocks.partition_point(|block| block.start <= row);
        (index > 0).then(|| &self.blocks[index - 1])
    }

    pub(in crate::routes::session) fn push_text(&mut self, text: &str) -> Option<RowsChanged> {
        self.apply(SubagentEvent::Message { text: text.into() })
    }

    pub(in crate::routes::session) fn apply(
        &mut self,
        event: SubagentEvent,
    ) -> Option<RowsChanged> {
        match event {
            SubagentEvent::UserMessage { text } => self.push_prompt(text, Vec::new()),
            SubagentEvent::AgentMessage { text } => self.push_agent_prompt(text),
            SubagentEvent::UserImage { mime_type, data } => {
                let image = transcript::preview(&mime_type, &data)?;
                if let Some(ActivityBlock {
                    start,
                    content: Block::Prompt { images, .. },
                    ..
                }) = self.blocks.last_mut()
                {
                    images.push(image);
                    return Some(RowsChanged {
                        remeasure: Some(*start),
                        ..RowsChanged::default()
                    });
                } else {
                    self.push_prompt(String::new(), vec![image]);
                }
            }
            event @ (SubagentEvent::Message { .. }
            | SubagentEvent::Thought { .. }
            | SubagentEvent::ToolCall { .. }
            | SubagentEvent::ToolCallUpdate { .. }
            | SubagentEvent::Plan { .. }) => {
                if let Some(ActivityBlock {
                    start,
                    first_row_id,
                    content: Block::Reply(reply),
                }) = self.blocks.last_mut()
                {
                    let previous_len = reply.timeline.len();
                    return match reply.apply_with_change(&event)? {
                        ActivityChange::Updated(index) => Some(RowsChanged {
                            remeasure: Some(*start + index),
                            ..RowsChanged::default()
                        }),
                        ActivityChange::Appended { removed_from_start } => {
                            *first_row_id += removed_from_start;
                            Some(RowsChanged {
                                removed: *start..(*start + removed_from_start),
                                remeasure: previous_len
                                    .checked_sub(removed_from_start + 1)
                                    .map(|index| *start + index),
                            })
                        }
                        ActivityChange::Usage => None,
                    };
                }
                let mut reply = SubagentActivity::default();
                reply.apply_with_change(&event)?;
                self.push_block(Block::Reply(reply));
            }
            _ => return None,
        }
        Some(RowsChanged::default())
    }

    pub(in crate::routes::session) fn finish(&mut self, completed: bool) {
        self.finish_rows(completed, |_| {});
    }

    pub(in crate::routes::session) fn finish_rows(
        &mut self,
        completed: bool,
        mut changed: impl FnMut(usize),
    ) {
        for block in &mut self.blocks {
            if let Block::Reply(reply) = &mut block.content {
                for (index, entry) in reply.timeline.iter_mut().enumerate() {
                    if let SubagentTimelineEntry::Tool(call) = entry {
                        call.status = match call.status {
                            ToolCallStatus::InProgress if completed => {
                                changed(block.start + index);
                                ToolCallStatus::Completed
                            }
                            ToolCallStatus::Pending | ToolCallStatus::InProgress => {
                                changed(block.start + index);
                                ToolCallStatus::Failed
                            }
                            status => status,
                        };
                    }
                }
            }
        }
    }

    pub(in crate::routes::session) fn ends_with_message(&self, text: &str) -> bool {
        matches!(self.blocks.last().map(|block| &block.content), Some(Block::Reply(reply))
            if matches!(reply.timeline.last(), Some(SubagentTimelineEntry::Message { text: last } | SubagentTimelineEntry::Report { text: last, .. }) if last.trim() == text.trim()))
    }

    pub(in crate::routes::session) fn render(
        &self,
        theme: &Theme,
    ) -> impl Iterator<Item = Stateful<Div>> + '_ {
        let theme = *theme;
        self.blocks.iter().map(move |block| {
            let body = match &block.content {
                Block::Prompt { .. } => block.render_row(theme, 0, false, false).into_any_element(),
                Block::Reply(reply) => div()
                    .flex()
                    .flex_col()
                    .gap(px(REPLY_GAP))
                    .children(
                        (0..reply.timeline.len())
                            .map(|index| block.render_row(theme, index, false, false)),
                    )
                    .into_any_element(),
            };
            div().id(("agent-block", block.start)).child(body)
        })
    }

    pub(in crate::routes::session) fn len(&self) -> usize {
        self.blocks
            .last()
            .map_or(0, |block| block.start + block.len())
    }

    pub(in crate::routes::session) fn render_row(
        &self,
        theme: Theme,
        row: usize,
        expanded: bool,
        streaming: bool,
    ) -> (Stateful<Div>, bool) {
        let block = &self.blocks[self.blocks.partition_point(|block| block.start <= row) - 1];
        let index = row - block.start;
        let live = streaming && row + 1 == self.len();
        (block.render_row(theme, index, expanded, live), index == 0)
    }
}

impl ActivityBlock {
    fn len(&self) -> usize {
        match &self.content {
            Block::Prompt { .. } => 1,
            Block::Reply(reply) => reply.timeline.len(),
        }
    }

    fn render_row(&self, theme: Theme, index: usize, expanded: bool, live: bool) -> Stateful<Div> {
        div()
            .id(("agent-activity-row", self.first_row_id + index))
            .child(match &self.content {
                Block::Prompt { text, images, .. } if expanded => {
                    transcript::sent(&theme, text.clone(), images)
                }
                Block::Prompt { text, images, .. } => div()
                    .border_l_1()
                    .border_color(theme.border)
                    .pl(px(8.))
                    .font_weight(FontWeight::MEDIUM)
                    .when(!text.is_empty(), |line| {
                        line.child(Text::new(&theme, "agent-prompt", text.clone()))
                    })
                    .when(!images.is_empty(), |line| {
                        line.child(transcript::image_row(&theme, images))
                    }),
                Block::Reply(reply) => render_entry(&theme, &reply.timeline[index], live),
            })
    }
}

impl Entry {
    fn set_status(&mut self, status: ToolStatus) {
        self.activity.finish(status == ToolStatus::Completed);
        self.status = status;
    }

    fn set_report(&mut self, output: &str) {
        let (_, body) = morpheus_agents::severity::extract_severity(output);
        self.report = body.trim().to_owned();
        tool_render::trim_output(&mut self.report);
    }

    fn render(&self, theme: &Theme, index: usize) -> Div {
        let report_is_new =
            !self.report.is_empty() && !self.activity.ends_with_message(&self.report);
        tool_render::card(
            theme,
            agent_logo::display(theme, &self.agent, px(18.)),
            tool_render::status(theme, &self.status),
        )
        .when(!self.description.is_empty(), |card| {
            card.child(Text::new(
                theme,
                "agent-description",
                self.description.clone(),
            ))
        })
        .child(
            div()
                .id(("subagent-activity", index))
                .flex()
                .flex_col()
                .gap(px(6.))
                .max_h(px(240.))
                .overflow_y_scroll()
                .when(!self.input.is_empty(), |body| {
                    body.child(
                        div()
                            .border_l_1()
                            .border_color(theme.border)
                            .pl(px(6.))
                            .text_color(theme.muted)
                            .child(Text::new(theme, "agent-input", self.input.clone())),
                    )
                })
                .children(self.activity.render(theme))
                .when(report_is_new, |body| {
                    body.child(
                        div()
                            .id("subagent-report")
                            .child(markdown::render(theme, &self.report)),
                    )
                }),
        )
        .children(tool_render::failure(theme, &self.status))
    }
}

fn render_entry(theme: &Theme, entry: &SubagentTimelineEntry, streaming: bool) -> Div {
    let markdown = |text: &str| transcript::streaming_markdown(theme, text, streaming);
    match entry {
        SubagentTimelineEntry::Tool(call) => render_tool(theme, call),
        SubagentTimelineEntry::Message { text } | SubagentTimelineEntry::Report { text, .. } => {
            div().child(markdown(text))
        }
        SubagentTimelineEntry::Thought { text } => {
            div().text_color(theme.muted).child(markdown(text))
        }
        SubagentTimelineEntry::Plan { entries } => {
            div().children(entries.iter().enumerate().map(|(index, entry)| {
                div().text_color(theme.muted).child(Text::new(
                    theme,
                    ("agent-plan-item", index),
                    entry.content.clone(),
                ))
            }))
        }
        SubagentTimelineEntry::UserMessage { text }
        | SubagentTimelineEntry::AgentMessage { text } => {
            transcript::sent(theme, text.clone(), &[])
        }
    }
}

fn render_tool(theme: &Theme, call: &SubagentToolCall) -> Div {
    let status = match call.status {
        ToolCallStatus::InProgress => tool_render::indicator("Running", theme.info, true),
        ToolCallStatus::Completed => tool_render::indicator("Completed", theme.success, false),
        ToolCallStatus::Failed => tool_render::indicator("Failed", theme.error, false),
        ToolCallStatus::Pending => tool_render::indicator("Pending", theme.muted, false),
        ToolCallStatus::Unknown => tool_render::indicator("Unknown", theme.muted, false),
    };
    let label = call.tool.as_deref().unwrap_or(&call.title);
    tool_render::card(
        theme,
        Text::new(theme, "tool-name", label.to_owned()),
        status,
    )
    .when(label != call.title, |card| {
        card.child(Text::new(theme, "tool-title", call.title.clone()))
    })
    .children(
        call.detail
            .as_ref()
            .filter(|detail| *detail != &call.title)
            .map(|detail| {
                div()
                    .text_color(theme.muted)
                    .child(Text::new(theme, "tool-detail", detail.clone()))
            }),
    )
    .children(call.diff.as_ref().map(|diff| {
        div()
            .child(Text::new(
                theme,
                "tool-diff-summary",
                format!("{}  +{}  −{}", diff.path, diff.added, diff.removed),
            ))
            .children(
                diff.unified
                    .as_ref()
                    .map(|text| tool_render::diff_block(theme, text.clone().into())),
            )
    }))
    .children(call.output_tail.as_deref().and_then(|text| {
        tool_render::agent_output(
            theme,
            label,
            call.kind == ToolKind::Execute || tool_render::is_bash(label),
            text,
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finishing_tool_activity_preserves_the_streamed_reply() {
        let mut activity = Activity::default();
        let _ = activity.apply(SubagentEvent::ToolCall {
            id: "read".into(),
            title: "Read lib.rs".into(),
            kind: ToolKind::Read,
            tool: Some("fs_read".into()),
            raw_input: None,
            status: ToolCallStatus::InProgress,
            result: None,
        });
        let report = "long reply\n".repeat(1500);
        let _ = activity.push_text(&report);
        activity.finish(false);
        assert!(activity.ends_with_message(&report));
        let [
            ActivityBlock {
                content: Block::Reply(reply),
                ..
            },
        ] = activity.blocks.as_slice()
        else {
            panic!("the tool and its reply belong to the same turn");
        };
        assert!(
            matches!(&reply.timeline[0], SubagentTimelineEntry::Tool(call)
            if call.status == ToolCallStatus::Failed)
        );
    }

    #[test]
    fn rewind_drops_the_prompt_and_everything_after_it() {
        let mut activity = Activity::default();
        activity.push_prompt("first question".into(), Vec::new());
        activity.push_text("first answer");
        activity.push_prompt("second question".into(), Vec::new());
        activity.push_text("second answer");

        assert_eq!(activity.len(), 4);
        assert_eq!(activity.prompt(2), Some("second question"));
        assert_eq!(activity.prompt(1), None, "an agent reply has no actions");
        assert_eq!(
            activity.summary(2),
            "user: first question\nreply: first answer"
        );

        let (messages, context) = activity.prefix(2);
        let roles = messages
            .iter()
            .map(|message| message.role.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            roles,
            [
                morpheus::types::MessageRole::User,
                morpheus::types::MessageRole::Assistant,
                morpheus::types::MessageRole::User
            ]
        );
        assert_eq!(context.items.len(), 3, "one context item per message");

        assert!(!activity.rewind(1), "an agent reply is not a prompt");
        assert!(activity.rewind(2));
        assert_eq!(activity.len(), 2);
        assert!(!activity.rewind(2), "the row is gone");
    }

    #[test]
    fn reply_rows_keep_their_identity_when_old_activity_is_evicted() {
        use morpheus_agents::activity::SUBAGENT_TIMELINE_MAX_ENTRIES;

        let mut activity = Activity::default();
        activity.push_prompt("First prompt".into(), Vec::new());
        let call = |index: usize, status| SubagentEvent::ToolCall {
            id: index.to_string(),
            title: format!("Read {index}"),
            kind: ToolKind::Read,
            status,
            raw_input: None,
            tool: None,
            result: None,
        };
        let limit = SUBAGENT_TIMELINE_MAX_ENTRIES;
        for index in 0..limit {
            let change = activity
                .apply(call(index, ToolCallStatus::InProgress))
                .unwrap();
            assert!(change.removed.is_empty());
        }
        assert_eq!(activity.len(), limit + 1);

        let change = activity.apply(call(5, ToolCallStatus::Completed)).unwrap();
        assert_eq!(change.remeasure, Some(6));
        assert!(change.removed.is_empty());

        let change = activity.push_text("The answer").unwrap();
        assert_eq!(change.removed, 1..2);
        assert_eq!(change.remeasure, Some(limit - 1));
        assert_eq!(activity.blocks[1].first_row_id, 2);
        assert_eq!(activity.len(), limit + 1);
        assert!(activity.ends_with_message("The answer"));

        let change = activity.push_text(" continues").unwrap();
        assert_eq!(change.remeasure, Some(limit));
        assert!(change.removed.is_empty());
        assert!(activity.ends_with_message("The answer continues"));

        let mut remeasured = Vec::new();
        activity.finish_rows(false, |row| remeasured.push(row));
        assert!(!remeasured.contains(&5));
        assert_eq!(remeasured.len(), limit - 2);
        activity.push_prompt("Second prompt".into(), Vec::new());
        assert_eq!(activity.blocks[2].first_row_id, limit + 2);
        assert_eq!(activity.len(), limit + 2);
    }

    #[test]
    fn queue_navigation_uses_agent_names_and_keeps_a_selection() {
        let mut subagents = Subagents::default();
        for agent in ["zulu", "alpha", "zulu", "beta", "alpha"] {
            subagents.start(&json!({"agent": agent}), None);
        }
        assert_eq!(subagents.cycle_queue(None, false), Some(4));
        assert_eq!(subagents.cycle_queue(Some(4), true), Some(3));
        assert_eq!(subagents.cycle_queue(Some(4), false), Some(2));
        subagents.start(&json!({"agent": "zulu"}), None);
        assert_eq!(subagents.step(2, false), 1);
        assert_eq!(subagents.cycle_queue(Some(4), false), Some(5));
    }

    #[test]
    fn background_report_keeps_its_own_subagent_card() {
        let mut subagents = Subagents::default();
        for reference in ["first", "second"] {
            subagents.start(
                &json!({"agent": "opencode", "input": reference}),
                Some(reference.into()),
            );
        }
        assert!(!subagents.activity(
            None,
            SubagentEvent::Message {
                text: "ambiguous".into()
            }
        ));
        let receipt = json!({
            "output": "Background spawned (task_id: test-task).",
            "stop_reason": "spawned"
        })
        .to_string();
        subagents.complete(Some("first"), None, Ok(&receipt));
        subagents.interrupt("Stopped");
        assert!(subagents.notification(None, "[automated notification] Background sub-agent test-task (agent=opencode) completed.\nFinal report:\nFirst report"));
        assert_eq!(subagents.entries[0].status, ToolStatus::Completed);
        assert_eq!(subagents.entries[0].report, "First report");
        assert_eq!(
            subagents.entries[1].status,
            ToolStatus::Failed("Stopped".into())
        );
        assert!(subagents.entries[1].report.is_empty());
    }
}
