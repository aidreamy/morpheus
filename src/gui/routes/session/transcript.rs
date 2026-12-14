use std::{collections::HashMap, sync::Arc};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui::{
    Div, FontWeight, Image, ImageFormat, MouseButton, ObjectFit, PathBuilder, Pixels, ScrollHandle,
    SharedString, Stateful, StyledImage as _, canvas, div, img, point, prelude::*, px, relative,
};
use morpheus::types::{Message, MessageRole, Part, ToolPart};

use super::{CONTENT_PADDING, CONTENT_WIDTH, tool_render, turn_activity::TailLogo};
use crate::{left_panel::tooltip, theme::Theme, util::markdown};

const ENTRY_GAP: Pixels = px(20.);

pub(super) struct Cache {
    tools: tool_render::Cache,
    images: HashMap<String, Vec<Arc<Image>>>,
}

impl Cache {
    pub(super) fn new() -> Self {
        Self {
            tools: tool_render::Cache::new(),
            images: HashMap::new(),
        }
    }
}

pub(super) fn render(
    theme: &Theme,
    messages: &[Message],
    scroll: &ScrollHandle,
    cache: &mut Cache,
    #[cfg(feature = "speak")] speech: &super::speech::Speech,
    chat: &gpui::WeakEntity<super::Chat>,
    history_actions: bool,
    waiting: Option<(&ToolPart, &'static str)>,
    streaming_message_id: Option<&str>,
) -> Stateful<Div> {
    frame(
        theme,
        scroll,
        messages.iter().filter_map(|entry| {
            let body = message(
                theme,
                entry,
                chat,
                cache,
                history_actions,
                waiting,
                streaming_message_id == Some(entry.id.as_str()),
            )?;
            #[cfg(feature = "speak")]
            let body = body.children(super::speech::control(theme, speech, &entry.id, chat));
            Some(body)
        }),
    )
}

pub(super) fn frame(
    theme: &Theme,
    scroll: &ScrollHandle,
    entries: impl IntoIterator<Item = impl gpui::IntoElement>,
) -> Stateful<Div> {
    // GPUI follows the new bottom only when the reader was already at the end.
    if scroll.offset().y + scroll.max_offset().height <= px(1.) {
        scroll.scroll_to_bottom();
    }
    div()
        .id("transcript")
        // A single grid column resolves the width before measuring wrapped rows.
        .grid()
        .grid_cols(1)
        .content_start()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(ENTRY_GAP)
                .w_full()
                .max_w(px(CONTENT_WIDTH + 2. * CONTENT_PADDING))
                .mx_auto()
                .min_w_0()
                .p(px(CONTENT_PADDING))
                .text_size(px(15.))
                .line_height(px(23.))
                .text_color(theme.text)
                .children(entries),
        )
}

pub(super) fn streaming_markdown(theme: &Theme, text: &str, streaming: bool) -> gpui::AnyElement {
    if streaming {
        markdown::render_with_tail(theme, text, |end| TailLogo(end).into_any_element())
    } else {
        markdown::render(theme, text)
    }
}

