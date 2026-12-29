use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeSet, HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui::{
    App, AvailableSpace, Div, FocusHandle, FollowMode, FontWeight, Image, ImageFormat, KeyDownEvent,
    ListAlignment, ListOffset, ListState, Modifiers, MouseButton, MouseDownEvent, PathBuilder,
    Pixels, SharedString, Stateful, WeakEntity, Window, canvas, div, list, point, prelude::*, px,
    relative, size,
};
use gpui_base::ElementExt;
use morpheus::types::{Message, MessageRole, Part, ToolPart};

use super::{CONTENT_PADDING, CONTENT_WIDTH, Chat, tool_render, turn_activity::TailLogo};
use crate::{
    component::image_preview::ImagePreview,
    left_panel::tooltip,
    theme::Theme,
    util::{
        markdown,
        selectable::{ListSelection, Text},
    },
};

pub(super) const ENTRY_GAP: Pixels = px(20.);
const SCROLL_PILL_SIZE: Pixels = px(24.);
const SCROLL_PILL_BOTTOM: Pixels = px(10.);

pub(super) struct View {
    pub(super) chat: WeakEntity<Chat>,
    /// The conversation takes the arrows once the reader clicks it, exactly
    /// like the TUI blurs the prompt on a click in the chat.
    focus: FocusHandle,
}

impl View {
    pub(super) fn new(chat: WeakEntity<Chat>, cx: &mut gpui::Context<Self>) -> Self {
        Self {
            chat,
            focus: cx.focus_handle(),
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut gpui::Context<Self>) {
        if event.keystroke.modifiers != Modifiers::none() {
            return;
        }
        let Some(step) = ScrollStep::from_key(&event.keystroke.key) else {
            return;
        };
        self.chat
            .update(cx, |chat, _| chat.transcript.borrow().scroll(step))
            .ok();
        cx.notify();
        cx.stop_propagation();
    }

    fn focus_on_click(&mut self, _: &MouseDownEvent, window: &mut Window, cx: &mut gpui::Context<Self>) {
        self.focus.focus(window, cx);
    }
}

/// One keyboard step through a conversation that holds focus.
#[derive(Clone, Copy)]
pub(super) enum ScrollStep {
    Up,
    Down,
    PageUp,
    PageDown,
    Top,
    Bottom,
}

impl ScrollStep {
    pub(super) fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "up" => Self::Up,
            "down" => Self::Down,
            "pageup" => Self::PageUp,
            "pagedown" => Self::PageDown,
            "home" => Self::Top,
            "end" => Self::Bottom,
            _ => return None,
        })
    }
}

impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        self.chat
            .read_with(cx, |chat, cx_app| {
                let theme = *crate::theme::current(cx_app);
                // The message actions belong to the user's own prompts, on
                // the main chat and on the agent panes alike.
                let history_actions = chat.session_store.is_some() && !chat.is_busy();
                let transcript = chat.transcript.borrow_mut().render(
                    theme,
                    &chat.session.messages,
                    self.chat.clone(),
                    history_actions,
                );
                let transcript = transcript
                    .size_full()
                    .contain_text_selection("transcript-selection")
                    .into_any_element();
                div()
                    .size_full()
                    .track_focus(&self.focus)
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::focus_on_click))
                    .on_key_down(cx.listener(Self::key_down))
                    .child(transcript)
                    .into_any_element()
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
}

pub(super) struct Transcript {
    // The history menu changes user row heights. Keep measurements for both
    // modes so starting or completing a turn never invalidates the history.
    lists: [Scroll; 2],
    history_actions: bool,
    rows: Rc<Vec<usize>>,
    indexed: usize,
    dirty: BTreeSet<usize>,
    cache: Rc<RefCell<tool_render::Cache>>,
    expanded_tools: Rc<RefCell<HashMap<String, HashSet<usize>>>>,
}

