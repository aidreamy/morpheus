use gpui::{AnyElement, Div, IntoElement, Pixels, SharedString, div, prelude::*, px};
use morpheus::types::{Message, MessageRole, Part, ToolPart, ToolStatus, now_ms};
use serde_json::Value;

use super::right_panel::todo;
use crate::theme::Theme;

pub(super) const BASH: &str = "bash_run";
pub(super) const TODO: &str = "plan_todo_write";
pub(super) const SUBAGENT: &str = "subagent_call";
pub(super) const MAX_OUTPUT: usize = 32 * 1024;

pub(super) fn record(
    messages: &mut Vec<Message>,
    tool: String,
    input: Value,
    call_ref: Option<String>,
) {
    messages.push(Message {
        id: format!("tool-gui-{}", messages.len()),
        role: MessageRole::Assistant,
        parts: vec![Part::Tool(ToolPart {
            tool,
            input,
            output: None,
            status: ToolStatus::Running,
            tool_call_id: call_ref,
            is_start: true,
            is_streaming: false,
            cached_line_count: None,
            lsp_notes: None,
        })],
        created_at: now_ms(),
        agent: None,
        model: None,
    });
}

pub(super) fn running<'a>(
    messages: &'a mut [Message],
    call_ref: Option<&str>,
    tool: Option<&str>,
) -> Option<&'a mut ToolPart> {
    messages
        .iter_mut()
        .flat_map(|message| &mut message.parts)
        .find_map(|part| match part {
            Part::Tool(part)
                if part.status == ToolStatus::Running
                    && call_ref.is_none_or(|id| part.tool_call_id.as_deref() == Some(id))
                    && tool.is_none_or(|tool| part.tool == tool) =>
            {
                Some(part)
            }
            _ => None,
        })
}

pub(super) fn trim_output(output: &mut String) {
    if output.len() > MAX_OUTPUT {
        let start = output.ceil_char_boundary(output.len() - MAX_OUTPUT);
        let cut = output[start..]
            .find('\n')
            .map_or(start, |end| start + end + 1);
        // Replace rather than drain so histories release the original large allocation.
        *output = output[cut..].to_owned();
    }
}

pub(super) fn render(theme: &Theme, part: &ToolPart, key: &str) -> Option<AnyElement> {
    match part.tool.as_str() {
        BASH => Some(bash(theme, part).into_any_element()),
        TODO => Some(todo::render_call(theme, part).into_any_element()),
        _ => Some(generic(theme, part, key).into_any_element()),
    }
}

fn generic(theme: &Theme, part: &ToolPart, key: &str) -> Div {
    let (label, input, output) = generic_details(part);
    card(theme, label, status_text(&part.status))
        .child(
            div()
                .id(SharedString::from(format!("generic-tool-input-{key}")))
                .max_h(px(100.))
                .overflow_y_scroll()
                .text_color(theme.muted)
                .child(input),
        )
        .children(output.map(|output| {
            div()
                .id(SharedString::from(format!("generic-tool-output-{key}")))
                .max_h(px(178.))
                .overflow_y_scroll()
                .p(px(7.))
                .rounded(px(5.))
                .bg(theme.canvas)
                .text_color(theme.markdown.code_block)
                .child(output.clone())
        }))
        .children(failure(theme, &part.status))
}

fn generic_details(part: &ToolPart) -> (String, String, Option<String>) {
    let mut input = part.input.to_string();
    trim_output(&mut input);
    let output = part.output.as_ref().map(|output| {
        let mut output = output.clone();
        trim_output(&mut output);
        output
    });
    (part.tool.replace('_', " "), input, output)
}

pub(super) fn bash(theme: &Theme, part: &ToolPart) -> Div {
    bash_card(theme, "Bash", part, px(178.))
}

pub(super) fn bash_output(part: &ToolPart) -> Option<String> {
    part.output
        .as_ref()
        .map(|output| morpheus::bash::strip_ansi(output.as_bytes()))
        .filter(|output| !output.trim().is_empty())
}

