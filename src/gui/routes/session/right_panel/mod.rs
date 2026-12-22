//! Dock for the active session's tasks, commands and agent activity.

mod agents;
mod bash;
mod subagent;
pub(super) mod todo;
mod types;

pub(super) use agents::details as agent_details;
pub(super) use subagent::{Activity, REPLY_GAP, RowsChanged, Subagents};
pub(super) use types::RightPanelState;
pub(crate) use types::View;

use gpui::{Context, Div, Pixels, Stateful, Window, div, prelude::*, px};
use gpui_base::ElementExt;
use morpheus::harness::agent_coworkers::{self, TaskStatus};

use super::Chat;
#[cfg(test)]
use super::tool_render;
use crate::{
    theme::Theme,
    ui::{
        button,
        panel::{self, Side},
    },
    util::selectable::Text,
};

pub(super) fn fits(window: &Window) -> bool {
    window.viewport_size().width >= px(800.)
}

pub(super) fn has_content(chat: &Chat) -> bool {
    !chat.agents.panes.is_empty()
        || chat.agents.picking
        || chat.subagents.has_entries()
        || chat.tool_index.has_bash()
        || chat
            .tool_index
            .latest_todo(&chat.session.messages)
            .is_some()
}

fn heading(theme: &Theme, title: &'static str, node: Div) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .text_size(px(13.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .child(title),
        )
        .child(node)
}

pub(super) fn render(
    theme: &Theme,
    chat: &Chat,
    window: &Window,
    cx: &mut Context<Chat>,
    main_docked: Option<Div>,
) -> Stateful<Div> {
    let state = &chat.right_panel;
    let view = state.view;
    let narrow = !fits(window);
    let expose_chat = narrow && chat.agents.chat.drag_source(cx).is_some();
    let width = Side::Right.clamp_width(state.width, window);
    let overview = view == View::Overview;
    let latest = chat.tool_index.latest_todo(&chat.session.messages);
    let show_bash = view == View::Bash || (overview && chat.tool_index.has_bash());
    let show_subagents = view == View::Subagents || (overview && chat.subagents.has_entries());
    let mut body = div().flex().flex_col().gap(px(14.)).p(px(10.));
    if overview {
        body = body.child(heading(
            theme,
            "Agents",
            agents::render(chat, theme, window, cx, main_docked),
        ));
    }
    if show_subagents {
        body = body.child(
            div()
                .id("subagents-section")
                .key_context("PanelHistory")
                .track_focus(&state.subagent_focus)
                .child(heading(
                    theme,
                    "Subagents",
                    chat.subagents.render(theme, state.subagent_selection, cx),
                )),
        );
    }
    if show_bash {
        body = body.child(
            div()
                .id("bash-section")
                .key_context("PanelHistory")
                .track_focus(&state.bash_focus)
                .child(heading(theme, "Bash", bash::render(theme, chat, cx))),
        );
    }
    let tasks = chat.coworkers.scope(agent_coworkers::task_list);
    if (view == View::Todo || overview) && !tasks.is_empty() {
        body = body.child(heading(
            theme,
            "Shared tasks",
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .children(tasks.into_iter().enumerate().map(|(index, task)| {
                    let status = match task.status {
                        TaskStatus::Pending => "Pending",
                        TaskStatus::InProgress => "In progress",
                        TaskStatus::Completed => "Completed",
                        TaskStatus::Blocked => "Blocked",
                    };
                    let metadata = if let Some(owner) = task.owner {
                        format!("{status} · {owner}")
                    } else {
                        status.to_owned()
                    };
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(Text::new(theme, ("task-title", index), task.title))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme.muted)
                                .child(Text::new(theme, ("task-metadata", index), metadata)),
                        )
                })),
        ));
    }
    if view == View::Todo || (overview && latest.is_some()) {
        let todo = latest
            .and_then(|part| todo::render_latest(theme, part))
            .unwrap_or_else(|| {
                div()
                    .text_color(theme.muted)
                    .child("No task list has been recorded.")
            });
        body = body.child(todo);
    }

    let panel = div()
        .id("right-panel")
        .track_focus(&state.focus)
        .relative()
        .flex()
        .flex_col()
        .min_h_0()
        .min_w_0()
        .flex_shrink_0()
        .bg(theme.panel)
        .text_color(theme.text)
        .text_size(px(13.))
        .line_height(px(18.))
        .when(narrow, |panel| {
            panel
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .occlude()
                .w(if expose_chat {
                    gpui::relative(0.5)
                } else {
                    gpui::relative(1.)
                })
        })
        .when(!narrow, |panel| panel.w(width))
        .on_key_down(crate::routes::handle_tab)
        .child(
            div()
                .relative()
                .flex()
                .flex_wrap()
                .gap(px(4.))
                .p(px(8.))
                .flex_shrink_0()
                .child(
                    div()
                        .absolute()
                        .left(px(12.))
                        .right(px(12.))
                        .bottom_0()
                        .h(px(1.))
                        .bg(theme.border),
                )
                .children(View::ALL.map(|option| {
                    button(
                        theme,
                        ("panel-view", option as usize),
                        format!("{} · {}", option.label(), option.shortcut()),
                    )
                    .text_size(px(11.))
                    .px(px(6.))
                    .py(px(4.))
                    .when(view == option, |tab| tab.bg(theme.selected))
                    .on_click(
                        cx.listener(move |chat, _, window, cx| chat.show_panel(option, window, cx)),
                    )
                }))
                .when(narrow, |header| {
                    header.child(
                        button(theme, "close-narrow-panel", "Close")
                            .text_size(px(11.))
                            .px(px(6.))
                            .py(px(4.))
                            .on_click(cx.listener(|chat, _, window, cx| {
                                chat.toggle_right_panel(window, cx)
                            })),
                    )
                }),
        )
        .child(
            div()
                .id(("right-panel-activity", view as usize))
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&state.scroll[view as usize])
                .child(body)
                .contain_text_selection("right-panel-selection"),
        )
        .when(!narrow, |dock| {
            dock.child(panel::divider(
                theme,
                Side::Right,
                cx.listener(|chat, width: &Pixels, _, cx| {
                    chat.right_panel.width = *width;
                    cx.notify();
                }),
            ))
        });
    chat.sidebar_drop_target(panel, theme, cx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use morpheus::types::ToolStatus;
    use serde_json::json;

    #[test]
    fn todo_falls_back_to_last_valid_snapshot_including_empty_list() {
        let mut messages = Vec::new();
        for (id, output) in [
            (
                "filled",
                json!({"list":{"items":[{"id":"task-1","description":"Read","status":"pending","depends_on":[]}]}}),
            ),
            ("empty", json!({"list":{"items":[]}})),
            ("invalid", json!({"list":{"items":null}})),
        ] {
            tool_render::record(
                &mut messages,
                tool_render::TODO.into(),
                json!({}),
                Some(id.into()),
            );
            let morpheus::types::Part::Tool(part) = &mut messages.last_mut().unwrap().parts[0]
            else {
                unreachable!();
            };
            part.output = Some(output.to_string());
            part.status = ToolStatus::Completed;
        }
        assert_eq!(
            super::super::tool_index::ToolIndex::new(&messages)
                .latest_todo(&messages)
                .unwrap()
                .tool_call_id
                .as_deref(),
            Some("empty")
        );
    }
}
