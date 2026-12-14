use std::{
    f32::consts::TAU,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Div, HighlightStyle, Hsla, PathBuilder, Pixels, RenderOnce, SharedString,
    StyledText, Window, canvas, div, point, prelude::*, px,
};
use morpheus::types::{Message, MessageRole, Part, ToolPart, ToolStatus, now_ms};
use serde_json::Value;

#[path = "generic_cache.rs"]
mod generic_cache;
pub(super) use generic_cache::Cache;
#[path = "tool_details.rs"]
mod tool_details;
use tool_details::{Body, Kind, Output};

use super::right_panel::todo;
use crate::{theme::Theme, util::markdown};

pub(super) const BASH: &str = "bash_run";
pub(super) const TODO: &str = "plan_todo_write";
pub(super) const SUBAGENT: &str = "subagent_call";
const MAX_OUTPUT: usize = 32 * 1024;
const OUTPUT_HEIGHT: Pixels = px(178.);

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
        .rev()
        .flat_map(|message| message.parts.iter_mut().rev())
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

pub(super) fn is_bash(tool: &str) -> bool {
    matches!(tool, BASH | "bash")
}

pub(super) fn append_output(part: &mut ToolPart, output: &str) {
    if Kind::of(&part.tool).is_search() {
        let count = u32::try_from(output.lines().count()).unwrap_or(u32::MAX);
        part.cached_line_count = Some(
            part.cached_line_count
                .unwrap_or_default()
                .saturating_add(count),
        );
    }
    let buffer = part.output.get_or_insert_with(String::new);
    buffer.push_str(output);
    trim_output(buffer);
}

pub(super) fn streams_output(tool: &str) -> bool {
    is_bash(tool) || Kind::of(tool).is_search()
}

pub(super) fn trim_output(output: &mut String) {
    if output.len() > MAX_OUTPUT {
        let start = output.ceil_char_boundary(output.len() - MAX_OUTPUT);
        let cut = output[start..]
            .find('\n')
            .filter(|end| start + end + 1 < output.len())
            .map_or(start, |end| start + end + 1);
        output.drain(..cut);
    }
}

