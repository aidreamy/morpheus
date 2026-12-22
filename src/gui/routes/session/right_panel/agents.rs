use gpui::{Context, Div, Pixels, SharedString, Stateful, Window, div, prelude::*, px};

use super::super::{
    Chat,
    agents_split::{AgentPane, MAX_PANES, MORPHEUS},
    split_chat::{DragSource, draggable},
};
use crate::{
    component::agent_logo,
    theme::Theme,
    ui::{button, button_with_content},
};

pub(super) fn render(
    chat: &Chat,
    theme: &Theme,
    window: &Window,
    cx: &mut Context<Chat>,
    main_docked: Option<Div>,
) -> Div {
    let split_active = !chat.agents.chat.is_empty();
    let main_in_split = chat.agents.chat.has_main();
    let roster_rows = chat.agents.panes.len() + usize::from(split_active);
    let roster_height = px((roster_rows as f32 * 34.).min(102.));
    let detail_height =
        (window.viewport_size().height - px(170.) - roster_height).clamp(px(155.), px(380.));
    let picker_query = chat
        .agents
        .picker_filter
        .as_ref()
        .map_or_else(String::new, |field| field.read(cx).value().to_lowercase());
    let picker_agents: Vec<&'static str> = std::iter::once(MORPHEUS)
        .chain(chat.agents.picker_agents.iter().copied())
        .filter(|agent| picker_query.is_empty() || agent.to_lowercase().contains(&picker_query))
        .collect();
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(div().flex().flex_wrap().gap(px(6.)).when(
            chat.agents.panes.len() < MAX_PANES,
            |heading| {
                heading.child(
                    button(
                        theme,
                        "add-agent-pane",
                        if chat.agents.picking {
                            "Close picker"
                        } else {
                            "Add agent"
                        },
                    )
                    .on_click(cx.listener(|chat, _, window, cx| chat.open_agents("", window, cx))),
                )
            },
        ))
        .when(chat.agents.picking, |section| {
            section
                .children(chat.agents.picker_filter.clone())
                .when(picker_agents.is_empty(), |picker| {
                    picker.child(
                        div()
                            .px(px(4.))
                            .py(px(6.))
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .child("No matching agents"),
                    )
                })
                .child(
                    div()
                        .id("agent-picker")
                        .flex()
                        .flex_wrap()
                        .gap(px(4.))
                        .max_h(px(136.))
                        .overflow_y_scroll()
                        .children(picker_agents.into_iter().map(|agent| {
                            draggable(
                                agent_logo::with_tooltip(
                                    agent,
                                    button_with_content(
                                        theme,
                                        SharedString::from(format!("agent-choice-{agent}")),
                                        agent_logo::display(theme, agent, px(18.)),
                                    ),
                                ),
                                DragSource::Picker(agent),
                                agent,
                                cx,
                            )
                            .on_click(cx.listener(
                                move |chat, _, window, cx| chat.add_agent(agent, window, cx),
                            ))
                        })),
                )
        })
        .when(!chat.agents.panes.is_empty(), |section| {
            section.child(
                div()
                    .id("agent-roster")
                    .max_h(px(102.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .when(split_active, |roster| {
                        roster.child(main_row(theme, chat, main_in_split, cx))
                    })
                    .children(chat.agents.panes.iter().enumerate().map(|(index, pane)| {
                        row(
                            theme,
                            pane,
                            index + 1,
                            chat.agents.selected == Some(pane.id())
                                || chat.prompt.read(cx).target() == Some(pane.id()),
                            cx,
                        )
                    })),
            )
        })
        .when_some(main_docked, |section, body| {
            let name = chat.primary_agent_label(cx).to_owned();
            section.child(
                div()
                    .id("docked-main-pane")
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .p(px(8.))
                    .h(detail_height)
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border)
                    .capture_any_mouse_down(cx.listener(
                        |chat, event: &gpui::MouseDownEvent, _, cx| {
                            if event.button == gpui::MouseButton::Left {
                                chat.set_prompt_owner(None, cx);
                            }
                        },
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(draggable(
                                div()
                                    .id("docked-main-logo")
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(agent_logo::display(theme, &name, px(18.))),
                                DragSource::ChatPane(None),
                                &name,
                                cx,
                            ))
                            .child(
                                button(theme, "show-main-pane", "Show").on_click(cx.listener(
                                    |chat, _, window, cx| chat.restore_main_pane(window, cx),
                                )),
                            ),
                    )
                    .child(body),
            )
        })
        .when(!chat.agents.zoomed, |section| {
            section.children(
                chat.agents
                    .selected()
                    .map(|pane| details(theme, chat, pane, Some(detail_height), cx)),
            )
        })
}

fn main_row(theme: &Theme, chat: &Chat, in_split: bool, cx: &mut Context<Chat>) -> Div {
    let name = chat.primary_agent_label(cx).to_owned();
    let selected = chat.prompt.read(cx).target().is_none();
    let select = button_with_content(
        theme,
        "select-main-agent",
        div()
            .flex()
            .items_center()
            .gap(px(5.))
            .child("0 ·")
            .child(agent_logo::display(theme, &name, px(18.))),
    )
    .when(selected, |button| button.bg(theme.selected));
    let select = draggable(select, DragSource::ChatPane(None), &name, cx);
    let toggle = if in_split {
        button(theme, "dock-main-agent", "Dock")
            .on_click(cx.listener(|chat, _, window, cx| chat.dock_main_pane(window, cx)))
    } else {
        button(theme, "show-main-agent", "Show")
            .on_click(cx.listener(|chat, _, window, cx| chat.restore_main_pane(window, cx)))
    };
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .min_w_0()
        .child(
            agent_logo::with_tooltip(&name, select)
                .on_click(cx.listener(|chat, _, window, cx| chat.focus_chat_pane(None, window, cx))),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(theme.muted)
                .child(chat.status_label()),
        )
        .child(toggle)
}

fn row(
    theme: &Theme,
    pane: &AgentPane,
    position: usize,
    selected: bool,
    cx: &mut Context<Chat>,
) -> Div {
    let id = pane.id();
    let name = pane.name(cx).to_owned();
    let status = pane.status(cx);
    let select = button_with_content(
        theme,
        ("select-agent", id),
        div()
            .flex()
            .items_center()
            .gap(px(5.))
            .child(format!("{position} ·"))
            .child(agent_logo::display(theme, &name, px(18.))),
    )
    .when(selected, |button| button.bg(theme.selected));
    let select = draggable(select, DragSource::SidebarPane(id), &name, cx);
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .min_w_0()
        .child(
            agent_logo::with_tooltip(&name, select).on_click(
                cx.listener(move |chat, _, window, cx| chat.select_agent(id, window, cx)),
            ),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(theme.muted)
                .child(status),
        )
        .child(
            button(theme, ("close-agent", id), "Close")
                .on_click(cx.listener(move |chat, _, window, cx| chat.close_agent(id, window, cx))),
        )
}

pub(in crate::routes::session) fn details(
    theme: &Theme,
    chat: &Chat,
    pane: &AgentPane,
    inline_height: Option<Pixels>,
    cx: &mut Context<Chat>,
) -> Stateful<Div> {
    let label = pane.name(cx).to_owned();
    let zoomed = inline_height.is_none();
    let managing = chat.coworkers.pane_manager_active(pane.id().as_u64());
    div()
        .id(("agent-pane-details", pane.id()))
        .track_focus(&chat.right_panel.agent_focus)
        .key_context("AgentPane")
        .flex()
        .flex_col()
        .min_w_0()
        .min_h_0()
        .when(zoomed, |view| view.flex_1())
        .when_some(inline_height, |view, height| {
            view.h(height)
                .p(px(8.))
                .gap(px(8.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .when(zoomed, |header| header.px(px(24.)).pt(px(8.)))
                .child(
                    div()
                        .id("detail-agent-logo")
                        .min_w_0()
                        .truncate()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(agent_logo::display(theme, &label, px(18.)))
                        .when(!zoomed, |logo| {
                            draggable(logo, DragSource::SidebarPane(pane.id()), &label, cx)
                        }),
                )
                .children(managing.then(|| div().text_color(theme.muted).child("Manager")))
                .child(
                    button(
                        theme,
                        "zoom-agent-pane",
                        if zoomed {
                            "Restore · Ctrl+O"
                        } else {
                            "Expand · Ctrl+O"
                        },
                    )
                    .on_click(
                        cx.listener(|chat, _, window, cx| chat.toggle_agent_zoom(window, cx)),
                    ),
                ),
        )
        .child(pane.view())
}
