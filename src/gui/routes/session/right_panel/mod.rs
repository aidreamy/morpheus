//! Dock for the active session's tasks, commands and subagent activity.

mod subagent;
pub(super) mod todo;

pub(super) use subagent::Subagents;

use gpui::{App, Div, Pixels, SharedString, Window, div, prelude::*, px};
use morpheus::types::{Message, Part, ToolPart, ToolStatus};

use super::tool_render;
use crate::{
    theme::Theme,
    ui::panel::{self, Side},
};

pub(super) fn fits(window: &Window) -> bool {
    window.viewport_size().width >= px(800.)
}

fn tools(messages: &[Message]) -> impl Iterator<Item = (&String, &ToolPart)> {
    messages.iter().rev().flat_map(|message| {
        message.parts.iter().rev().filter_map(|part| match part {
            Part::Tool(part) => Some((&message.id, part)),
            _ => None,
        })
    })
}

fn latest_todo(messages: &[Message]) -> Option<&ToolPart> {
    tools(messages).find_map(|(_, part)| {
        (part.tool == tool_render::TODO
            && part.status == ToolStatus::Completed
            && part.output.is_some())
        .then_some(part)
    })
}

pub(super) fn has_content(messages: &[Message], subagents: &Subagents) -> bool {
    subagents.has_entries()
        || tools(messages).any(|(_, part)| part.tool == tool_render::BASH)
        || latest_todo(messages).is_some_and(todo::has_items)
}

pub(super) fn render(
    theme: &Theme,
    width: Pixels,
    messages: &[Message],
    subagents: &Subagents,
    resize: impl Fn(&Pixels, &mut Window, &mut App) + 'static,
) -> Div {
    let latest_bash = tools(messages).find(|(_, part)| part.tool == tool_render::BASH);

    div()
        .relative()
        .flex()
        .flex_col()
        .w(width)
        .min_h_0()
        .flex_shrink_0()
        .bg(theme.panel)
        .child(
            div()
                .id("right-panel-activity")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .p(px(12.))
                        .text_color(theme.text)
                        .children(
                            latest_todo(messages).and_then(|part| todo::render_latest(theme, part)),
                        )
                        .children(latest_bash.map(|(id, part)| {
                            div()
                                .id(SharedString::from(id.clone()))
                                .child(tool_render::bash(theme, part))
                        }))
                        .children(subagents.render(theme)),
                ),
        )
        .child(panel::divider(theme, Side::Right, resize))
}
