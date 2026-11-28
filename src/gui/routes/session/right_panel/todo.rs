use gpui::{Div, FontWeight, div, prelude::*, px};
use morpheus::types::{ToolPart, ToolStatus};
use serde::Deserialize;

use crate::theme::Theme;

use super::super::tool_render;

#[derive(Deserialize)]
struct Output {
    list: List,
}

#[derive(Deserialize)]
struct List {
    items: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    #[serde(default)]
    description: String,
    #[serde(default)]
    status: String,
}

fn parse(part: &ToolPart) -> Option<List> {
    let output = serde_json::from_str::<Output>(part.output.as_deref()?).ok()?;
    Some(output.list)
}

pub(in crate::routes::session) fn render_call(theme: &Theme, part: &ToolPart) -> Div {
    let list = parse(part);
    let title = if list.is_some() {
        "Todos"
    } else {
        "TODO Write"
    };
    render(theme, title, part, list)
}

pub(super) fn render_latest(theme: &Theme, part: &ToolPart) -> Option<Div> {
    let list = parse(part)?;
    (!list.items.is_empty()).then(|| render(theme, "Todos", part, Some(list)))
}

pub(super) fn has_items(part: &ToolPart) -> bool {
    parse(part).is_some_and(|list| !list.items.is_empty())
}

fn render(theme: &Theme, title: &str, part: &ToolPart, list: Option<List>) -> Div {
    tool_render::card(
        theme,
        title.to_owned(),
        tool_render::status_text(&part.status),
    )
    .children(list.into_iter().flat_map(|list| list.items).map(|item| {
        let (marker, dimmed) = match item.status.as_str() {
            "completed" => ("[✓]", true),
            "cancelled" => ("[-]", true),
            "in_progress" => ("[•]", false),
            _ => ("[ ]", false),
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
                    .when(item.status == "in_progress", |item| {
                        item.font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(item.status == "completed", |item| item.line_through())
                    .child(item.description),
            )
    }))
    .children(tool_render::failure(theme, &part.status))
}

pub(in crate::routes::session) fn is_snapshot(part: &ToolPart) -> bool {
    part.status == ToolStatus::Completed && parse(part).is_some()
}