impl Default for Transcript {
    fn default() -> Self {
        Self {
            lists: std::array::from_fn(|_| Scroll::new()),
            history_actions: false,
            rows: Rc::default(),
            indexed: 0,
            dirty: BTreeSet::new(),
            cache: Rc::new(RefCell::new(tool_render::Cache::new())),
            expanded_tools: Rc::default(),
        }
    }
}

impl Transcript {
    pub(super) fn invalidate(&mut self, index: usize) {
        // New messages are indexed from their current contents on the next draw.
        if index < self.indexed {
            self.dirty.insert(index);
        }
    }

    pub(super) fn remove_message(&mut self, index: usize) {
        // Retry can discard an earlier attempt. The list retains the anchor
        // and measurements of surviving rows as their source indices shift.
        if index < self.indexed {
            self.indexed -= 1;
            let rows = Rc::make_mut(&mut self.rows);
            let start = match rows.binary_search(&index) {
                Ok(row) => {
                    rows.remove(row);
                    for list in &self.lists {
                        list.state.splice(row..row + 1, 0);
                    }
                    row
                }
                Err(row) => row,
            };
            for message in &mut rows[start..] {
                *message -= 1;
            }
        }
        self.dirty = std::mem::take(&mut self.dirty)
            .into_iter()
            .filter(|&message| message != index)
            .map(|message| message - usize::from(message > index))
            .collect();
        self.cache = Rc::new(RefCell::new(tool_render::Cache::new()));
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    fn toggle_tool(&mut self, message: &str, part: usize) {
        let mut expanded = self.expanded_tools.borrow_mut();
        let empty = {
            let parts = expanded.entry(message.to_owned()).or_default();
            if parts.remove(&part) {
                parts.is_empty()
            } else {
                parts.insert(part);
                false
            }
        };
        if empty {
            expanded.remove(message);
        }
    }

    pub(super) fn scroll_to_bottom(&self) {
        for list in &self.lists {
            list.scroll_to_bottom();
        }
    }

    pub(super) fn scroll(&self, step: ScrollStep) {
        self.lists[usize::from(self.history_actions)].scroll(step);
    }

    fn sync(&mut self, messages: &[Message]) {
        let dirty = std::mem::take(&mut self.dirty);
        if dirty.is_empty() && self.indexed == messages.len() {
            return;
        }

        // A render callback only needs the row index. Keep the shared index
        // stable across frames; once the previous frame is painted it owns
        // no copy of this vector.
        let rows = Rc::make_mut(&mut self.rows);
        for index in dirty.into_iter().take_while(|&index| index < self.indexed) {
            let visible = has_body(&messages[index]);
            let (slot, removed, inserted) = match (rows.binary_search(&index), visible) {
                (Ok(slot), true) => (slot, 1, 1),
                (Ok(slot), false) => {
                    rows.remove(slot);
                    (slot, 1, 0)
                }
                (Err(slot), true) => {
                    rows.insert(slot, index);
                    (slot, 0, 1)
                }
                (Err(_), false) => continue,
            };
            for list in &self.lists {
                if removed == 1 && inserted == 1 {
                    list.remeasure(slot);
                } else {
                    list.state.splice(slot..slot + removed, inserted);
                }
            }
        }

        let old_len = rows.len();
        rows.extend(
            messages[self.indexed..]
                .iter()
                .enumerate()
                .filter(|(_, message)| has_body(message))
                .map(|(offset, _)| self.indexed + offset),
        );
        self.indexed = messages.len();
        if rows.len() != old_len {
            for list in &self.lists {
                list.append_to(rows.len());
            }
        }
    }

    pub(super) fn render(
        &mut self,
        theme: Theme,
        messages: &[Message],
        chat: WeakEntity<Chat>,
        history_actions: bool,
    ) -> Stateful<Div> {
        self.sync(messages);
        if history_actions != self.history_actions {
            let old = &self.lists[usize::from(self.history_actions)];
            self.lists[usize::from(history_actions)].copy_anchor(old);
            self.history_actions = history_actions;
        }
        let rows = self.rows.clone();
        self.cache.borrow_mut().begin_frame();
        let cache = self.cache.clone();
        let expanded_tools = self.expanded_tools.clone();
        let scroll = &self.lists[usize::from(history_actions)];
        let transcript = scroll.render("transcript", px(CONTENT_PADDING), move |row, _, cx| {
            chat.read_with(cx, |chat_state, _| {
                let entry = &chat_state.session.messages[rows[row]];
                let waiting = chat_state.waiting_tool();
                let streaming = chat_state
                    .turn
                    .as_ref()
                    .and_then(super::Turn::streaming_message_id)
                    == Some(entry.id.as_str());
                let body = message(
                    &theme,
                    entry,
                    &chat,
                    &mut cache.borrow_mut(),
                    &expanded_tools.borrow(),
                    history_actions,
                    waiting,
                    streaming,
                );
                #[cfg(feature = "speak")]
                let body = body.children(super::speech::control(
                    &theme,
                    &chat_state.speech,
                    &entry.id,
                    &chat,
                ));
                let gap = if row == 0 { px(0.) } else { ENTRY_GAP };
                transcript_row(theme, gap, body).into_any_element()
            })
            .unwrap_or_else(|_| div().into_any_element())
        });
        scroll.with_scroll_pill(transcript, theme, "transcript-scroll-pill")
    }
}

pub(super) fn transcript_row(theme: Theme, gap: Pixels, body: impl IntoElement) -> Div {
    div().w_full().flex().justify_center().child(
        div()
            .w_full()
            .min_w_0()
            .max_w(px(CONTENT_WIDTH + 2. * CONTENT_PADDING))
            .px(px(CONTENT_PADDING))
            .pt(gap)
            .text_size(px(15.))
            .line_height(px(23.))
            .text_color(theme.text)
            .child(body),
    )
}

#[derive(Clone)]
pub(super) struct Scroll {
    state: ListState,
    selection: ListSelection,
    #[cfg(test)]
    measured_rows: Rc<std::cell::Cell<usize>>,
}

impl Scroll {
    pub(super) fn new() -> Self {
        let state = ListState::new(0, ListAlignment::Top, px(360.));
        state.set_follow_mode(FollowMode::Tail);
        Self {
            state,
            selection: ListSelection::default(),
            #[cfg(test)]
            measured_rows: Rc::default(),
        }
    }

