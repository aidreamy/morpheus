use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, DispatchPhase, Div, EmptyView, EntityId,
    FocusHandle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollEvent,
    ScrollHandle, Stateful, Subscription, Window, canvas, div, fill, point, prelude::*, px, size,
};
use morpheus::harness::Mode;

use super::{Chat, agents_split::AgentPane};
use crate::{
    component::{
        agent_logo,
        prompt::{AgentTarget, Delivery},
    },
    theme::{self, Theme},
    ui::button,
};

const MIN_PANE_WIDTH: Pixels = px(180.);
const DIVIDER_WIDTH: Pixels = px(8.);

fn scrollbar_thumb(width: Pixels, max: Pixels) -> (Pixels, Pixels) {
    let ratio = width / (width + max);
    let thumb = (width * ratio).max(px(24.)).min(width);
    (thumb, (width - thumb).max(px(0.)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollbar_thumb_tracks_content_and_stays_grabbable() {
        let (thumb, travel) = scrollbar_thumb(px(400.), px(400.));
        assert_eq!(thumb, px(200.));
        assert_eq!(travel, px(200.));
        let (thumb, travel) = scrollbar_thumb(px(400.), px(1000.));
        assert!(thumb >= px(24.));
        assert_eq!(thumb + travel, px(400.));
    }
}

#[derive(Clone, Copy)]
pub(super) enum DragSource {
    Picker(&'static str),
    SidebarPane(EntityId),
    ChatPane(Option<EntityId>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PaneDivider {
    chat: EntityId,
    left: Option<EntityId>,
    right: Option<EntityId>,
}

#[derive(Clone)]
struct AgentDrag {
    chat: EntityId,
    source: DragSource,
    name: String,
}

struct AgentDragPreview {
    name: String,
    _drag: Rc<DragSource>,
}

pub(super) fn draggable(
    logo: Stateful<Div>,
    source: DragSource,
    name: &str,
    cx: &Context<Chat>,
) -> Stateful<Div> {
    let owner = cx.weak_entity();
    let drag = AgentDrag {
        chat: cx.entity_id(),
        source,
        name: name.to_owned(),
    };
    logo.cursor(CursorStyle::OpenHand)
        .on_drag(drag, move |drag, _, _, cx| {
            let active = Rc::new(drag.source);
            let _ = owner.update(cx, |chat, _| chat.agents.chat.drag = Rc::downgrade(&active));
            cx.new(|_| AgentDragPreview {
                name: drag.name.clone(),
                _drag: active,
            })
        })
}

impl gpui::Render for AgentDragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        div()
            .px(px(8.))
            .py(px(5.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.menu)
            .text_color(theme.text)
            .child(agent_logo::display(theme, &self.name, px(18.)))
    }
}

#[derive(Default)]
pub(super) struct SplitChat {
    panes: Vec<ChatPane>,
    scroll: ScrollHandle,
    drag: Weak<DragSource>,
    /// The delegated pane taking the whole split, restored by a second
    /// double-click (or when another pane joins or leaves the split).
    expanded: Option<EntityId>,
    scrollbar_focus: Option<FocusHandle>,
    scrollbar_drag: Rc<RefCell<Option<(Pixels, Pixels)>>>,
}

struct ChatPane {
    agent: Option<EntityId>,
    focus: FocusHandle,
    weight: f32,
    _focus_in: Subscription,
}

impl ChatPane {
    fn new(agent: Option<EntityId>, window: &mut Window, cx: &mut Context<Chat>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let focus_in = cx.on_focus_in(&focus, window, move |chat, _, cx| {
            chat.set_prompt_owner(agent, cx);
            chat.agents.chat.reveal(agent);
        });
        Self {
            agent,
            focus,
            weight: 1.,
            _focus_in: focus_in,
        }
    }
}

impl SplitChat {
    pub(super) fn drag_source(&self, cx: &App) -> Option<DragSource> {
        if cx.has_active_drag() {
            self.drag.upgrade().map(|source| *source)
        } else {
            None
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.panes.is_empty()
    }

    pub(super) fn has_main(&self) -> bool {
        self.panes.iter().any(|pane| pane.agent.is_none())
    }

    pub(super) fn contains(&self, id: EntityId) -> bool {
        self.panes.iter().any(|pane| pane.agent == Some(id))
    }

    /// The pane currently taking the whole split, if it still belongs to it.
    pub(super) fn expanded(&self) -> Option<EntityId> {
        self.expanded.filter(|id| self.contains(*id))
    }

    pub(super) fn remove(&mut self, id: EntityId) {
        if self.expanded == Some(id) {
            self.expanded = None;
        }
        self.remove_slot(Some(id));
    }

    /// Remove the main chat slot, leaving the delegated panes in the split.
    pub(super) fn remove_main(&mut self) {
        self.remove_slot(None);
    }

    fn remove_slot(&mut self, agent: Option<EntityId>) {
        self.panes.retain(|pane| pane.agent != agent);
        // A single main slot is the standalone chat, not a split.
        if self.panes.len() == 1 && self.panes[0].agent.is_none() {
            self.panes.clear();
            return;
        }
        let total: f32 = self.panes.iter().map(|pane| pane.weight).sum();
        let count = self.panes.len();
        for pane in &mut self.panes {
            pane.weight = if total > 0. {
                pane.weight * count as f32 / total
            } else {
                1.
            };
        }
    }

    fn index(&self, agent: Option<EntityId>) -> Option<usize> {
        self.panes.iter().position(|pane| pane.agent == agent)
    }

    fn swap(&mut self, from: Option<EntityId>, to: Option<EntityId>) -> bool {
        let (Some(from), Some(to)) = (self.index(from), self.index(to)) else {
            return false;
        };
        let from_weight = self.panes[from].weight;
        let to_weight = self.panes[to].weight;
        self.panes.swap(from, to);
        self.panes[from].weight = from_weight;
        self.panes[to].weight = to_weight;
        true
    }

    pub(super) fn focused_agent(&self, window: &Window, cx: &App) -> Option<Option<EntityId>> {
        self.panes
            .iter()
            .find(|pane| pane.focus.contains_focused(window, cx))
            .map(|pane| pane.agent)
    }

    fn resize(&mut self, divider: PaneDivider, delta: Pixels) -> bool {
        let Some(index) = self
            .index(divider.right)
            .and_then(|index| index.checked_sub(1))
        else {
            return false;
        };
        let (Some(left_bounds), Some(right_bounds)) = (
            self.scroll.bounds_for_item(index),
            self.scroll.bounds_for_item(index + 1),
        ) else {
            return false;
        };
        let (prior, right) = self.panes.split_at_mut(index + 1);
        let left = &mut prior[index];
        if left.agent != divider.left {
            return false;
        }

        let left_space = left_bounds.size.width - MIN_PANE_WIDTH;
        let space = left_space + right_bounds.size.width - MIN_PANE_WIDTH;
        if space <= px(0.) {
            return false;
        }
        // Redistribute the pair's share of space above the minimum width.
        let right = &mut right[0];
        let weight = left.weight + right.weight;
        left.weight = weight * ((left_space + delta) / space).clamp(0., 1.);
        right.weight = weight - left.weight;
        true
    }

    fn reveal(&self, agent: Option<EntityId>) {
        if let Some(index) = self.index(agent) {
            self.scroll.scroll_to_item(index);
        }
    }
}

impl Chat {
    pub(super) fn focused_chat_agent(&self, cx: &App) -> Option<&AgentPane> {
        let id = self.prompt.read(cx).target()?;
        self.agents.panes.iter().find(|pane| pane.id() == id)
    }

    pub(super) fn agent_pane_changed(&self, id: EntityId, cx: &mut Context<Self>) {
        if let Some(pane) = self.focused_chat_agent(cx).filter(|pane| pane.id() == id) {
            let busy = pane.is_busy(cx);
            let queueable = pane.can_queue(cx);
            let request_mode = pane.request_mode(cx);
            self.prompt.update(cx, |prompt, cx| {
                prompt.set_target_busy(busy, queueable, request_mode, cx)
            });
        }
        cx.notify();
    }

    pub(super) fn set_prompt_owner(&mut self, agent: Option<EntityId>, cx: &mut Context<Self>) {
        if self.prompt.read(cx).target() == agent {
            return;
        }
        if let Some(previous) = self.focused_chat_agent(cx) {
            let mode = self.prompt.read(cx).mode();
            previous.prompt(cx).clone().update(cx, |prompt, _| {
                prompt.set_initial_mode(mode);
            });
        }
        let target = agent
            .filter(|id| self.agents.chat.contains(*id))
            .and_then(|id| self.agents.panes.iter().find(|pane| pane.id() == id))
            .map(|pane| {
                let prompt = pane.prompt(cx).read(cx);
                AgentTarget {
                    id: pane.id(),
                    name: pane.name(cx).to_owned(),
                    external: matches!(pane, AgentPane::External(_)),
                    modes: prompt.agent_modes(),
                    mode: prompt.mode(),
                    busy: pane.is_busy(cx),
                    queueable: pane.can_queue(cx),
                    request_mode: pane.request_mode(cx),
                }
            });
        self.prompt
            .update(cx, |prompt, cx| prompt.set_target(target, cx));
        self.refresh_native_commands(cx);
        cx.notify();
    }

    pub(super) fn refresh_native_commands(&mut self, cx: &mut Context<Self>) {
        if self.focused_chat_agent(cx).is_none() {
            self.ensure_external_primary_snapshot(cx);
        }
        let pane = self.focused_chat_agent(cx);
        let native_compaction = pane.is_none()
            && morpheus::session::external::OpenCodeCompaction::supports(self.primary_harness());
        let (commands, options, agent, loading) = if let Some(pane) = pane {
            (
                pane.native_commands(cx),
                pane.native_config_options(cx),
                pane.name(cx).to_owned(),
                pane.commands_loading(cx),
            )
        } else {
            let metadata = self.primary_metadata();
            let commands = metadata
                .as_ref()
                .map_or_else(Vec::new, |metadata| metadata.commands.clone());
            let options = metadata
                .as_ref()
                .map_or_else(Vec::new, |metadata| metadata.options.clone());
            let agent = match self.primary_harness() {
                morpheus::session::execution::PrimaryHarness::External { agent, .. } => {
                    agent.clone()
                }
                morpheus::session::execution::PrimaryHarness::Morpheus => String::new(),
            };
            let loading = self.external_primary_snapshot_key().is_some_and(|key| {
                self.external_primary_snapshot_loading.as_ref() == Some(&key)
            });
            (commands, options, agent, loading)
        };
        self.prompt.update(cx, |prompt, cx| {
            prompt.set_native_compaction(native_compaction);
            prompt.set_native_context(commands, options, agent, loading, cx)
        });
    }

    pub(crate) fn external_config_option(
        &self,
        pane_id: EntityId,
        target: morpheus::coordinator::turn::ConfigTarget,
        cx: &App,
    ) -> Option<morpheus_agents::events::AgentConfigOption> {
        self.agents
            .panes
            .iter()
            .find(|item| item.id() == pane_id)?
            .external_config_option(target, cx)
    }

    pub(crate) fn external_pane_context(
        &self,
        pane_id: EntityId,
        cx: &App,
    ) -> Option<(
        Vec<morpheus_agents::events::AgentConfigOption>,
        Vec<morpheus_agents::events::AgentCommand>,
    )> {
        let pane = self.agents.panes.iter().find(|pane| pane.id() == pane_id)?;
        Some((pane.native_config_options(cx), pane.native_commands(cx)))
    }

    pub(crate) fn submit_external_command(
        &mut self,
        pane: Option<EntityId>,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(pane_id) = pane {
            if let Some(pane) = self.agents.panes.iter().find(|pane| pane.id() == pane_id) {
                let mode = pane.prompt(cx).read(cx).mode();
                pane.submit(&text, mode, Vec::new(), Delivery::Turn, None, cx);
            }
        } else {
            self.submit(text, Vec::new(), Delivery::Turn, cx);
        }
    }

    pub(crate) fn primary_metadata(
        &self,
    ) -> Option<std::sync::Arc<morpheus::session::external::ExternalMetadata>> {
        let key = self.external_primary_snapshot_key()?;
        let live = self
            .external_primary
            .as_ref()
            .filter(|live| live.harness == key.harness && live.workspace == key.workspace);
        let snapshot = self
            .external_primary_snapshot
            .as_ref()
            .filter(|snapshot| snapshot.key == key);
        if let Some(live) = live {
            let metadata = live.metadata();
            if let Some(snapshot) = snapshot {
                return Some(metadata.with_snapshot(&snapshot.metadata));
            }
            return Some(metadata);
        }
        snapshot.map(|snapshot| snapshot.metadata.clone())
    }

    pub(super) fn focus_chat_pane(
        &mut self,
        agent: Option<EntityId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_prompt_owner(agent, cx);
        if let Some(pane) = self.focused_chat_agent(cx) {
            pane.probe_commands(cx);
        }
        self.agents.chat.reveal(agent);
        self.prompt.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Double-click toggles a delegated pane between its split share and the
    /// whole chat area. The main agent (and main slot) keeps its layout.
    pub(super) fn toggle_chat_pane_expansion(
        &mut self,
        agent: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delegated = self
            .agents
            .panes
            .iter()
            .any(|pane| matches!(pane, AgentPane::External(_)) && pane.id() == agent);
        if !delegated || !self.agents.chat.contains(agent) {
            return;
        }
        self.agents.chat.expanded = (self.agents.chat.expanded != Some(agent)).then_some(agent);
        self.focus_chat_pane(Some(agent), window, cx);
    }

    fn receive_agent_drop(
        &mut self,
        drag: &AgentDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if drag.chat != cx.entity_id() {
            return;
        }
        let id = match drag.source {
            DragSource::Picker(agent) => self.create_agent(agent, cx),
            DragSource::SidebarPane(id) => Some(id),
            DragSource::ChatPane(agent) => {
                if self.agents.chat.index(agent).is_some() {
                    self.focus_chat_pane(agent, window, cx);
                } else if agent.is_none() {
                    self.restore_main_pane(window, cx);
                }
                return;
            }
        };
        let Some(id) = id else { return };
        if !self.agents.chat.contains(id) && !self.ensure_chat_pane(id, window, cx) {
            return;
        }
        self.select_agent(id, window, cx);
    }

    fn return_to_sidebar(&mut self, drag: &AgentDrag, window: &mut Window, cx: &mut Context<Self>) {
        if drag.chat != cx.entity_id() {
            return;
        }
        let DragSource::ChatPane(agent) = drag.source else {
            return;
        };
        let Some(id) = agent else {
            self.dock_main_pane(window, cx);
            return;
        };
        if !self.agents.chat.contains(id) {
            return;
        }
        if self.prompt.read(cx).target() == Some(id) {
            self.set_prompt_owner(None, cx);
        }
        self.agents.chat.remove(id);
        if let Some(pane) = self.agents.panes.iter().find(|pane| pane.id() == id) {
            pane.set_shared_prompt(None, cx);
        }
        self.select_agent(id, window, cx);
    }

    pub(super) fn chat_drop_target(
        &self,
        column: Div,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let hover = theme.focus.opacity(0.12);
        column
            .id("chat-drop-target")
            .drag_over::<AgentDrag>(move |style, _, _, _| style.bg(hover))
            .on_drop(cx.listener(Self::receive_agent_drop))
    }

    pub(super) fn sidebar_drop_target(
        &self,
        panel: Stateful<Div>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let hover = theme.selected;
        panel
            .drag_over::<AgentDrag>(move |style, drag, _, _| {
                if matches!(drag.source, DragSource::ChatPane(_)) {
                    style.bg(hover)
                } else {
                    style
                }
            })
            .on_drop(cx.listener(Self::return_to_sidebar))
    }

    pub(super) fn render_sidebar_drop_preview(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let panel = div()
            .id("sidebar-drop-preview")
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(72.))
            .occlude()
            .border_l_1()
            .border_color(theme.border)
            .bg(theme.panel)
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.))
            .text_color(theme.text)
            .child("Sidebar");
        self.sidebar_drop_target(panel, theme, cx)
    }

    fn drop_on_pane(
        &mut self,
        target: Option<EntityId>,
        drag: &AgentDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if drag.chat != cx.entity_id() {
            return;
        }
        if let DragSource::ChatPane(source) = drag.source {
            if self.agents.chat.swap(source, target) {
                self.focus_chat_pane(source, window, cx);
            } else if source.is_none() {
                self.restore_main_pane(window, cx);
            }
        } else {
            self.receive_agent_drop(drag, window, cx);
        }
    }

    pub(super) fn render_chat_split(
        &mut self,
        theme: &Theme,
        transcript: AnyElement,
        feedback: Div,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let owner = self.prompt.read(cx).target();
        let mut main = Some(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(transcript)
                .child(feedback)
                .into_any_element(),
        );
        let panes = &self.agents.chat.panes;
        let expanded = self.agents.chat.expanded();
        let split = div()
            .id("chat-split")
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(&self.agents.chat.scroll)
            .children(panes.iter().enumerate().filter_map(|(index, slot)| {
                if expanded.is_some_and(|id| slot.agent != Some(id)) {
                    return None;
                }
                let body = match slot.agent {
                    None => main.take()?,
                    Some(id) => self
                        .agents
                        .panes
                        .iter()
                        .find(|pane| pane.id() == id)?
                        .view()
                        .into_any_element(),
                };
                let mut pane = div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_basis(MIN_PANE_WIDTH)
                    .flex_shrink_0()
                    .min_w(MIN_PANE_WIDTH)
                    .min_h_0()
                    .child(self.render_chat_pane(theme, slot, owner, body, cx));
                pane.style().flex_grow = Some(slot.weight);
                let divider = if expanded.is_none() {
                    panes.get(index + 1).map(|right| {
                        self.pane_divider(
                            theme,
                            PaneDivider {
                                chat: cx.entity_id(),
                                left: slot.agent,
                                right: right.agent,
                            },
                            cx,
                        )
                    })
                } else {
                    None
                };
                Some(pane.children(divider))
            }));
        let scrollbar = self.render_scrollbar(theme, cx);
        div()
            .id("chat-split-column")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(split)
            .child(scrollbar)
    }

    fn render_scrollbar(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let focus = self
            .agents
            .chat
            .scrollbar_focus
            .get_or_insert_with(|| cx.focus_handle().tab_stop(false))
            .clone();
        let scroll = self.agents.chat.scroll.clone();
        let drag = self.agents.chat.scrollbar_drag.clone();
        let view = cx.entity_id();
        let track_color = theme.border;
        let thumb_color = theme.muted;
        let focused_color = theme.text;
        let hover_color = theme.hover;
        div()
            .id("chat-split-scrollbar")
            .track_focus(&focus)
            .cursor(CursorStyle::PointingHand)
            .flex()
            .items_center()
            .flex_shrink_0()
            .w_full()
            .h(px(10.))
            .px(px(8.))
            .rounded(px(4.))
            .hover(move |style| style.bg(hover_color.opacity(0.5)))
            .child(
                canvas(
                    |bounds, _, _| bounds,
                    move |track, _, window, _cx| {
                        let max = scroll.max_offset().x;
                        if max <= px(0.) {
                            return;
                        }
                        let width = track.size.width.max(px(1.));
                        let (thumb, travel) = scrollbar_thumb(width, max);
                        let offset = scroll.offset().x.clamp(-max, px(0.));
                        let thumb_x = if travel > px(0.) {
                            track.left() + travel * (-offset / max)
                        } else {
                            track.left()
                        };
                        window.paint_quad(fill(
                            Bounds::new(
                                point(track.left(), track.top() + px(3.)),
                                size(width, px(4.)),
                            ),
                            track_color,
                        ));
                        window.paint_quad(fill(
                            Bounds::new(
                                point(thumb_x, track.top() + px(2.)),
                                size(thumb, px(6.)),
                            ),
                            if focus.is_focused(window) {
                                focused_color
                            } else {
                                thumb_color
                            },
                        ));
                        let drag_state = drag.clone();
                        let focus_handle = focus.clone();
                        let scroll_handle = scroll.clone();
                        let view_id = view;
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                            if phase != DispatchPhase::Bubble
                                || event.button != MouseButton::Left
                                || !track.contains(&event.position)
                            {
                                return;
                            }
                            focus_handle.focus(window, cx);
                            let max = scroll_handle.max_offset().x;
                            if max <= px(0.) {
                                return;
                            }
                            let width = track.size.width.max(px(1.));
                            let (thumb, travel) = scrollbar_thumb(width, max);
                            let x = if travel > px(0.) {
                                (event.position.x - track.left() - thumb / 2.)
                                    .clamp(px(0.), travel)
                            } else {
                                px(0.)
                            };
                            let offset_x = if travel > px(0.) {
                                -max * (x / travel)
                            } else {
                                px(0.)
                            };
                            let mut offset = scroll_handle.offset();
                            offset.x = offset_x;
                            scroll_handle.set_offset(offset);
                            *drag_state.borrow_mut() = Some((event.position.x, offset_x));
                            cx.notify(view_id);
                            cx.stop_propagation();
                        });
                        let drag_state = drag.clone();
                        let scroll_handle = scroll.clone();
                        window.on_mouse_event(
                            move |event: &MouseMoveEvent, phase, _, cx| {
                                if phase != DispatchPhase::Capture {
                                    return;
                                }
                                let Some((start_x, start_offset)) = *drag_state.borrow()
                                else {
                                    return;
                                };
                                if event.pressed_button != Some(MouseButton::Left) {
                                    drag_state.borrow_mut().take();
                                    return;
                                }
                                let max = scroll_handle.max_offset().x;
                                if max <= px(0.) {
                                    return;
                                }
                                let width = track.size.width.max(px(1.));
                                let (_, travel) = scrollbar_thumb(width, max);
                                let shift = if travel > px(0.) {
                                    (event.position.x - start_x) * (max / travel)
                                } else {
                                    px(0.)
                                };
                                let offset_x = (start_offset + shift).clamp(-max, px(0.));
                                let mut offset = scroll_handle.offset();
                                if offset.x != offset_x {
                                    offset.x = offset_x;
                                    scroll_handle.set_offset(offset);
                                    cx.notify(view_id);
                                }
                                cx.stop_propagation();
                            },
                        );
                        let drag_state = drag.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture
                                && event.button == MouseButton::Left
                                && drag_state.borrow_mut().take().is_some()
                            {
                                cx.stop_propagation();
                            }
                        });
                        let focus_handle = focus.clone();
                        let scroll_handle = scroll.clone();
                        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                            if phase != DispatchPhase::Capture || !focus_handle.is_focused(window) {
                                return;
                            }
                            let split_bounds = scroll_handle.bounds();
                            let over_split = split_bounds.contains(&event.position);
                            let over_bar = event.position.x >= split_bounds.left()
                                && event.position.x <= split_bounds.right()
                                && event.position.y >= track.top() - px(4.)
                                && event.position.y <= track.bottom() + px(4.);
                            if !over_split && !over_bar {
                                return;
                            }
                            let max = scroll_handle.max_offset().x;
                            if max <= px(0.) {
                                return;
                            }
                            let delta = event.delta.pixel_delta(px(20.));
                            let scroll = if delta.x == px(0.) {
                                delta.y
                            } else {
                                delta.x
                            };
                            let mut offset = scroll_handle.offset();
                            let next = (offset.x + scroll).clamp(-max, px(0.));
                            if next != offset.x {
                                offset.x = next;
                                scroll_handle.set_offset(offset);
                                cx.notify(view_id);
                            }
                            cx.stop_propagation();
                        });
                    },
                )
                .size_full(),
            )
    }

    /// Dock the main chat into the right panel, leaving its panes in the split.
    /// The split must keep at least one delegated pane.
    pub(super) fn dock_main_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.agents.chat.has_main() || self.agents.chat.panes.len() <= 1 {
            return;
        }
        self.agents.chat.remove_main();
        self.right_panel.view = super::PanelView::Overview;
        self.right_panel.visibility = Some(true);
        self.focus_chat_pane(None, window, cx);
    }

    /// Return the main chat to the split, or focus it when it is standalone.
    pub(super) fn restore_main_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.agents.chat.is_empty() && !self.agents.chat.has_main() {
            self.agents.chat.expanded = None;
            self.agents.set_zoomed(false, cx);
            self.agents
                .chat
                .panes
                .insert(0, ChatPane::new(None, window, cx));
        }
        self.focus_chat_pane(None, window, cx);
    }

    /// Add an existing pane to the chat split, creating the main slot when the
    /// split was empty. Returns false when the pane is absent or already there.
    fn ensure_chat_pane(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.agents.chat.contains(id) {
            return false;
        }
        let Some(pane) = self.agents.panes.iter().find(|pane| pane.id() == id) else {
            return false;
        };
        self.agents.chat.expanded = None;
        pane.set_shared_prompt(Some(self.prompt.clone()), cx);
        self.agents.set_zoomed(false, cx);
        if self.agents.selected == Some(id) {
            self.agents.selected = None;
        }
        if self.agents.chat.is_empty() {
            self.agents.chat.panes.push(ChatPane::new(None, window, cx));
        }
        self.agents
            .chat
            .panes
            .push(ChatPane::new(Some(id), window, cx));
        true
    }

    /// Attach an existing pane back into the chat split. Used when a hidden
    /// pane is restored.
    pub(super) fn attach_chat_pane(
        &mut self,
        id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ensure_chat_pane(id, window, cx) {
            self.focus_chat_pane(Some(id), window, cx);
        }
    }

    fn pane_divider(
        &self,
        theme: &Theme,
        divider: PaneDivider,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let hover = theme.focus.opacity(0.25);
        div()
            .id(("chat-pane-divider", divider.right.unwrap_or(divider.chat)))
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(DIVIDER_WIDTH)
            .block_mouse_except_scroll()
            .cursor(CursorStyle::ResizeLeftRight)
            .hover(move |style| style.bg(hover))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(px(1.))
                    .bg(theme.border),
            )
            .on_drag(divider, |_, _, _, cx| cx.new(|_| EmptyView))
            .on_drag_move(cx.listener(
                move |chat, event: &gpui::DragMoveEvent<PaneDivider>, _, cx| {
                    if *event.drag(cx) == divider
                        && chat
                            .agents
                            .chat
                            .resize(divider, event.event.position.x - event.bounds.right())
                    {
                        cx.notify();
                    }
                },
            ))
    }

    fn render_chat_pane(
        &self,
        theme: &Theme,
        slot: &ChatPane,
        owner: Option<EntityId>,
        body: AnyElement,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let agent = slot.agent;
        let focused = owner == agent;
        let pane = agent.and_then(|id| self.agents.panes.iter().find(|pane| pane.id() == id));
        let expandable = matches!(pane, Some(AgentPane::External(_)));
        let main_mode = self.prompt.read(cx).main_mode();
        let primary = self.primary_agent_name(main_mode);
        let name = pane
            .map(|pane| pane.name(cx))
            .or(primary)
            .unwrap_or("Morpheus");
        let logo = if pane.is_some() || primary.is_some() {
            agent_logo::display(theme, name, px(16.))
        } else {
            div().child(name.to_owned())
        };
        let managing = agent.map_or(main_mode == Mode::Manager, |id| {
            self.coworkers.pane_manager_active(id.as_u64())
        });
        let usage = agent
            .is_none()
            .then(|| self.primary_metadata().and_then(|metadata| metadata.usage))
            .flatten();
        let issue_origin = agent.map_or(self.issue_origin, |_| {
            pane.is_some_and(|pane| pane.issue_origin(cx))
        });
        let tab = cx.entity_id();
        let drop_hover = theme.focus.opacity(0.12);
        let focus = slot.focus.clone();
        // The `/cwd` button lives in its own pane's footer, so it sits under the
        // agent it edits. It opens the folder picker instead of typing the
        // command. Only a delegated pane owning the shared prompt shows it: the
        // main agent has no such command.
        let cwd = pane.filter(|_| focused).map(|pane| pane.cwd(cx));
        let cwd_button = cwd.map(|cwd| {
            button(
                theme,
                "chat-pane-cwd",
                format!("cwd · {}", morpheus::agent_cwd::label(&cwd)),
            )
            .on_click(cx.listener(|chat, _, window, cx| {
                chat.open_cwd_explorer(window, cx);
            }))
        });
        div()
            .id(("chat-pane", agent.unwrap_or_else(|| cx.entity_id())))
            .track_focus(&slot.focus)
            .drag_over::<AgentDrag>(move |style, drag, _, _| {
                if drag.chat == tab
                    && matches!(drag.source, DragSource::ChatPane(source) if source != agent)
                {
                    style.bg(drop_hover)
                } else {
                    style
                }
            })
            .on_drop(cx.listener(move |chat, drag: &AgentDrag, window, cx| {
                chat.drop_on_pane(agent, drag, window, cx);
            }))
            .on_key_down(crate::routes::handle_tab)
            .capture_any_mouse_down(cx.listener(
                move |chat, event: &gpui::MouseDownEvent, _, cx| {
                    if event.button == gpui::MouseButton::Left {
                        chat.set_prompt_owner(agent, cx);
                    }
                },
            ))
            .on_click(
                cx.listener(move |chat, event: &gpui::ClickEvent, window, cx| {
                    if expandable
                        && event.click_count() == 2
                        && let Some(id) = agent
                    {
                        chat.toggle_chat_pane_expansion(id, window, cx);
                    } else if focus.is_focused(window) {
                        chat.focus_chat_pane(agent, window, cx);
                    }
                }),
            )
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .px(px(12.))
                    .py(px(6.))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(if focused { theme.focus } else { theme.border })
                    .bg(if focused { theme.selected } else { theme.panel })
                    .text_size(px(13.))
                    .child(draggable(
                        agent_logo::with_tooltip(
                            name,
                            logo.id("chat-agent-logo").min_w_0().truncate(),
                        ),
                        DragSource::ChatPane(agent),
                        name,
                        cx,
                    ))
                    .when(issue_origin, |row| row.child(super::issue_flag(theme)))
                    .children(managing.then(|| div().text_color(theme.muted).child("Manager")))
                    .children(usage.map(|(tokens, limit)| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.muted)
                            .child(format!("{tokens} / {limit} tokens"))
                    })),
            )
            .child(body)
            .children(cwd_button.map(|button| {
                div()
                    .flex()
                    .flex_shrink_0()
                    .justify_end()
                    .px(px(12.))
                    .pb(px(4.))
                    .child(button)
            }))
    }

    pub(super) fn prompt_model_label(&self, agent: Option<EntityId>, cx: &App) -> String {
        let external = self.primary_metadata();
        let (provider, model, reasoning) = match agent {
            Some(id) => {
                let details = self
                    .agents
                    .panes
                    .iter()
                    .find(|pane| pane.id() == id)
                    .map(|pane| pane.model_details(cx));
                (
                    None,
                    details.and_then(|(model, _)| model),
                    details.and_then(|(_, reasoning)| reasoning),
                )
            }
            None if let Some(metadata) = &external => (
                metadata
                    .provider_label
                    .as_deref()
                    .or(metadata.provider.as_deref()),
                metadata
                    .model_label
                    .as_deref()
                    .or(metadata.model.as_deref()),
                metadata.reasoning.as_deref(),
            ),
            None if *self.primary_harness()
                != morpheus::session::execution::PrimaryHarness::Morpheus =>
            {
                (None, None, None)
            }
            None => (
                Some(self.config.provider.as_str()),
                self.config.model.as_deref(),
                self.config.reasoning.as_deref(),
            ),
        };
        let reasoning = reasoning.filter(|value| {
            let value = value.trim();
            !value.is_empty() && value != "default"
        });
        [provider, model, reasoning]
            .into_iter()
            .flatten()
            .filter(|value| !value.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
    }
}