fn reasoning_control(theme: &Theme, collapsed: bool) -> Stateful<Div> {
    let theme = *theme;
    let ink = theme.muted;
    let chevron = canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let at = |x, y| bounds.origin + point(px(x), px(y));
            let mut path = PathBuilder::stroke(px(1.5));
            if collapsed {
                path.move_to(at(4., 2.5));
                path.line_to(at(7.5, 6.));
                path.line_to(at(4., 9.5));
            } else {
                path.move_to(at(2.5, 4.));
                path.line_to(at(6., 7.5));
                path.line_to(at(9.5, 4.));
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, ink);
            }
        },
    )
    .size(px(12.));

    div()
        .id("toggle-reasoning")
        .size(px(22.))
        .rounded(px(4.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .focusable()
        .tab_stop(true)
        .hover(move |style| style.bg(theme.hover))
        .focus(move |style| style.bg(theme.focus))
        .tooltip(move |_, cx| {
            let label = if collapsed {
                "Expand reasoning"
            } else {
                "Collapse reasoning"
            };
            tooltip(theme, label, cx)
        })
        .child(chevron)
}

fn message(
    theme: &Theme,
    message: &Message,
    chat: &gpui::WeakEntity<super::Chat>,
    cache: &mut Cache,
    history_actions: bool,
    waiting: Option<(&ToolPart, &'static str)>,
    streaming: bool,
) -> Option<Stateful<Div>> {
    let mut blocks = Vec::new();
    let mut text = String::new();
    let tail_part = streaming
        .then(|| {
            message.parts.iter().rposition(|part| match part {
                Part::Text(part) => !part.synthetic && !part.text.trim().is_empty(),
                Part::Reasoning(part) => !part.collapsed && !part.text.trim().is_empty(),
                _ => false,
            })
        })
        .flatten();
    let mut text_ends_stream = false;
    for (index, part) in message.parts.iter().enumerate() {
        match part {
            Part::Text(part) if !part.synthetic && !part.text.trim().is_empty() => {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(&part.text);
                text_ends_stream = tail_part == Some(index);
            }
            Part::Reasoning(part) if !part.text.trim().is_empty() => {
                if !text.is_empty() {
                    blocks.push(text_block(
                        theme,
                        message,
                        std::mem::take(&mut text),
                        text_ends_stream,
                    ));
                }
                let chat = chat.clone();
                let id = message.id.clone();
                let collapsed = part.collapsed;
                let thought = div()
                    .id(("thought", index))
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(6.))
                    .text_color(theme.muted)
                    .child(
                        reasoning_control(theme, collapsed).on_click(move |_, _, cx| {
                            let _ = chat.update(cx, |chat, cx| {
                                if let Some(Part::Reasoning(part)) = chat
                                    .session
                                    .messages
                                    .iter_mut()
                                    .find(|message| message.id == id)
                                    .and_then(|message| message.parts.get_mut(index))
                                {
                                    part.collapsed = !part.collapsed;
                                    chat.persist(None);
                                    cx.notify();
                                }
                            });
                        }),
                    )
                    .children((!collapsed).then(|| {
                        div()
                            .w_full()
                            .border_l_1()
                            .border_color(theme.border)
                            .pl(px(10.))
                            .child(streaming_markdown(
                                theme,
                                &part.text,
                                tail_part == Some(index),
                            ))
                    }));
                blocks.push(thought.into_any_element());
            }
            Part::Tool(part) => {
                if !text.is_empty() {
                    blocks.push(text_block(
                        theme,
                        message,
                        std::mem::take(&mut text),
                        text_ends_stream,
                    ));
                }
                blocks.push(
                    div()
                        .id(("tool-card", index))
                        .child(tool_render::render(
                            theme,
                            part,
                            &message.id,
                            index,
                            &mut cache.tools,
                            waiting,
                        ))
                        .into_any_element(),
                );
            }
            _ => {}
        }
    }
    if message.role == MessageRole::User
        && message
            .parts
            .iter()
            .any(|part| matches!(part, Part::File(file) if file.image_data.is_some()))
    {
        let images = cache.images.entry(message.id.clone()).or_insert_with(|| {
            message
                .parts
                .iter()
                .filter_map(|part| match part {
                    Part::File(file) => preview(&file.mime, file.image_data.as_deref()?),
                    _ => None,
                })
                .collect()
        });
        blocks.push(sent(theme, text, images).into_any_element());
    } else if !text.is_empty() {
        blocks.push(text_block(theme, message, text, text_ends_stream));
    }
    (!blocks.is_empty()).then(|| {
        div()
            .id(SharedString::from(message.id.clone()))
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .children(blocks)
            .when(
                history_actions && message.role == MessageRole::User,
                |entry| {
                    let message = message.id.clone();
                    let chat = chat.entity_id();
                    entry
                        .on_mouse_down(MouseButton::Right, {
                            let message = message.clone();
                            move |_, window, cx| {
                                window.dispatch_action(
                                    Box::new(crate::keymap::MessageHistory(chat, message.clone())),
                                    cx,
                                )
                            }
                        })
                        .child(
                            div().flex().justify_end().child(
                                crate::ui::button(theme, "history-actions", "⋯")
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.muted)
                                    .on_click(move |_, window, cx| {
                                        window.dispatch_action(
                                            Box::new(crate::keymap::MessageHistory(
                                                chat,
                                                message.clone(),
                                            )),
                                            cx,
                                        )
                                    }),
                            ),
                        )
                },
            )
    })
}

fn text_block(theme: &Theme, message: &Message, text: String, streaming: bool) -> gpui::AnyElement {
    match message.role {
        MessageRole::User => sent(theme, text, &[]).into_any_element(),
        // Stored sessions represent errors as assistant messages with this ID prefix.
        MessageRole::Assistant if message.id.starts_with("msg-err-") => {
            error(theme, text).into_any_element()
        }
        MessageRole::Assistant => streaming_markdown(theme, &text, streaming),
    }
}

pub(super) fn preview(mime: &str, data: &str) -> Option<Arc<Image>> {
    let format = ImageFormat::from_mime_type(mime)?;
    let bytes = STANDARD.decode(data).ok()?;
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

pub(super) fn image_row(theme: &Theme, images: &[Arc<Image>]) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap(px(8.))
        .children(images.iter().map(|image| {
            div()
                .w(px(208.))
                .max_w_full()
                .h(px(136.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .overflow_hidden()
                .child(
                    img(image.clone())
                        .object_fit(ObjectFit::Contain)
                        .w_full()
                        .h_full(),
                )
        }))
}

pub(super) fn sent(theme: &Theme, text: String, images: &[Arc<Image>]) -> Div {
    div().flex().flex_col().items_end().w_full().child(
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .min_w_0()
            .max_w(relative(0.84))
            .px(px(14.))
            .py(px(10.))
            .rounded(px(12.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .when(!text.is_empty(), |bubble| bubble.child(text))
            .when(!images.is_empty(), |bubble| {
                bubble.child(image_row(theme, images))
            }),
    )
}

fn error(theme: &Theme, text: String) -> Div {
    div()
        .min_w_0()
        .px(px(14.))
        .py(px(10.))
        .rounded(px(9.))
        .border_1()
        .border_l_2()
        .border_color(theme.error)
        .bg(theme.error_surface)
        .text_color(theme.error)
        .child(text)
}
