use gpui::{Div, FontWeight, div, prelude::*, px, relative, svg};
use morpheus::types::{ToolPart, ToolStatus};
use morpheus_tools::plan::types::{TodoList, TodoStatus};
use serde::Deserialize;

use crate::{theme::{self, Theme}, util::selectable::Text};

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

fn checkbox(theme: &Theme, status: TodoStatus) -> Div {
    let (border, fill, icon) = match status {
        TodoStatus::Completed => (
            theme.success,
            Some(theme.success),
            Some(("todo-check.svg", theme::contrast_text(theme.success))),
        ),
        TodoStatus::InProgress => (theme.info, None, None),
        TodoStatus::Cancelled => (theme.muted, None, Some(("todo-dash.svg", theme.muted))),
        TodoStatus::Pending => (theme.muted, None, None),
    };
    let box_el = div()
        .flex()
        .size(px(14.))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .border_color(border)
        .when_some(fill, |element, fill| element.bg(fill))
        .when(status == TodoStatus::InProgress, |element| {
            element.child(div().size(px(6.)).rounded(px(2.)).bg(theme.info))
        })
        .when_some(icon, |element, (path, color)| {
            element.child(svg().path(path).size(px(10.)).text_color(color))
        });
    div().mt(px(2.)).flex_shrink_0().child(box_el)
}

fn progress_bar(theme: &Theme, done: usize, total: usize) -> Option<Div> {
    if total == 0 {
        return None;
    }
    let fraction = done as f32 / total as f32;
    Some(
        div()
            .w_full()
            .h(px(4.))
            .rounded(px(2.))
            .bg(theme.border)
            .child(
                div()
                    .h_full()
                    .rounded(px(2.))
                    .bg(theme.success)
                    .when(done > 0, |bar| bar.w(relative(fraction))),
            ),
    )
}

fn render(theme: &Theme, title: &str, part: &ToolPart, list: Option<TodoList>, status: Div) -> Div {
    let summary = list.as_ref().map(|list| {
        let done = list
            .items
            .iter()
            .filter(|item| item.status == TodoStatus::Completed)
            .count();
        (done, list.items.len())
    });
    tool_render::card(
        theme,
        Text::new(theme, "tool-name", title.to_owned()),
        status,
    )
    .children(
        summary
            .and_then(|(done, total)| progress_bar(theme, done, total)),
    )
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
                let dimmed = matches!(
                    item.status,
                    TodoStatus::Completed | TodoStatus::Cancelled
                );
                div()
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .py(px(2.))
                    .child(checkbox(theme, item.status))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(if dimmed { theme.muted } else { theme.text })
                            .when(item.status == TodoStatus::InProgress, |item| {
                                item.font_weight(FontWeight::SEMIBOLD)
                            })
                            .when(dimmed, |item| item.line_through())
                            .child(Text::new(theme, ("todo-item", index), item.description)),
                    )
            }),
    )
    .children(tool_render::failure(theme, &part.status))
}

pub(in crate::routes::session) fn is_snapshot(part: &ToolPart) -> bool {
    part.status == ToolStatus::Completed && parse(part).is_some()
}