pub(super) fn bash_card(
    theme: &Theme,
    label: &'static str,
    part: &ToolPart,
    output_height: Pixels,
) -> Div {
    let command = part.input["command"].as_str().unwrap_or_default();
    card(theme, label, status_text(&part.status))
        .when(!command.is_empty(), |card| {
            card.child(div().text_color(theme.text).child(format!("$ {command}")))
        })
        .children(bash_output(part).map(|output| output_block(theme, output, output_height)))
        .children(failure(theme, &part.status))
}

pub(super) fn status_text(status: &ToolStatus) -> &'static str {
    match status {
        ToolStatus::Running => "Running",
        ToolStatus::Completed => "Completed",
        ToolStatus::Failed(_) => "Failed",
    }
}

pub(super) fn failure(theme: &Theme, status: &ToolStatus) -> Option<Div> {
    let ToolStatus::Failed(error) = status else {
        return None;
    };
    let mut error = error.clone();
    trim_output(&mut error);
    Some(div().text_color(theme.error).child(error))
}

pub(super) fn card(theme: &Theme, label: impl IntoElement, status: &'static str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .min_w_0()
        .p(px(10.))
        .rounded(px(8.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.surface)
        .text_size(px(13.))
        .line_height(px(18.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child(label),
                )
                .when(!status.is_empty(), |header| {
                    header.child(div().text_color(theme.muted).child(status))
                }),
        )
}

fn output_block(theme: &Theme, output: String, height: Pixels) -> impl IntoElement {
    div()
        .id("bash-output")
        .min_w_0()
        .max_h(height)
        .overflow_y_scroll()
        .p(px(7.))
        .rounded(px(5.))
        .bg(theme.canvas)
        .text_color(theme.markdown.code_block)
        .child(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_events_only_update_their_own_call() {
        let mut messages = Vec::new();
        record(
            &mut messages,
            BASH.into(),
            Value::Null,
            Some("shell".into()),
        );
        record(&mut messages, TODO.into(), Value::Null, Some("plan".into()));
        assert!(running(&mut messages, Some("plan"), Some(BASH)).is_none());
        assert!(running(&mut messages, Some("missing"), None).is_none());
        let plan = running(&mut messages, Some("plan"), None).unwrap();
        assert_eq!(plan.tool, TODO);
        plan.status = ToolStatus::Completed;
        assert!(running(&mut messages, Some("plan"), None).is_none());
        assert_eq!(running(&mut messages, None, None).unwrap().tool, BASH);
    }

    #[test]
    fn unrecognized_tools_are_renderable_instead_of_disappearing() {
        let part = ToolPart {
            tool: "mcp_search".into(),
            input: serde_json::json!({"query": "needle"}),
            output: Some("found".into()),
            status: ToolStatus::Completed,
            tool_call_id: None,
            is_start: true,
            is_streaming: false,
            cached_line_count: None,
            lsp_notes: None,
        };
        assert_eq!(
            generic_details(&part),
            (
                "mcp search".into(),
                r#"{"query":"needle"}"#.into(),
                Some("found".into())
            )
        );
    }

    #[test]
    fn generic_tool_details_bound_large_input_and_output() {
        let part = ToolPart {
            tool: "mcp_search".into(),
            input: serde_json::json!({"query": "x".repeat(MAX_OUTPUT * 2)}),
            output: Some("é".repeat(MAX_OUTPUT)),
            status: ToolStatus::Completed,
            tool_call_id: Some("search".into()),
            is_start: true,
            is_streaming: false,
            cached_line_count: None,
            lsp_notes: None,
        };
        let (_, input, output) = generic_details(&part);
        assert!(input.len() <= MAX_OUTPUT);
        assert!(output.unwrap().len() <= MAX_OUTPUT);
    }
}
