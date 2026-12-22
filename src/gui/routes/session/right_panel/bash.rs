use gpui::{
    ClipboardItem, Context, Div, ListSizingBehavior, SharedString, div, prelude::*, px,
    uniform_list,
};

use super::Chat;
use crate::{theme::Theme, ui::button};

use super::super::tool_render;

pub(super) fn render(theme: &Theme, chat: &Chat, cx: &mut Context<Chat>) -> Div {
    let state = &chat.right_panel;
    let selected = chat.tool_index.selected_bash(
        state
            .bash_selection
            .as_deref()
            .filter(|_| state.bash_history),
        &chat.session.messages,
    );
    let history = state.bash_history;
    let waiting = chat.waiting_tool();
    let commands = history.then(|| {
        let chat_view = cx.weak_entity();
        let selected = selected.map(|(id, _)| id.to_owned());
        let theme = *theme;
        uniform_list(
            "bash-history-commands",
            chat.tool_index.bash_count(),
            move |range, _, cx| {
                chat_view
                    .read_with(cx, |chat, _| {
                        let waiting = chat.waiting_tool();
                        range
                            .map(|row| {
                                let (id, part) =
                                    chat.tool_index.bash_at(row, &chat.session.messages);
                                let command = tool_render::bash_command(part)
                                    .unwrap_or_else(|| "Bash".to_owned());
                                let view = chat_view.clone();
                                let id = id.to_owned();
                                div().pb(px(3.)).child(
                                    div()
                                        .id(("bash-run", row))
                                        .tab_index(0)
                                        .cursor_pointer()
                                        .rounded(px(5.))
                                        .p(px(6.))
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .when(selected.as_deref() == Some(id.as_str()), |row| {
                                            row.bg(theme.selected)
                                        })
                                        .hover(move |style| style.bg(theme.hover))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .truncate()
                                                .child(command),
                                        )
                                        .child(tool_render::card_status(&theme, part, waiting))
                                        .on_click(move |_, _, cx| {
                                            let _ = view.update(cx, |chat, cx| {
                                                chat.right_panel.bash_selection = Some(id.clone());
                                                cx.notify();
                                            });
                                        }),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            },
        )
        .with_sizing_behavior(ListSizingBehavior::Infer)
        .max_h(px(210.))
    });

    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .text_size(px(12.))
        .child(
            div()
                .flex()
                .gap(px(6.))
                .children([("Live", false), ("History", true)].map(|(label, active)| {
                    button(theme, ("bash-mode", usize::from(active)), label)
                        .when(history == active, |button| button.bg(theme.selected))
                        .on_click(cx.listener(move |chat, _, _, cx| {
                            chat.right_panel.bash_history = active;
                            cx.notify();
                        }))
                })),
        )
        .children(commands)
        .children(selected.map(|(id, part)| {
            let command = tool_render::bash_command(part);
            let output = tool_render::bash_output(part);
            div()
                .id(SharedString::from(format!("bash-details-{id}")))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(tool_render::bash_card(
                    theme,
                    "Command",
                    part,
                    px(320.),
                    tool_render::card_status(theme, part, waiting),
                ))
                .child(
                    div().flex().flex_wrap().gap(px(4.)).children(
                        [("Copy command", command), ("Copy output", output)]
                            .into_iter()
                            .filter_map(|(label, content)| {
                                content.map(|content| {
                                    button(theme, label, label).on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            content.clone(),
                                        ));
                                    })
                                })
                            }),
                    ),
                )
        }))
        .when(selected.is_none(), |section| {
            section.child(div().text_color(theme.muted).child("No commands have run."))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn history_selection_survives_new_commands() {
        let mut messages = Vec::new();
        for command in ["first", "second", "third"] {
            tool_render::record(
                &mut messages,
                tool_render::BASH.into(),
                json!({"command": command}),
                None,
            );
        }
        let index = super::super::super::tool_index::ToolIndex::new(&messages);
        assert_eq!(
            index.selected_bash(None, &messages).unwrap().1.input["command"],
            "third"
        );
        assert_eq!(
            index
                .selected_bash(Some(&messages[0].id), &messages)
                .unwrap()
                .1
                .input["command"],
            "first"
        );
        assert_eq!(index.bash_at(0, &messages).1.input["command"], "first");
    }
}
