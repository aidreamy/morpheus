use gpui::{Div, FontWeight, div, prelude::*, px};
use morpheus::types::{ToolPart, ToolStatus};
use morpheus_tools::plan::types::{TodoList, TodoStatus};
use serde::Deserialize;

use crate::{theme::Theme, util::selectable::Text};

use super::super::tool_render;

#[derive(Deserialize)]
struct Output {
    list: TodoList,
}

fn parse(part: &ToolPart) -> Option<TodoList> {
    let output = serde_json::from_str::<Output>(part.output.as_deref()?).ok()?;
    Some(output.list)
}

pub(in crate::routes::session) fn render_call(theme: &Theme, part: &ToolPart, status: Div) -> Div {
    let list = parse(part);
    let title = if list.is_some() {
        "Todos"
    } else {
        "TODO Write"
    };
    render(theme, title, part, list, status)
}

pub(super) fn render_latest(theme: &Theme, part: &ToolPart) -> Option<Div> {
    let list = parse(part)?;
    Some(render(
        theme,
        "TODO",
        part,
        Some(list),
        tool_render::status(theme, &part.status),
    ))
}

fn render(theme: &Theme, title: &str, part: &ToolPart, list: Option<TodoList>, status: Div) -> Div {
    let completion = list.as_ref().map(|list| {
        let done = list
            .items
            .iter()
            .filter(|item| item.status == TodoStatus::Completed)
            .count();
        format!("{done}/{} completed", list.items.len())
    });
    tool_render::card(
        theme,
        Text::new(theme, "tool-name", title.to_owned()),
        status,
    )
    .children(completion.map(|summary| {
        div()
            .text_color(theme.muted)
            .child(Text::new(theme, "todo-summary", summary))
    }))
    .when(
        list.as_ref().is_some_and(|list| list.items.is_empty()),
        |card| {
            card.child(
                div()
                    .text_color(theme.muted)
                    .child("No tasks in this list."),
            )
        },
    )
    .children(
        list.into_iter()
            .flat_map(|list| list.items)
            .enumerate()
            .map(|(index, item)| {
                let (marker, dimmed) = match item.status {
                    TodoStatus::Completed => ("[✓]", true),
                    TodoStatus::Cancelled => ("[-]", true),
                    TodoStatus::InProgress => ("[•]", false),
                    TodoStatus::Pending => ("[ ]", false),
                };
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .child(div().flex_shrink_0().text_color(theme.muted).child(marker))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(if dimmed { theme.muted } else { theme.text })
                            .when(item.status == TodoStatus::InProgress, |item| {
                                item.font_weight(FontWeight::SEMIBOLD)
                            })
                            .when(item.status == TodoStatus::Completed, |item| {
                                item.line_through()
                            })
                            .child(Text::new(theme, ("todo-item", index), item.description)),
                    )
            }),
    )
    .children(tool_render::failure(theme, &part.status))
}

pub(in crate::routes::session) fn is_snapshot(part: &ToolPart) -> bool {
    part.status == ToolStatus::Completed && parse(part).is_some()
}