pub(super) fn render(
    theme: &Theme,
    part: &ToolPart,
    message_id: &str,
    index: usize,
    cache: &mut Cache,
    waiting: Option<(&ToolPart, &'static str)>,
) -> AnyElement {
    let status = card_status(theme, part, waiting);
    match part.tool.as_str() {
        tool if is_bash(tool) => {
            bash_card(theme, "Bash", part, OUTPUT_HEIGHT, status).into_any_element()
        }
        TODO => todo::render_call(theme, part, status).into_any_element(),
        _ => details(theme, part, message_id, index, cache, status).into_any_element(),
    }
}

fn details(
    theme: &Theme,
    part: &ToolPart,
    message_id: &str,
    index: usize,
    cache: &mut Cache,
    status: Div,
) -> Div {
    let kind = Kind::of(&part.tool);
    let subject = kind.subject(&part.input);
    let (input, output) = cache.text(message_id, index, part);
    let output = output.map(|output| output.display).unwrap_or_default();
    let show_input = kind != Kind::Question || output.body.is_none();
    let progress = part
        .cached_line_count
        .filter(|_| part.status != ToolStatus::Completed);
    let preview =
        (kind == Kind::Write && part.status == ToolStatus::Completed && output.warning.is_none())
            .then(|| tool_details::write_content(&part.input))
            .flatten()
            .filter(|text| !text.is_empty());
    let has_subject = subject.is_some();
    card(theme, kind.label(&part.tool).to_owned(), status)
        .children(
            subject
                .filter(|_| show_input)
                .map(|text| div().text_color(theme.text).child(text)),
        )
        .when(
            show_input && !has_subject && part.input != Value::Null,
            |card| card.child(literal_block(theme, "tool-input", input, OUTPUT_HEIGHT)),
        )
        .children(progress.map(|count| {
            let label = if count == 1 { "match" } else { "matches" };
            div()
                .text_color(theme.muted)
                .child(format!("{count} {label}"))
        }))
        .children(
            preview
                .map(|text| literal_block(theme, "write-preview", text.to_owned(), OUTPUT_HEIGHT)),
        )
        .children(result_panel(theme, output))
        .children(diagnostics(theme, part))
        .children(failure(theme, &part.status))
}

pub(super) fn agent_output(theme: &Theme, tool: &str, shell: bool, text: &str) -> Option<Div> {
    if shell {
        let text = morpheus::bash::strip_ansi(text.as_bytes());
        (!text.trim().is_empty()).then(|| literal_block(theme, "tool-output", text, OUTPUT_HEIGHT))
    } else {
        result_panel(theme, Kind::of(tool).output(SharedString::new(text)))
    }
}

fn result_panel(theme: &Theme, output: Output) -> Option<Div> {
    if output.body.is_none()
        && output.summary.is_none()
        && output.warning.is_none()
        && output.extra.is_none()
    {
        return None;
    }
    Some(
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .children(
                output
                    .summary
                    .map(|summary| div().text_color(theme.muted).child(summary)),
            )
            .children(output.body.map(|body| render_body(theme, body)))
            .children(
                output
                    .warning
                    .map(|warning| div().text_color(theme.warning).child(warning)),
            )
            .children(
                output
                    .extra
                    .map(|extra| markdown_block(theme, "tool-extra", &extra)),
            ),
    )
}

fn render_body(theme: &Theme, body: Body) -> Div {
    match body {
        Body::Literal(text) => literal_block(theme, "tool-output", text, OUTPUT_HEIGHT),
        Body::Markdown(text) => markdown_block(theme, "tool-output", &text),
        Body::Diff(text) => diff_block(theme, text),
    }
}

fn diagnostics(theme: &Theme, part: &ToolPart) -> Option<Div> {
    let notes = part.lsp_notes.as_ref()?;
    Some(
        div()
            .children(notes.errors.iter().map(|note| {
                div()
                    .text_color(theme.error)
                    .child(format!("{}:{}  {}", note.path, note.line, note.message))
            }))
            .children(notes.warnings.iter().map(|note| {
                div()
                    .text_color(theme.warning)
                    .child(format!("{}:{}  {}", note.path, note.line, note.message))
            })),
    )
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
    status: Div,
) -> Div {
    let command = part.input["command"].as_str().unwrap_or_default();
    card(theme, label, status)
        .when(!command.is_empty(), |card| {
            card.child(literal_block(
                theme,
                "bash-command",
                command.to_owned(),
                OUTPUT_HEIGHT,
            ))
        })
        .children(
            bash_output(part)
                .map(|output| literal_block(theme, "bash-output", output, output_height)),
        )
        .children(failure(theme, &part.status))
}

pub(super) fn card_status(
    theme: &Theme,
    part: &ToolPart,
    waiting: Option<(&ToolPart, &'static str)>,
) -> Div {
    if let Some((_, label)) = waiting.filter(|(waiting, _)| std::ptr::eq(*waiting, part)) {
        indicator(label, theme.warning, false)
    } else {
        status(theme, &part.status)
    }
}

pub(super) fn status(theme: &Theme, status: &ToolStatus) -> Div {
    match status {
        ToolStatus::Running => indicator("Running", theme.info, true),
        ToolStatus::Completed => indicator("Completed", theme.success, false),
        ToolStatus::Failed(_) => indicator("Failed", theme.error, false),
    }
}

pub(super) fn indicator(label: impl Into<SharedString>, color: Hsla, running: bool) -> Div {
    let label: SharedString = label.into();
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(6.))
        .text_color(color)
        .children(running.then_some(Spinner { color }))
        .child(label)
}

#[derive(IntoElement)]
struct Spinner {
    color: Hsla,
}

struct SpinnerClock {
    start: Instant,
    redraw_pending: bool,
}

impl RenderOnce for Spinner {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let clock = window.use_keyed_state("tool-spinner", cx, |_, _| SpinnerClock {
            start: Instant::now(),
            redraw_pending: false,
        });
        let color = self.color;
        canvas(
            move |bounds, window, cx| {
                let visible = window.content_mask().bounds.intersects(&bounds);
                if visible && !clock.read(cx).redraw_pending {
                    // Each tick rebuilds the parent view. Keep the cadence low
                    // and leave clipped cards idle until they scroll into view.
                    clock.update(cx, |clock, cx| {
                        clock.redraw_pending = true;
                        cx.spawn(async move |clock, cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(60))
                                .await;
                            let _ = clock.update(cx, |clock, cx| {
                                clock.redraw_pending = false;
                                cx.notify();
                            });
                        })
                        .detach();
                    });
                }
                clock.read(cx).start.elapsed().as_secs_f32()
            },
            move |bounds, elapsed, window, _| {
                let center = bounds.center();
                let radius = px(5.);
                let phase = (elapsed / 0.85).fract() * TAU;
                let position =
                    |angle: f32| center + point(radius * angle.cos(), radius * angle.sin());
                let mut arc = PathBuilder::stroke(px(1.5));
                arc.move_to(position(phase));
                arc.arc_to(
                    point(radius, radius),
                    px(0.),
                    true,
                    true,
                    position(phase + TAU * 0.75),
                );
                if let Ok(arc) = arc.build() {
                    window.paint_path(arc, color);
                }
            },
        )
        .size(px(13.))
        .flex_shrink_0()
    }
}

