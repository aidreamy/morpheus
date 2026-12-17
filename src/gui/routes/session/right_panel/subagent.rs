use std::sync::Arc;

use gpui::{
    Context, Div, ElementId, FontWeight, Image, SharedString, Stateful, div, prelude::*, px,
};
use morpheus::types::ToolStatus;
use morpheus_agents::{
    SubAgentCallOutput,
    activity::{SubagentActivity, SubagentTimelineEntry, SubagentToolCall},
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
    blocks: Vec<Block>,
}

enum Block {
    Prompt {
        text: String,
        images: Vec<Arc<Image>>,
    },
    Reply(SubagentActivity),
}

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
            .is_some_and(|entry| entry.activity.apply(event))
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
            entry.activity.push_text(false, output);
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
    pub(in crate::routes::session) fn push_prompt(
        &mut self,
        text: String,
        images: Vec<Arc<Image>>,
    ) {
        self.blocks.push(Block::Prompt { text, images });
    }

    pub(in crate::routes::session) fn push_text(&mut self, thought: bool, text: &str) {
        let text = text.to_owned();
        self.apply(if thought {
            SubagentEvent::Thought { text }
        } else {
            SubagentEvent::Message { text }
        });
    }

    pub(in crate::routes::session) fn apply(&mut self, event: SubagentEvent) -> bool {
        match event {
            SubagentEvent::UserMessage { text } | SubagentEvent::AgentMessage { text } => {
                self.push_prompt(text, Vec::new());
            }
            SubagentEvent::UserImage { mime_type, data } => {
                let Some(image) = transcript::preview(&mime_type, &data) else {
                    return false;
                };
                if let Some(Block::Prompt { images, .. }) = self.blocks.last_mut() {
                    images.push(image);
                } else {
                    self.push_prompt(String::new(), vec![image]);
                }
            }
            event @ (SubagentEvent::Message { .. }
            | SubagentEvent::Thought { .. }
            | SubagentEvent::ToolCall { .. }
            | SubagentEvent::ToolCallUpdate { .. }
            | SubagentEvent::Plan { .. }) => {
                if let Some(Block::Reply(reply)) = self.blocks.last_mut() {
                    return reply.apply(&event);
                }
                let mut reply = SubagentActivity::default();
                if !reply.apply(&event) {
                    return false;
                }
                self.blocks.push(Block::Reply(reply));
            }
            _ => return false,
        }
        true
    }

    pub(in crate::routes::session) fn finish(&mut self, completed: bool) {
        self.finish_rows(completed, |_| {});
    }

    pub(in crate::routes::session) fn finish_rows(
        &mut self,
        completed: bool,
        mut changed: impl FnMut(usize),
    ) {
        for (index, block) in self.blocks.iter_mut().enumerate() {
            if let Block::Reply(reply) = block {
                let mut dirty = false;
                for entry in &mut reply.timeline {
                    if let SubagentTimelineEntry::Tool(call) = entry {
                        call.status = match call.status {
                            ToolCallStatus::InProgress if completed => {
                                dirty = true;
                                ToolCallStatus::Completed
                            }
                            ToolCallStatus::Pending | ToolCallStatus::InProgress => {
                                dirty = true;
                                ToolCallStatus::Failed
                            }
                            status => status,
                        };
                    }
                }
                if dirty {
                    changed(index);
                }
            }
        }
    }

    pub(in crate::routes::session) fn ends_with_message(&self, text: &str) -> bool {
        matches!(self.blocks.last(), Some(Block::Reply(reply))
            if matches!(reply.timeline.last(), Some(SubagentTimelineEntry::Message { text: last } | SubagentTimelineEntry::Report { text: last, .. }) if last.trim() == text.trim()))
    }

    pub(in crate::routes::session) fn render(
        &self,
        theme: &Theme,
    ) -> impl Iterator<Item = Stateful<Div>> + '_ {
        self.render_blocks(theme, false, false)
    }

    pub(in crate::routes::session) fn len(&self) -> usize {
        self.blocks.len()
    }

    fn render_blocks(
        &self,
        theme: &Theme,
        expanded: bool,
        streaming: bool,
    ) -> impl Iterator<Item = Stateful<Div>> + '_ {
        let theme = *theme;
        (0..self.len()).map(move |index| self.render_row(theme, index, expanded, streaming))
    }

    pub(in crate::routes::session) fn render_row(
        &self,
        theme: Theme,
        index: usize,
        expanded: bool,
        streaming: bool,
    ) -> Stateful<Div> {
        let block = &self.blocks[index];
        let live_block = streaming && index + 1 == self.blocks.len();
        div().id(("agent-block", index)).child(match block {
            Block::Prompt { text, images } if expanded => {
                transcript::sent(&theme, text.clone(), images)
            }
            Block::Prompt { text, images } => div()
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
            Block::Reply(reply) => {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .children(reply.timeline.iter().enumerate().map(|(index, entry)| {
                        let id = match entry {
                            SubagentTimelineEntry::Tool(call) => ElementId::Name(
                                SharedString::from(format!("agent-tool-{}", call.id)),
                            ),
                            _ => ("agent-entry", index).into(),
                        };
                        let live_entry = live_block && index + 1 == reply.timeline.len();
                        div().id(id).child(render_entry(&theme, entry, live_entry))
                    }))
            }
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
        activity.apply(SubagentEvent::ToolCall {
            id: "read".into(),
            title: "Read lib.rs".into(),
            kind: ToolKind::Read,
            tool: Some("fs_read".into()),
            raw_input: None,
            status: ToolCallStatus::InProgress,
        });
        let report = "long reply\n".repeat(1500);
        activity.push_text(false, &report);
        activity.finish(false);
        assert!(activity.ends_with_message(&report));
        let [Block::Reply(reply)] = activity.blocks.as_slice() else {
            panic!("the tool and its reply belong to the same turn");
        };
        assert!(
            matches!(&reply.timeline[0], SubagentTimelineEntry::Tool(call)
            if call.status == ToolCallStatus::Failed)
        );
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