    pub(super) fn scroll_to_bottom(&self) {
        self.state.set_follow_mode(FollowMode::Tail);
    }

    /// Move through the conversation by one keyboard step.
    pub(super) fn scroll(&self, step: ScrollStep) {
        match step {
            ScrollStep::Top => self.state.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            }),
            ScrollStep::Bottom => self.scroll_to_bottom(),
            ScrollStep::Up | ScrollStep::Down | ScrollStep::PageUp | ScrollStep::PageDown => {
                // At the tail there is nothing below: the down keys would only
                // fight the follow mode.
                if self.state.is_following_tail()
                    && matches!(step, ScrollStep::Down | ScrollStep::PageDown)
                {
                    return;
                }
                let viewport = self.state.viewport_bounds().size.height;
                let delta = match step {
                    ScrollStep::Up => -viewport / 5.,
                    ScrollStep::Down => viewport / 5.,
                    // Half a viewport per page, like the TUI: the overlap keeps
                    // the reading anchor visible.
                    ScrollStep::PageUp => -viewport / 2.,
                    _ => viewport / 2.,
                };
                self.state.scroll_by(delta);
            }
        }
    }

    pub(super) fn copy_anchor(&self, other: &Self) {
        if other.state.is_following_tail() {
            self.scroll_to_bottom();
        } else {
            self.state.pause_following_tail();
            self.state.scroll_to(other.state.logical_scroll_top());
        }
    }

    pub(super) fn append_to(&self, count: usize) {
        let previous = self.state.item_count();
        if count > previous {
            self.state.splice(previous..previous, count - previous);
        }
    }

    pub(super) fn remove_rows(&self, range: std::ops::Range<usize>) {
        let end = range.end.min(self.state.item_count());
        if range.start < end {
            self.state.splice(range.start..end, 0);
        }
    }

    pub(super) fn remeasure(&self, row: usize) {
        if row < self.state.item_count() {
            self.state.remeasure_items(row..row + 1);
        }
    }

    pub(super) fn with_scroll_pill(
        &self,
        transcript: Stateful<Div>,
        theme: Theme,
        id: &'static str,
    ) -> Stateful<Div> {
        let scroll = self.clone();
        transcript.relative().child(
            canvas(
                move |bounds, window, cx| {
                    // The list resolves tail-following during prepaint, including
                    // when the reader scrolls back to the bottom or the view grows.
                    if scroll.state.is_following_tail() {
                        return None;
                    }
                    let view = window.current_view();
                    let mut pill = scroll_pill(theme, id)
                        .on_click(move |_, _, cx| {
                            scroll.scroll_to_bottom();
                            cx.notify(view);
                        })
                        .into_any_element();
                    let available = AvailableSpace::Definite(SCROLL_PILL_SIZE);
                    pill.prepaint_as_root(
                        point(bounds.center().x - SCROLL_PILL_SIZE / 2., bounds.top()),
                        size(available, available),
                        window,
                        cx,
                    );
                    Some(pill)
                },
                |_, pill, window, cx| {
                    if let Some(mut pill) = pill {
                        pill.paint(window, cx);
                    }
                },
            )
            .absolute()
            .bottom(SCROLL_PILL_BOTTOM)
            .left_0()
            .right_0()
            .h(SCROLL_PILL_SIZE),
        )
    }

    pub(super) fn render(
        &self,
        id: &'static str,
        padding: Pixels,
        mut render_row: impl FnMut(usize, &mut Window, &mut App) -> gpui::AnyElement + 'static,
    ) -> Stateful<Div> {
        #[cfg(test)]
        let measured_rows = {
            self.measured_rows.set(0);
            self.measured_rows.clone()
        };
        let rows = list(self.state.clone(), move |row, window, cx| {
            #[cfg(test)]
            measured_rows.set(measured_rows.get() + 1);
            render_row(row, window, cx)
        })
        .flex_1()
        .min_h_0()
        .min_w_0()
        .py(padding);
        div()
            .id(id)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(self.selection.wrap(self.state.clone(), rows))
    }
}

