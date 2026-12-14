use gpui::{ClipboardItem, Context, Div, SharedString, div, prelude::*, px};
use morpheus::types::{Message, ToolPart};

use super::{Chat, tools};
use crate::{theme::Theme, ui::button};

use super::super::tool_render;

fn runs(messages: &[Message]) -> impl DoubleEndedIterator<Item = (&str, &ToolPart)> {
    tools(messages).filter(|(_, part)| tool_render::is_bash(&part.tool))
}

fn selected_run<'a>(
    messages: &'a [Message],
    selection: Option<&str>,
) -> Option<(&'a str, &'a ToolPart)> {
    selection
        .and_then(|selection| runs(messages).find(|(id, _)| *id == selection))
        .or_else(|| runs(messages).next())
}

pub(super) fn render(theme: &Theme, chat: &Chat, cx: &mut Context<Chat>) -> Div {
    let state = &chat.right_panel;
    let selected = selected_run(
        &chat.session.messages,
        state
            .bash_selection
            .as_deref()
            .filter(|_| state.bash_history),
    );
    let history = state.bash_history;
    let waiting =
        super::super::agent_loop::waiting_tool(chat.turn.as_ref(), &chat.session.messages);
    let commands = div()
        .id("bash-history-commands")
        .max_h(px(210.))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(3.))
        .when(history, |list| {
            list.children(runs(&chat.session.messages).rev().map(|(id, part)| {
                let id = id.to_owned();
                let command = part.input["command"].as_str().unwrap_or("Bash");
                div()
                    .id(SharedString::from(format!("bash-run-{id}")))
                    .tab_index(0)
                    .cursor_pointer()
                    .rounded(px(5.))
                    .p(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .when(
                        selected.is_some_and(|(selected, _)| selected == id),
                        |row| row.bg(theme.selected),
                    )
                    .hover({
                        let hover = theme.hover;
                        move |style| style.bg(hover)
                    })
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .child(command.to_owned()),
                    )
                    .child(tool_render::card_status(theme, part, waiting))
                    .on_click(cx.listener(move |chat, _, _, cx| {
                        chat.right_panel.bash_selection = Some(id.clone());
                        cx.notify();
                    }))
            }))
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
        .when(history, |section| section.child(commands))
        .children(selected.map(|(id, part)| {
            let command = part.input["command"].as_str().map(str::to_owned);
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
        assert_eq!(
            selected_run(&messages, None).unwrap().1.input["command"],
            "third"
        );
        assert_eq!(
            selected_run(&messages, Some(&messages[0].id))
                .unwrap()
                .1
                .input["command"],
            "first"
        );
        assert_eq!(
            runs(&messages).rev().next().unwrap().1.input["command"],
            "first"
        );
    }
}