pub(super) fn failure(theme: &Theme, status: &ToolStatus) -> Option<Div> {
    let ToolStatus::Failed(error) = status else {
        return None;
    };
    result_panel(
        theme,
        Kind::Generic.output(SharedString::new(error.as_str())),
    )
    .map(|panel| panel.text_color(theme.error))
}

pub(super) fn card(theme: &Theme, label: impl IntoElement, status: Div) -> Div {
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
                .child(status.text_size(px(12.))),
        )
}

fn literal_block(
    theme: &Theme,
    id: &'static str,
    text: impl Into<SharedString>,
    height: Pixels,
) -> Div {
    code_panel(theme, id, height, StyledText::new(text))
}

pub(super) fn diff_block(theme: &Theme, text: SharedString) -> Div {
    let mut offset = 0;
    let highlights: Vec<_> = text
        .split_inclusive('\n')
        .filter_map(|line| {
            let start = offset;
            offset += line.len();
            let color =
                if line.starts_with("@@") || line.starts_with("--- ") || line.starts_with("+++ ") {
                    theme.muted
                } else if line.starts_with('+') {
                    theme.success
                } else if line.starts_with('-') {
                    theme.error
                } else {
                    return None;
                };
            Some((
                start..start + line.trim_end_matches('\n').len(),
                HighlightStyle {
                    color: Some(color),
                    ..Default::default()
                },
            ))
        })
        .collect();
    code_panel(
        theme,
        "tool-diff",
        OUTPUT_HEIGHT,
        StyledText::new(text).with_highlights(highlights),
    )
}

fn code_panel(theme: &Theme, id: &'static str, height: Pixels, text: StyledText) -> Div {
    div().child(
        body_panel(theme, id, height)
            .overflow_x_scroll()
            .font_family(markdown::CODE_FONT)
            .whitespace_nowrap()
            .text_color(theme.markdown.code_block)
            .child(text),
    )
}

fn markdown_block(theme: &Theme, id: &'static str, text: &str) -> Div {
    div().child(body_panel(theme, id, OUTPUT_HEIGHT).child(markdown::render(theme, text)))
}

fn body_panel(theme: &Theme, id: &'static str, height: Pixels) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .min_w_0()
        .max_h(height)
        .overflow_y_scroll()
        .p(px(7.))
        .rounded(px(5.))
        .bg(theme.canvas)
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
    fn search_progress_outlives_the_bounded_output_and_stays_with_its_call() {
        let mut messages = Vec::new();
        for id in ["first", "second"] {
            record(
                &mut messages,
                "find_grep".into(),
                Value::Null,
                Some(id.into()),
            );
        }
        let first = running(&mut messages, Some("first"), Some("find_grep")).unwrap();
        let long_match = format!("{}\n", "é".repeat(MAX_OUTPUT));
        append_output(first, &long_match);
        append_output(first, "last match\n");
        assert_eq!(first.cached_line_count, Some(2));
        let output = first.output.as_deref().unwrap();
        assert!(output.ends_with("last match\n"));
        assert!(output.len() <= MAX_OUTPUT);
        assert!(
            running(&mut messages, Some("second"), None)
                .unwrap()
                .output
                .is_none()
        );
    }
}