fn scroll_pill(theme: Theme, id: &'static str) -> Stateful<Div> {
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
                window.paint_path(path, theme.muted);
            }
        },
    )
    .size(px(16.));
    div()
        .id(id)
        .size(SCROLL_PILL_SIZE)
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |style| style.bg(theme.hover))
        .child(icon)
}

fn has_body(message: &Message) -> bool {
    message.parts.iter().any(|part| match part {
        Part::Text(part) => !part.synthetic && !part.text.trim().is_empty(),
        Part::Reasoning(part) => !part.text.trim().is_empty(),
        Part::Tool(_) => true,
        Part::File(file) => message.role == MessageRole::User && file.image_data.is_some(),
        _ => false,
    })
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
        .h(px(22.))
        .px(px(4.))
        .rounded(px(4.))
        .flex()
        .items_center()
        .gap(px(2.))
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
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::BOLD)
                .child("Thought"),
        )
        .child(chevron)
}

fn message(
    theme: &Theme,
    message: &Message,
    chat: &gpui::WeakEntity<super::Chat>,
    cache: &mut tool_render::Cache,
    expanded_tools: &HashMap<String, HashSet<usize>>,
    history_actions: bool,
    waiting: Option<(&ToolPart, &'static str)>,
    streaming: bool,
) -> Stateful<Div> {
    let mut body = div()
        .id(SharedString::from(message.id.clone()))
        .w_full()
        .flex()
        .flex_col()
        .gap(px(10.));
    let mut text = Cow::Borrowed("");
    let mut text_group = 0usize;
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
                if text.is_empty() {
                    text = Cow::Borrowed(part.text.as_str());
                } else {
                    let text = text.to_mut();
                    text.push_str("\n\n");
                    text.push_str(&part.text);
                }
                text_ends_stream = tail_part == Some(index);
            }
            Part::Reasoning(part) if !part.text.trim().is_empty() => {
                if !text.is_empty() {
                    body = body.child(div().id(("text-group", text_group)).child(text_block(
                        theme,
                        message,
                        std::mem::take(&mut text),
                        text_ends_stream,
                    )));
                    text_group += 1;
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
                                if let Some(message_index) = chat.message_index(&id)
                                    && let Some(Part::Reasoning(part)) =
                                        chat.session.messages[message_index].parts.get_mut(index)
                                {
                                    part.collapsed = !part.collapsed;
                                    chat.transcript.get_mut().invalidate(message_index);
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
                body = body.child(thought.into_any_element());
            }
            Part::Tool(part) => {
                if !text.is_empty() {
                    body = body.child(div().id(("text-group", text_group)).child(text_block(
                        theme,
                        message,
                        std::mem::take(&mut text),
                        text_ends_stream,
                    )));
                    text_group += 1;
                }
                let expanded = expanded_tools
                    .get(&message.id)
                    .is_some_and(|parts| parts.contains(&index));
                let toggle = {
                    let chat = chat.clone();
                    let message_id = message.id.clone();
                    move |cx: &mut App| {
                        let _ = chat.update(cx, |chat, cx| {
                            let message_index = chat.message_index(&message_id);
                            let transcript = chat.transcript.get_mut();
                            transcript.toggle_tool(&message_id, index);
                            if let Some(message_index) = message_index {
                                transcript.invalidate(message_index);
                            }
                            cx.notify();
                        });
                    }
                };
                let expansion = tool_render::Expansion::new(
                    expanded,
                    format!("tool-expand-{}-{index}", message.id),
                    toggle,
                );
                body = body.child(
                    div()
                        .id(("tool-card", index))
                        .child(tool_render::render(
                            theme,
                            part,
                            &message.id,
                            index,
                            cache,
                            waiting,
                            &expansion,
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
        let files = message
            .parts
            .iter()
            .filter_map(|part| match part {
                Part::File(file) => Some((file.mime.clone(), file.image_data.clone()?)),
                _ => None,
            })
            .collect();
        body = body.child(ImageMessage {
            theme: *theme,
            text: text.into_owned(),
            files,
        });
    } else if !text.is_empty() {
        body = body.child(div().id(("text-group", text_group)).child(text_block(
            theme,
            message,
            text,
            text_ends_stream,
        )));
    }
    // Only the user's own prompts get message actions: Revert, Fork and Copy
    // act on the input that produced the turn, not on the agent's output.
    body.when(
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
                                    Box::new(crate::keymap::MessageHistory(chat, message.clone())),
                                    cx,
                                )
                            }),
                    ),
                )
        },
    )
}

