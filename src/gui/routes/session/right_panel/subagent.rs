use std::sync::Arc;

use gpui::{Context, Div, FontWeight, Image, div, prelude::*, px};
use morpheus::types::ToolStatus;
use morpheus_agents::{
    SubAgentCallOutput,
    events::{PlanEntry, SubagentEvent, ToolCallStatus},
};
use serde_json::Value;

use crate::{component::agent_logo, theme::Theme, ui::button};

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
    lines: Vec<Line>,
}

enum Line {
    Prompt {
        text: String,
        images: Vec<Arc<Image>>,
    },
    Text {
        thought: bool,
        text: String,
    },
    Tool {
        id: String,
        title: String,
        status: ToolCallStatus,
    },
    Plan(Vec<PlanEntry>),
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
                entry.status = ToolStatus::Completed;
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
            Err(error) => entry.status = ToolStatus::Failed(error.to_owned()),
            Ok(output) => match serde_json::from_str::<SubAgentCallOutput>(output) {
                Ok(envelope) if envelope.stop_reason == "spawned" => {
                    entry.background_task = envelope
                        .output
                        .split_once("(task_id: ")
                        .and_then(|(_, tail)| tail.split_once(')'))
                        .map(|(id, _)| id.to_owned())
                        .or_else(|| entry.call_ref.clone());
                    if entry.final_stream_received {
                        entry.status = ToolStatus::Completed;
                    }
                }
                Ok(envelope) => {
                    entry.set_report(&envelope.output);
                    entry.status = if envelope.stop_reason == "end_turn" {
                        ToolStatus::Completed
                    } else {
                        ToolStatus::Failed(envelope.stop_reason.replace('_', " "))
                    };
                }
                Err(_) => {
                    entry.set_report(output);
                    entry.status = ToolStatus::Completed;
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
        entry.status = status;
        true
    }

    pub(in crate::routes::session) fn interrupt(&mut self, reason: &str) {
        for entry in &mut self.entries {
            if entry.status == ToolStatus::Running && entry.background_task.is_none() {
                entry.status = ToolStatus::Failed(reason.to_owned());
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
                            chat.right_panel.subagent_focus.focus(window);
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
                            .child(
                                div()
                                    .text_color(theme.muted)
                                    .child(tool_render::status_text(&entry.status)),
                            ),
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
                        chat.right_panel.subagent_focus.focus(window);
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
        self.lines.push(Line::Prompt { text, images });
    }

    pub(in crate::routes::session) fn push_text(&mut self, thought: bool, text: &str) {
        if let Some(Line::Text {
            thought: last,
            text: current,
        }) = self.lines.last_mut()
            && *last == thought
        {
            current.push_str(text);
            tool_render::trim_output(current);
        } else if !text.is_empty() {
            let mut text = text.to_owned();
            tool_render::trim_output(&mut text);
            self.lines.push(Line::Text { thought, text });
        }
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
                if let Some(Line::Prompt { images, .. }) = self.lines.last_mut() {
                    images.push(image);
                } else {
                    self.push_prompt(String::new(), vec![image]);
                }
            }
            SubagentEvent::Message { text } => self.push_text(false, &text),
            SubagentEvent::Thought { text } => self.push_text(true, &text),
            SubagentEvent::ToolCall {
                id, title, status, ..
            } => {
                if !self.update_tool(&id, Some(&title), Some(status)) {
                    self.lines.push(Line::Tool { id, title, status });
                }
            }
            SubagentEvent::ToolCallUpdate {
                id, status, title, ..
            } => {
                self.update_tool(&id, title.as_deref(), status);
            }
            SubagentEvent::Plan { entries } => {
                if let Some(Line::Plan(plan)) = self.lines.last_mut() {
                    *plan = entries;
                } else {
                    self.lines.push(Line::Plan(entries));
                }
            }
            _ => return false,
        }
        true
    }

    fn update_tool(
        &mut self,
        id: &str,
        title: Option<&str>,
        status: Option<ToolCallStatus>,
    ) -> bool {
        for line in self.lines.iter_mut().rev() {
            if matches!(line, Line::Prompt { .. }) {
                break;
            }
            if let Line::Tool {
                id: existing,
                title: old_title,
                status: old_status,
            } = line
                && existing == id
            {
                if let Some(title) = title {
                    *old_title = title.to_owned();
                }
                if let Some(status) = status {
                    *old_status = status;
                }
                return true;
            }
        }
        false
    }

    pub(in crate::routes::session) fn ends_with_message(&self, text: &str) -> bool {
        matches!(self.lines.last(), Some(Line::Text { thought: false, text: last }) if last.trim() == text.trim())
    }

    pub(in crate::routes::session) fn render(
        &self,
        theme: &Theme,
    ) -> impl Iterator<Item = Div> + '_ {
        let theme = *theme;
        self.lines.iter().map(move |line| line.render(&theme))
    }

    pub(in crate::routes::session) fn render_chat(
        &self,
        theme: &Theme,
    ) -> impl Iterator<Item = gpui::AnyElement> + '_ {
        let theme = *theme;
        self.lines.iter().map(move |line| match line {
            Line::Prompt { text, images } => {
                transcript::sent(&theme, text.clone(), images).into_any_element()
            }
            Line::Text {
                thought: false,
                text,
            } => crate::util::markdown::render(&theme, text),
            _ => line.render(&theme).into_any_element(),
        })
    }
}

impl Entry {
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
            tool_render::status_text(&self.status),
        )
        .when(!self.description.is_empty(), |card| {
            card.child(div().child(self.description.clone()))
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
                            .child(self.input.clone()),
                    )
                })
                .children(self.activity.render(theme))
                .when(report_is_new, |body| {
                    body.child(div().child(self.report.clone()))
                }),
        )
        .children(tool_render::failure(theme, &self.status))
    }
}

impl Line {
    fn render(&self, theme: &Theme) -> Div {
        match self {
            Self::Prompt { text, images } => div()
                .border_l_1()
                .border_color(theme.border)
                .pl(px(8.))
                .font_weight(FontWeight::MEDIUM)
                .when(!text.is_empty(), |line| line.child(text.clone()))
                .when(!images.is_empty(), |line| {
                    line.child(transcript::image_row(theme, images))
                }),
            Self::Text { thought, text } => div()
                .text_color(if *thought { theme.muted } else { theme.text })
                .child(text.clone()),
            Self::Tool { title, status, .. } => {
                let marker = match status {
                    ToolCallStatus::Completed => "[x]",
                    ToolCallStatus::Failed => "[!]",
                    ToolCallStatus::InProgress => "[~]",
                    _ => "[ ]",
                };
                div()
                    .text_color(theme.muted)
                    .child(format!("{marker} {title}"))
            }
            Self::Plan(entries) => div().children(
                entries
                    .iter()
                    .map(|entry| div().text_color(theme.muted).child(entry.content.clone())),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
