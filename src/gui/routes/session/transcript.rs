use std::{cell::RefCell, collections::HashMap, rc::Rc, sync::Arc};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui::{
    App, ClickEvent, Div, FontWeight, Image, ImageFormat, MouseButton, ObjectFit, PathBuilder,
    Pixels, ScrollDelta, ScrollHandle, ScrollWheelEvent, SharedString, Stateful, StyledImage as _,
    Window, canvas, div, img, point, prelude::*, px, relative,
};
use morpheus::types::{Message, MessageRole, Part, ToolPart};

use super::{CONTENT_PADDING, CONTENT_WIDTH, tool_render, turn_activity::TailLogo};
use crate::{left_panel::tooltip, theme::Theme, util::markdown};

const ENTRY_GAP: Pixels = px(20.);
/// How close to the live tail counts as "at the bottom". A pixel of slack
/// absorbs fractional layout, matching the TUI's sticky re-engage point.
const STICKY_SLACK: Pixels = px(1.);
/// Smallest upward offset change treated as a manual scroll. Absorbs the
/// sub-pixel jitter of fractional layout.
const SCROLL_EPSILON: Pixels = px(0.5);

/// Explicit sticky-bottom follow state for a transcript.
///
/// The TUI tracks this per pane (`has_manual_scroll` / `is_sticky_bottom`).
/// Keeping the flag explicit lets a scroll-up stop auto-follow and show the
/// scroll-to-bottom button, while new messages keep dragging the view along
/// until the reader scrolls away.
#[derive(Clone)]
pub(super) struct Follow(Rc<RefCell<FollowState>>);

struct FollowState {
    following: bool,
    /// Offset seen by the previous `sync`, used to notice the view moving
    /// toward older content between renders. GPUI's offset is negative:
    /// moving toward older content increases `y`.
    last_offset: Option<Pixels>,
}

impl Follow {
    pub(super) fn new() -> Self {
        Self(Rc::new(RefCell::new(FollowState {
            following: true,
            last_offset: None,
        })))
    }

    pub(super) fn following(&self) -> bool {
        self.0.borrow().following
    }

    fn set(&self, following: bool) {
        self.0.borrow_mut().following = following;
    }

    /// Re-engage auto-follow and jump to the live tail (the pill's click).
    pub(super) fn jump_to_live(&self, scroll: &ScrollHandle) {
        self.set(true);
        scroll.scroll_to_bottom();
    }

    /// Reconcile the flag with the layout.
    ///
    /// While following, keep the view pinned to the bottom (new content
    /// included). An upward offset change disables follow; scrolling back to
    /// the bottom re-engages it. Content growth leaves the offset untouched,
    /// so it never looks like a manual scroll.
    pub(super) fn sync(&self, scroll: &ScrollHandle) {
        let offset = scroll.offset().y;
        let at_bottom = at_bottom(scroll);
        let following = {
            let mut state = self.0.borrow_mut();
            let following = reconcile(state.following, state.last_offset, offset, at_bottom);
            state.following = following;
            state.last_offset = Some(offset);
            following
        };
        if following {
            scroll.scroll_to_bottom();
        }
    }

    /// Whether the scroll-to-bottom pill should be visible: the reader is
    /// away from the live tail and there is content to scroll.
    pub(super) fn pill_visible(&self, scroll: &ScrollHandle) -> bool {
        scroll.max_offset().height > STICKY_SLACK && !self.following() && !at_bottom(scroll)
    }

    /// Wheel handler for immediate feedback when the reader scrolls up.
    ///
    /// `ScrollHandle` emits no scroll events, so this listener runs on the
    /// transcript container itself. GPUI's scroll listener updates the offset
    /// and notifies the view; this handler only checks the delta sign to stop
    /// following before the next render. [`Self::sync`] reconciles the
    /// resulting offset on that render.
    pub(super) fn wheel_listener(
        &self,
        scroll: &ScrollHandle,
    ) -> impl Fn(&ScrollWheelEvent, &mut Window, &mut App) + 'static {
        let follow = self.clone();
        let scroll = scroll.clone();
        move |event, _, _| {
            if scroll.max_offset().height <= STICKY_SLACK {
                return;
            }
            let scrolling_up = match event.delta {
                ScrollDelta::Pixels(delta) => delta.y > px(0.),
                ScrollDelta::Lines(delta) => delta.y > 0.,
            };
            if scrolling_up {
                follow.set(false);
            }
        }
    }
}

fn at_bottom(scroll: &ScrollHandle) -> bool {
    scroll.offset().y + scroll.max_offset().height <= STICKY_SLACK
}

/// Decide the next follow state from the offset history.
///
/// GPUI's offset is negative, so moving toward older content INCREASES
/// `offset` (closer to zero). Content growth leaves the offset untouched, so
/// only an upward change counts as a manual scroll. The bottom check comes
/// after the manual-scroll branch: a resize can clamp the offset upward while
/// the view is still at the bottom, and that must keep following.
fn reconcile(
    following: bool,
    last_offset: Option<Pixels>,
    offset: Pixels,
    at_bottom: bool,
) -> bool {
    let moved_up = last_offset.is_some_and(|last| offset > last + SCROLL_EPSILON);
    let following = following && !moved_up;
    following || at_bottom
}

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
    follow: &Follow,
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
        follow,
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
    follow: &Follow,
    entries: impl IntoIterator<Item = impl gpui::IntoElement>,
) -> Stateful<Div> {
    follow.sync(scroll);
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
        .on_scroll_wheel(follow.wheel_listener(scroll))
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

/// The floating "back to the bottom" button. It is anchored to the
/// bottom-center of its positioned parent, so callers wrap the transcript in
/// a `relative` container before adding it. The icon is drawn here rather than
/// borrowed from the TUI's text glyph.
pub(super) fn scroll_pill(
    theme: &Theme,
    id: impl Into<gpui::ElementId>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let hover = theme.hover;
    let ink = theme.muted;
    let icon = canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let at = |x, y| bounds.origin + point(px(x), px(y));
            let mut path = PathBuilder::stroke(px(1.4));
            path.move_to(at(8., 3.5));
            path.line_to(at(8., 12.5));
            path.move_to(at(4., 8.5));
            path.line_to(at(8., 12.5));
            path.line_to(at(12., 8.5));
            if let Ok(path) = path.build() {
                window.paint_path(path, ink);
            }
        },
    )
    .size(px(16.));
    div()
        .absolute()
        .bottom(px(10.))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(
            div()
                .id(id)
                .size(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .text_color(theme.muted)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(icon)
                .on_click(on_click),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_growth_while_following_keeps_following() {
        // The offset did not move; only the content grew (not at bottom yet).
        assert!(reconcile(true, Some(px(-100.)), px(-100.), false));
    }

    #[test]
    fn upward_offset_change_stops_following() {
        // GPUI offsets are negative: scrolling up moves toward zero.
        assert!(!reconcile(true, Some(px(-100.)), px(-80.), false));
    }

    #[test]
    fn scrolling_back_to_bottom_reengages() {
        assert!(reconcile(false, Some(px(-80.)), px(-100.), true));
    }

    #[test]
    fn resize_at_bottom_keeps_following() {
        // A clamp toward zero while still at the bottom is not a manual scroll.
        assert!(reconcile(true, Some(px(-100.)), px(-60.), true));
    }

    #[test]
    fn downward_scroll_away_from_bottom_stays_detached() {
        assert!(!reconcile(false, Some(px(-80.)), px(-90.), false));
    }
}