fn text_block(
    theme: &Theme,
    message: &Message,
    text: Cow<'_, str>,
    streaming: bool,
) -> gpui::AnyElement {
    match message.role {
        MessageRole::User => sent(theme, text.into_owned(), &[]).into_any_element(),
        // Stored sessions represent errors as assistant messages with this ID prefix.
        MessageRole::Assistant if message.id.starts_with("msg-err-") => {
            error(theme, text.into_owned()).into_any_element()
        }
        MessageRole::Assistant => streaming_markdown(theme, &text, streaming),
    }
}

type ImageFiles = Vec<(String, Arc<str>)>;

#[derive(IntoElement)]
struct ImageMessage {
    theme: Theme,
    text: String,
    files: ImageFiles,
}

#[derive(Default)]
struct ImageFilesState {
    files: ImageFiles,
    previews: Vec<Arc<Image>>,
}

impl RenderOnce for ImageMessage {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let entry = window.use_keyed_state("message-images", cx, |_, _| ImageFilesState::default());
        let old = &entry.read(cx).files;
        if old.len() != self.files.len()
            || old
                .iter()
                .zip(&self.files)
                .any(|((mime, data), (new_mime, new_data))| {
                    mime != new_mime || !Arc::ptr_eq(data, new_data)
                })
        {
            entry.update(cx, |entry, _| {
                entry.previews = self
                    .files
                    .iter()
                    .filter_map(|(mime, data)| preview(mime, data))
                    .collect();
                entry.files = self.files;
            });
        }
        sent(&self.theme, self.text, &entry.read(cx).previews)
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
        .children(images.iter().enumerate().map(|(index, image)| {
            div()
                .id(("message-image", index))
                .w(px(208.))
                .max_w_full()
                .h(px(136.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .overflow_hidden()
                .child(ImagePreview(image.clone()))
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
            .when(!text.is_empty(), |bubble| {
                bubble.child(Text::new(theme, "sent-message-text", text))
            })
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
        .child(Text::new(theme, "message-error", text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Bounds, ListOffset};
    use morpheus::types::TextPart;

    #[test]
    fn projection_handles_large_history_and_in_place_retry() {
        let mut transcript = Transcript::default();
        let mut messages = (0..50_000)
            .map(|index| {
                super::super::text_message(
                    index.to_string(),
                    MessageRole::Assistant,
                    format!("Message {index}"),
                )
            })
            .collect::<Vec<_>>();
        for index in 0..messages.len() {
            transcript.invalidate(index);
        }
        assert!(transcript.dirty.is_empty());
        transcript.sync(&messages);
        assert_eq!(transcript.rows.len(), messages.len());
        for scroll in &transcript.lists {
            scroll.state.scroll_to(ListOffset {
                item_ix: 25_000,
                offset_in_item: px(12.),
            });
        }

        let removed = 10_000;
        messages.remove(removed);
        transcript.remove_message(removed);
        let changed = 49_000;
        messages[changed].parts = vec![Part::Text(TextPart {
            text: "synthetic".into(),
            synthetic: true,
        })];
        transcript.invalidate(changed);
        transcript.sync(&messages);
        assert_eq!(transcript.rows.len(), messages.len() - 1);
        assert!(transcript.rows.binary_search(&changed).is_err());
        for scroll in &transcript.lists {
            assert_eq!(scroll.state.item_count(), transcript.rows.len());
            let anchor = scroll.state.logical_scroll_top();
            assert_eq!(anchor.item_ix, 24_999);
            assert_eq!(anchor.offset_in_item, px(12.));
        }
    }

    #[test]
    fn toggling_tool_expansion_only_affects_its_own_call() {
        let mut transcript = Transcript::default();
        transcript.toggle_tool("first", 0);
        transcript.toggle_tool("first", 1);
        transcript.toggle_tool("second", 0);
        assert!(transcript.expanded_tools.borrow()["first"].contains(&0));
        assert!(transcript.expanded_tools.borrow()["first"].contains(&1));
        assert!(transcript.expanded_tools.borrow()["second"].contains(&0));

        transcript.toggle_tool("first", 0);
        assert!(!transcript.expanded_tools.borrow()["first"].contains(&0));
        assert!(transcript.expanded_tools.borrow()["first"].contains(&1));

        transcript.toggle_tool("first", 1);
        transcript.toggle_tool("second", 0);
        assert!(transcript.expanded_tools.borrow().is_empty());
    }

    #[test]
    fn removing_activity_rows_keeps_the_reader_on_the_same_entry() {
        let scroll = Scroll::new();
        scroll.append_to(10);
        scroll.state.pause_following_tail();
        scroll.state.scroll_to(ListOffset {
            item_ix: 5,
            offset_in_item: px(12.),
        });

        scroll.remove_rows(1..3);
        scroll.append_to(10);
        assert_eq!(scroll.state.item_count(), 10);
        assert_eq!(
            scroll.state.logical_scroll_top(),
            ListOffset {
                item_ix: 3,
                offset_in_item: px(12.),
            }
        );
        assert!(!scroll.state.is_following_tail());

        let unmounted = Scroll::new();
        unmounted.remove_rows(1..3);
        unmounted.append_to(10);
        assert_eq!(unmounted.state.item_count(), 10);
        assert!(unmounted.state.is_following_tail());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a graphical display"]
    fn draws_and_scrolls_fifty_thousand_messages() {
        use std::{
            panic::{self, AssertUnwindSafe},
            time::Instant,
        };

        use gpui::{
            AnyWindowHandle, AsyncApp, Entity, InputEvent, MouseDownEvent, MouseUpEvent,
            ScrollDelta, ScrollEvent, WindowBounds, WindowHandle, WindowOptions,
        };
        use morpheus::{assembly::config::AgentConfig, setup::Setup};

        struct Fixture(Entity<Chat>, bool);

        impl Render for Fixture {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .flex()
                    .children(self.1.then(|| div().w(px(360.)).flex_shrink_0()))
                    .child(self.0.clone())
            }
        }

        fn add_history(chat: &mut Chat, count: usize) {
            for index in chat.session.messages.len()..count {
                chat.push_text(
                    MessageRole::Assistant,
                    format!("# Message {index}\n\nA **wrapped** paragraph.\n\nThird block.\n\nLast block."),
                );
            }
        }

        const SMALL: usize = 500;
        const LARGE: usize = 50_000;

        fn check_history(window: WindowHandle<Fixture>, cx: &mut AsyncApp) {
            let any_window = AnyWindowHandle::from(window);
            let scroll = any_window
                .update(cx, |view, window, cx| {
                    window.draw(cx).clear(cx);
                    let fixture = view.downcast::<Fixture>().ok().unwrap();
                    let fixture = fixture.read(cx);
                    fixture.0.read(cx).transcript.borrow().lists[0].clone()
                })
                .unwrap();
            let viewport = scroll.state.viewport_bounds();
            assert!(
                viewport.size.height > px(100.),
                "transcript bounds: {viewport:?}"
            );
            assert_eq!(scroll.state.item_count(), SMALL);
            assert!((1..100).contains(&scroll.measured_rows.get()));

            let redraw = |cx: &mut AsyncApp| {
                let start = Instant::now();
                any_window
                    .update(cx, |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
                (scroll.measured_rows.get(), start.elapsed())
            };

            let edit_tail = |append: &str, cx: &mut AsyncApp| {
                window
                    .update(cx, |fixture, _, cx| {
                        fixture.0.update(cx, |chat, cx| {
                            let index = chat.session.messages.len() - 1;
                            let Part::Text(part) = &mut chat.session.messages[index].parts[0]
                            else {
                                panic!("expected text in the last message");
                            };
                            part.text.push_str(append);
                            chat.transcript.get_mut().invalidate(index);
                            cx.notify();
                        });
                    })
                    .unwrap();
            };
            edit_tail("\n\nMore text", cx);
            let small = redraw(cx);

            window
                .update(cx, |fixture, _, cx| {
                    fixture.0.update(cx, |chat, cx| {
                        add_history(chat, LARGE);
                        cx.notify();
                    });
                })
                .unwrap();
            let opened_large = redraw(cx);
            assert_eq!(scroll.state.item_count(), LARGE);
            assert!((1..100).contains(&opened_large.0));

            edit_tail("\n\nMore text", cx);
            let large = redraw(cx);
            assert!((1..100).contains(&large.0));
            assert!(
                large.0 <= small.0 + 2,
                "500 rows: {small:?}, 50,000 rows: {large:?}"
            );
            assert!(scroll.state.logical_scroll_top().item_ix > LARGE - 100);

            let wheel = |delta, cx: &mut AsyncApp| {
                any_window
                    .update(cx, |_, window, cx| {
                        window.dispatch_event(
                            ScrollEvent {
                                position: viewport.center(),
                                delta: ScrollDelta::Pixels(point(px(0.), delta)),
                                ..Default::default()
                            }
                            .to_platform_input(),
                            cx,
                        );
                    })
                    .unwrap();
                redraw(cx);
            };
            wheel(px(180.), cx);
            assert!(!scroll.state.is_following_tail());
            let anchor = scroll.state.logical_scroll_top();
            edit_tail(&"\n\nGrowing tail paragraph".repeat(20), cx);
            let detached = redraw(cx);
            assert_eq!(scroll.state.logical_scroll_top(), anchor);
            assert!(!scroll.state.is_following_tail());
            assert!((1..100).contains(&detached.0));

            let position = point(
                viewport.center().x,
                viewport.bottom() - SCROLL_PILL_BOTTOM - SCROLL_PILL_SIZE / 2.,
            );
            any_window
                .update(cx, |_, window, cx| {
                    window.dispatch_event(
                        MouseDownEvent {
                            button: MouseButton::Left,
                            position,
                            click_count: 1,
                            ..Default::default()
                        }
                        .to_platform_input(),
                        cx,
                    );
                    window.dispatch_event(
                        MouseUpEvent {
                            button: MouseButton::Left,
                            position,
                            click_count: 1,
                            ..Default::default()
                        }
                        .to_platform_input(),
                        cx,
                    );
                })
                .unwrap();
            redraw(cx);
            assert!(scroll.state.is_following_tail());
            assert!(scroll.state.logical_scroll_top().item_ix > LARGE - 100);

            wheel(px(180.), cx);
            assert!(!scroll.state.is_following_tail());
            wheel(-px(240.), cx);
            assert!(scroll.state.is_following_tail());

            let wide = scroll.state.viewport_bounds().size.width;
            window
                .update(cx, |fixture, _, cx| {
                    fixture.1 = true;
                    cx.notify();
                })
                .unwrap();
            let resized = redraw(cx);
            assert!(scroll.state.viewport_bounds().size.width < wide);
            assert!(scroll.state.is_following_tail());
            assert!(scroll.state.logical_scroll_top().item_ix > LARGE - 100);
            assert!((1..100).contains(&resized.0));

            eprintln!(
                "Updated row count and draw time with {SMALL} messages: {small:?}, \
             with {LARGE}: {large:?}, while reading history: {detached:?}. \
             First draw after extending the history: {opened_large:?}, after resizing: {resized:?}",
            );
        }

        let outcome = Rc::new(RefCell::new(None));
        let graphical_outcome = outcome.clone();
        gpui_platform::application()
            .with_assets(crate::assets::Source)
            .run(move |cx| {
                cx.set_global(crate::theme::morpheus());
                crate::keymap::bind(cx);
                let open_window = cx.open_window(
                    WindowOptions {
                        focus: false,
                        show: false,
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1080.), px(720.)),
                        ))),
                        ..WindowOptions::default()
                    },
                    |_, cx| {
                        cx.new(|cx| {
                            Fixture(
                                cx.new(|cx| {
                                    let mut chat = Chat::new(
                                        Arc::new(AgentConfig::from_setup(&Setup::default(), ".")),
                                        cx,
                                    );
                                    add_history(&mut chat, SMALL);
                                    chat
                                }),
                                false,
                            )
                        })
                    },
                );
                cx.spawn(async move |cx| {
                    let window_result = open_window.await;
                    let result = panic::catch_unwind(AssertUnwindSafe(|| {
                        let window = window_result.unwrap();
                        check_history(window, cx);
                    }));
                    *graphical_outcome.borrow_mut() = Some(result);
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
}
