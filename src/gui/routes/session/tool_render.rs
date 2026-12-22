use std::time::Duration;

use gpui::{
    AnyElement, App, Bounds, DispatchPhase, Div, DivFrameState, Element, ElementId,
    GlobalElementId, HighlightStyle, Hitbox, Hsla, InspectorElementId, LayoutId, Pixels,
    ScrollEvent, ScrollHandle, SharedString, Stateful, TimedTransformation, Transformation, Window,
    div, point, prelude::*, px, svg,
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
use crate::{
    theme::Theme,
    util::{markdown, selectable::Text},
};

#[cfg(test)]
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

pub(super) fn is_bash(tool: &str) -> bool {
    Kind::of(tool) == Kind::Bash
}

pub(super) fn bash_command(part: &ToolPart) -> Option<String> {
    tool_details::command(&part.input)
}

pub(super) fn humanize_json(text: &str) -> Option<String> {
    tool_details::humanize_json(text)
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
    let output = cache.text(message_id, index, part);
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
    card(
        theme,
        Text::new(theme, "tool-name", kind.label(&part.tool).to_owned()),
        status,
    )
    .children(subject.filter(|_| show_input).map(|text| {
        div()
            .text_color(theme.text)
            .child(Text::new(theme, "tool-subject", text))
    }))
    .children(
        (show_input && !has_subject)
            .then(|| input_block(theme, "tool-input", &part.input))
            .flatten(),
    )
    .children(progress.map(|count| {
        let label = if count == 1 { "match" } else { "matches" };
        div().text_color(theme.muted).child(Text::new(
            theme,
            "tool-progress",
            format!("{count} {label}"),
        ))
    }))
    .children(
        preview.map(|text| literal_block(theme, "write-preview", text.to_owned(), OUTPUT_HEIGHT)),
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
            .children(output.summary.map(|summary| {
                div()
                    .text_color(theme.muted)
                    .child(Text::new(theme, "tool-summary", summary))
            }))
            .children(output.body.map(|body| render_body(theme, body)))
            .children(output.warning.map(|warning| {
                div()
                    .text_color(theme.warning)
                    .child(Text::new(theme, "tool-warning", warning))
            }))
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
            .children(notes.errors.iter().enumerate().map(|(index, note)| {
                div().text_color(theme.error).child(Text::new(
                    theme,
                    ("tool-error-note", index),
                    format!("{}:{}  {}", note.path, note.line, note.message),
                ))
            }))
            .children(notes.warnings.iter().enumerate().map(|(index, note)| {
                div().text_color(theme.warning).child(Text::new(
                    theme,
                    ("tool-warning-note", index),
                    format!("{}:{}  {}", note.path, note.line, note.message),
                ))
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
    let command = bash_command(part).unwrap_or_default();
    card(theme, Text::new(theme, "tool-name", label), status)
        .when(!command.is_empty(), |card| {
            card.child(literal_block(
                theme,
                "bash-command",
                command,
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
        .children(running.then(|| {
            svg()
                .path("tool-spinner.svg")
                .size(px(13.))
                .text_color(color)
                .flex_shrink_0()
                .with_timed_transformation(
                    TimedTransformation::rotation(
                        Duration::from_millis(850),
                        Transformation::default(),
                    )
                    .with_max_fps(1000. / 60.),
                )
        }))
        .child(label)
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
    code_panel(theme, id, height, Text::new(theme, "tool-code", text))
}

fn input_block(theme: &Theme, id: &'static str, input: &Value) -> Option<Div> {
    let fields = tool_details::input_fields(input);
    if fields.is_empty() {
        return None;
    }
    let theme = *theme;
    let rows = fields.into_iter().enumerate().map(move |(index, (key, value))| {
        div()
            .flex()
            .items_start()
            .gap(px(8.))
            .when(!key.is_empty(), |row| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .text_color(theme.muted)
                        .child(Text::new(&theme, ("tool-input-key", index), key)),
                )
            })
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .text_color(theme.text)
                    .child(Text::new(&theme, ("tool-input-value", index), value)),
            )
    });
    Some(
        div().child(BodyPanel::new(id, theme, OUTPUT_HEIGHT, move |panel| {
            panel.flex().flex_col().gap(px(4.)).children(rows)
        })),
    )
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
        Text::new(theme, "tool-code", text).highlights(highlights),
    )
}

fn code_panel(theme: &Theme, id: &'static str, height: Pixels, text: Text) -> Div {
    let theme = *theme;
    div().child(BodyPanel::new(id, theme, height, move |panel| {
        panel
            .overflow_x_scroll()
            .font_family(markdown::CODE_FONT)
            .whitespace_nowrap()
            .text_color(theme.markdown.code_block)
            .child(text)
    }))
}

fn markdown_block(theme: &Theme, id: &'static str, text: &str) -> Div {
    let body = markdown::render(theme, text);
    div().child(BodyPanel::new(id, *theme, OUTPUT_HEIGHT, move |panel| {
        panel.child(body)
    }))
}

/// A tool body that scrolls on its own and stops a wheel event while it can
/// still scroll.
///
/// The chat's row list scrolls on every wheel event that reaches it, and a
/// plain scrollable div does not stop the event. Without this element, a wheel
/// inside a tool card also moved the chat. It lets the event through at its
/// edges, so the chat scrolls on once the body cannot.
struct BodyPanel<F> {
    id: ElementId,
    theme: Theme,
    height: Pixels,
    build: Option<F>,
}

impl<F> BodyPanel<F>
where
    F: FnOnce(Stateful<Div>) -> Stateful<Div> + 'static,
{
    fn new(id: impl Into<ElementId>, theme: Theme, height: Pixels, build: F) -> Self {
        Self {
            id: id.into(),
            theme,
            height,
            build: Some(build),
        }
    }
}

struct BodyFrame {
    inner: Stateful<Div>,
    frame: DivFrameState,
    scroll: ScrollHandle,
}

impl<F> Element for BodyPanel<F>
where
    F: FnOnce(Stateful<Div>) -> Stateful<Div> + 'static,
{
    type RequestLayoutState = BodyFrame;
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let global_id = global_id.expect("a body panel needs an element id");
        let scroll = window.with_element_state(global_id, |state: Option<ScrollHandle>, _| {
            let scroll = state.unwrap_or_default();
            (scroll.clone(), scroll)
        });
        let build = self.build.take().expect("a body panel is built once");
        let mut inner = build(
            div()
                .id(self.id.clone())
                .min_w_0()
                .max_h(self.height)
                .overflow_y_scroll()
                .p(px(7.))
                .rounded(px(5.))
                .bg(self.theme.canvas),
        )
        .track_scroll(&scroll);
        let (layout_id, frame) = inner.request_layout(Some(global_id), inspector_id, window, cx);
        (
            layout_id,
            BodyFrame {
                inner,
                frame,
                scroll,
            },
        )
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Hitbox> {
        state.inner.prepaint(
            global_id,
            inspector_id,
            bounds,
            &mut state.frame,
            window,
            cx,
        )
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        hitbox: &mut Option<Hitbox>,
        window: &mut Window,
        cx: &mut App,
    ) {
        state.inner.paint(
            global_id,
            inspector_id,
            bounds,
            &mut state.frame,
            hitbox,
            window,
            cx,
        );
        // Registered after the body's own scroll listener so it runs first in
        // the bubble phase and can stop the event before the chat's list.
        let Some(hitbox) = hitbox.clone() else {
            return;
        };
        let scroll = state.scroll.clone();
        let view = window.current_view();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || !hitbox.should_handle_scroll(window) {
                return;
            }
            let delta = event.delta.pixel_delta(window.line_height());
            let offset = scroll.offset();
            let max = scroll.max_offset();
            let next = point(
                (offset.x + delta.x).clamp(-max.x, px(0.)),
                (offset.y + delta.y).clamp(-max.y, px(0.)),
            );
            if next != offset {
                scroll.set_offset(next);
                cx.notify(view);
                cx.stop_propagation();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::tool_index::ToolIndex;
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a graphical display"]
    fn selects_text_across_chat_messages_and_tool_cards() {
        use std::{cell::RefCell, panic, rc::Rc};

        use gpui::{
            AnyWindowHandle, Bounds, InputEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
            MouseUpEvent, Window, WindowBounds, WindowOptions, point, size,
        };
        use gpui_base::{TextSelection, TextSelectionLayer};
        use serde_json::json;

        struct Fixture;

        impl Render for Fixture {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let theme = crate::theme::morpheus();
                let bash = ToolPart {
                    tool: BASH.into(),
                    input: json!({"command": "printf café"}),
                    output: Some("\x1b[32mcafé\x1b[0m".into()),
                    status: ToolStatus::Completed,
                    tool_call_id: None,
                    is_start: false,
                    is_streaming: false,
                    cached_line_count: None,
                    lsp_notes: None,
                };

                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .p(px(20.))
                    .child(TextSelectionLayer)
                    .child(Text::new(&theme, "first", "Initial message"))
                    .child(bash_card(
                        &theme,
                        "Bash",
                        &bash,
                        OUTPUT_HEIGHT,
                        status(&theme, &bash.status),
                    ))
                    .child(diff_block(&theme, "-old\n+new".into()))
                    .child(markdown::render(
                        &theme,
                        "[A link](https://example.com)\n\n```sh\necho end\n```",
                    ))
                    .child(super::super::transcript::sent(
                        &theme,
                        "Sent message".into(),
                        &[],
                    ))
            }
        }

        let outcome = Rc::new(RefCell::new(None));
        let graphical_outcome = outcome.clone();
        gpui_platform::application().run(move |cx| {
            let window = cx.open_window(
                WindowOptions {
                    focus: false,
                    show: false,
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(800.), px(600.)),
                    ))),
                    ..Default::default()
                },
                |_, cx| cx.new(|_| Fixture),
            );
            cx.spawn(async move |cx| {
                let window = window.await;
                *graphical_outcome.borrow_mut() = Some(panic::catch_unwind(
                    panic::AssertUnwindSafe(|| {
                        AnyWindowHandle::from(window.unwrap()).update(cx, |_, window, cx| {
                            window.draw(cx).clear(cx);
                            let start = point(px(20.), px(30.));
                            let end = point(px(790.), px(570.));
                            for event in [
                                MouseDownEvent {
                                    button: MouseButton::Left,
                                    position: start,
                                    click_count: 1,
                                    ..Default::default()
                                }.to_platform_input(),
                                MouseMoveEvent {
                                    position: end,
                                    pressed_button: Some(MouseButton::Left),
                                    ..Default::default()
                                }.to_platform_input(),
                                MouseUpEvent {
                                    button: MouseButton::Left,
                                    position: end,
                                    click_count: 1,
                                    ..Default::default()
                                }.to_platform_input(),
                            ] {
                                window.dispatch_event(event, cx);
                            }
                            window.draw(cx).clear(cx);
                            assert_eq!(
                                TextSelection::selected_text(window, cx),
                                "Initial message\nBash\nprintf café\ncafé\n-old\n+new\nA link\necho end\nSent message",
                            );
                        }).unwrap();
                    }),
                ));
                cx.update(|cx| cx.quit());
            }).detach();
        });
        if let Err(error) = outcome
            .borrow_mut()
            .take()
            .expect("graphical test did not run")
        {
            panic::resume_unwind(error);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a graphical display"]
    fn wheel_inside_a_tool_panel_scrolls_the_panel_before_the_chat() {
        use std::{cell::RefCell, panic, rc::Rc};

        use gpui::{
            AnyWindowHandle, Bounds, InputEvent, ScrollDelta, ScrollEvent, ScrollHandle,
            WindowBounds, WindowOptions, point, size,
        };

        struct Fixture {
            outer: ScrollHandle,
        }

        impl Render for Fixture {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let theme = crate::theme::morpheus();
                div()
                    .size_full()
                    .id("chat")
                    .overflow_y_scroll()
                    .track_scroll(&self.outer)
                    .child(div().w_full().h(px(100.)))
                    .child(BodyPanel::new(
                        "test-panel",
                        theme,
                        px(200.),
                        move |panel| {
                            panel.child(Text::new(&theme, "panel-body", "line\n".repeat(200)))
                        },
                    ))
                    .child(div().w_full().h(px(500.)))
            }
        }

        let outcome = Rc::new(RefCell::new(None));
        let graphical_outcome = outcome.clone();
        gpui_platform::application().run(move |cx| {
            let window = cx.open_window(
                WindowOptions {
                    focus: false,
                    show: false,
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(800.), px(600.)),
                    ))),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|_| Fixture {
                        outer: ScrollHandle::new(),
                    })
                },
            );
            cx.spawn(async move |cx| {
                let window = window.await.unwrap();
                *graphical_outcome.borrow_mut() =
                    Some(panic::catch_unwind(panic::AssertUnwindSafe(|| {
                        AnyWindowHandle::from(window)
                            .update(cx, |view, window, cx| {
                                let fixture = view.downcast::<Fixture>().ok().unwrap();
                                let wheel = |delta, window: &mut Window, cx: &mut App| {
                                    window.dispatch_event(
                                        ScrollEvent {
                                            position: point(px(400.), px(50.)),
                                            delta: ScrollDelta::Pixels(point(px(0.), delta)),
                                            ..Default::default()
                                        }
                                        .to_platform_input(),
                                        cx,
                                    );
                                    window.draw(cx).clear(cx);
                                };
                                window.draw(cx).clear(cx);
                                for _ in 0..40 {
                                    wheel(-px(180.), window, cx);
                                }
                                let bottom = fixture.read(cx).outer.offset().y;
                                assert!(
                                    bottom < px(0.),
                                    "the chat must scroll on once the panel is at its bottom: {bottom}"
                                );

                                // The panel is at its bottom edge. Wheeling up must
                                // move the panel, not the chat behind it.
                                wheel(px(180.), window, cx);
                                assert_eq!(fixture.read(cx).outer.offset().y, bottom);

                                for _ in 0..40 {
                                    wheel(px(180.), window, cx);
                                }
                                assert!(
                                    fixture.read(cx).outer.offset().y > bottom,
                                    "the chat must scroll up once the panel is at its top"
                                );
                            })
                            .unwrap();
                    })));
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        if let Err(error) = outcome
            .borrow_mut()
            .take()
            .expect("graphical test did not run")
        {
            panic::resume_unwind(error);
        }
    }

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
        let mut index = ToolIndex::new(&messages);
        assert!(
            index
                .find_running(&messages, Some("plan"), Some(BASH))
                .is_none()
        );
        assert!(
            index
                .find_running(&messages, Some("missing"), None)
                .is_none()
        );
        let location = index.find_running(&messages, Some("plan"), None).unwrap();
        let plan = location.get_mut(&mut messages);
        assert_eq!(plan.tool, TODO);
        plan.status = ToolStatus::Completed;
        index.complete(location, plan);
        assert!(index.find_running(&messages, Some("plan"), None).is_none());
        assert_eq!(
            index
                .find_running(&messages, None, None)
                .unwrap()
                .get(&messages)
                .tool,
            BASH
        );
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
        let index = ToolIndex::new(&messages);
        let first = index
            .find_running(&messages, Some("first"), Some("find_grep"))
            .unwrap()
            .get_mut(&mut messages);
        let long_match = format!("{}\n", "é".repeat(MAX_OUTPUT));
        append_output(first, &long_match);
        append_output(first, "last match\n");
        assert_eq!(first.cached_line_count, Some(2));
        let output = first.output.as_deref().unwrap();
        assert!(output.ends_with("last match\n"));
        assert!(output.len() <= MAX_OUTPUT);
        assert!(
            index
                .find_running(&messages, Some("second"), None)
                .unwrap()
                .get(&messages)
                .output
                .is_none()
        );
    }
}
