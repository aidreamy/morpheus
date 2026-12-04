use std::rc::{Rc, Weak};

use gpui::{
    AnyElement, App, Context, CursorStyle, Div, EmptyView, EntityId, FocusHandle, Pixels,
    ScrollHandle, Stateful, Subscription, Window, div, prelude::*, px,
};

use super::{Chat, agents_split::AgentPane};
use crate::{
    component::{agent_logo, prompt::AgentTarget},
    theme::{self, Theme},
    ui::button,
};

const MIN_PANE_WIDTH: Pixels = px(180.);
const DIVIDER_WIDTH: Pixels = px(8.);

#[derive(Clone, Copy)]
pub(super) enum DragSource {
    Picker(&'static str),
    SidebarPane(EntityId),
    ChatPane(EntityId),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PaneDivider {
    chat: EntityId,
    left: Option<EntityId>,
    right: EntityId,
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
    main: Option<ChatPane>,
    scroll: ScrollHandle,
    drag: Weak<DragSource>,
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

    pub(super) fn contains(&self, id: EntityId) -> bool {
        self.panes.iter().any(|pane| pane.agent == Some(id))
    }

    pub(super) fn remove(&mut self, id: EntityId) {
        self.panes.retain(|pane| pane.agent != Some(id));
        if self.panes.is_empty() {
            self.main = None;
            return;
        }
        let total: f32 = self
            .main
            .iter()
            .chain(&self.panes)
            .map(|pane| pane.weight)
            .sum();
        let count = self.panes.len() + 1;
        for pane in self.main.iter_mut().chain(&mut self.panes) {
            pane.weight = if total > 0. {
                pane.weight * count as f32 / total
            } else {
                1.
            };
        }
    }

    fn resize(&mut self, divider: PaneDivider, delta: Pixels) -> bool {
        let Some(index) = self
            .panes
            .iter()
            .position(|pane| pane.agent == Some(divider.right))
        else {
            return false;
        };
        let (Some(left_bounds), Some(right_bounds)) = (
            self.scroll.bounds_for_item(index),
            self.scroll.bounds_for_item(index + 1),
        ) else {
            return false;
        };
        let (prior, right) = self.panes.split_at_mut(index);
        let Some(left) = prior.last_mut().or(self.main.as_mut()) else {
            return false;
        };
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
        if let Some(index) = self
            .main
            .iter()
            .chain(&self.panes)
            .position(|pane| pane.agent == agent)
        {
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
            self.prompt
                .update(cx, |prompt, cx| prompt.set_target_busy(busy, cx));
        }
        cx.notify();
    }

    fn set_prompt_owner(&mut self, agent: Option<EntityId>, cx: &mut Context<Self>) {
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
                    modes: prompt.agent_modes(),
                    mode: prompt.mode(),
                    busy: pane.is_busy(cx),
                }
            });
        self.prompt
            .update(cx, |prompt, cx| prompt.set_target(target, cx));
        cx.notify();
    }

    pub(super) fn focus_chat_pane(
        &mut self,
        agent: Option<EntityId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_prompt_owner(agent, cx);
        self.agents.chat.reveal(agent);
        self.prompt.read(cx).focus(window);
        cx.notify();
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
            DragSource::SidebarPane(id) | DragSource::ChatPane(id) => Some(id),
        };
        let Some(id) = id else { return };
        if !self.agents.chat.contains(id) {
            let Some(pane) = self.agents.panes.iter().find(|pane| pane.id() == id) else {
                return;
            };
            pane.set_shared_prompt(Some(self.prompt.clone()), cx);
            self.agents.set_zoomed(false, cx);
            if self.agents.selected == Some(id) {
                self.agents.selected = None;
            }
            self.agents
                .chat
                .main
                .get_or_insert_with(|| ChatPane::new(None, window, cx));
            self.agents
                .chat
                .panes
                .push(ChatPane::new(Some(id), window, cx));
        }
        self.select_agent(id, window, cx);
    }

    fn return_to_sidebar(&mut self, drag: &AgentDrag, window: &mut Window, cx: &mut Context<Self>) {
        let DragSource::ChatPane(id) = drag.source else {
            return;
        };
        if drag.chat != cx.entity_id() || !self.agents.chat.contains(id) {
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

    pub(super) fn render_chat_split(
        &self,
        theme: &Theme,
        transcript: AnyElement,
        feedback: Div,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let owner = self.prompt.read(cx).target();
        let main = self
            .agents
            .chat
            .main
            .as_ref()
            .expect("split with a main pane");
        let main_body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(transcript)
            .child(feedback)
            .into_any_element();
        let agents = self.agents.chat.panes.iter().filter_map(|slot| {
            let pane = self
                .agents
                .panes
                .iter()
                .find(|pane| Some(pane.id()) == slot.agent)?;
            Some((slot, pane.view().into_any_element()))
        });
        div()
            .id("chat-split")
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(&self.agents.chat.scroll)
            .children(
                std::iter::once((main, main_body))
                    .chain(agents)
                    .enumerate()
                    .map(|(index, (slot, body))| {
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
                        pane.children(self.agents.chat.panes.get(index).and_then(|right| {
                            right.agent.map(|right| {
                                self.pane_divider(
                                    theme,
                                    PaneDivider {
                                        chat: cx.entity_id(),
                                        left: slot.agent,
                                        right,
                                    },
                                    cx,
                                )
                            })
                        }))
                    }),
            )
    }

    fn pane_divider(
        &self,
        theme: &Theme,
        divider: PaneDivider,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let hover = theme.focus.opacity(0.25);
        div()
            .id(("chat-pane-divider", divider.right))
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
        let focus = slot.focus.clone();
        div()
            .id(("chat-pane", agent.unwrap_or_else(|| cx.entity_id())))
            .track_focus(&slot.focus)
            .on_key_down(crate::routes::handle_tab)
            .capture_any_mouse_down(cx.listener(
                move |chat, event: &gpui::MouseDownEvent, _, cx| {
                    if event.button == gpui::MouseButton::Left {
                        chat.set_prompt_owner(agent, cx);
                    }
                },
            ))
            .on_click(cx.listener(move |chat, _, window, cx| {
                if focus.is_focused(window) {
                    chat.focus_chat_pane(agent, window, cx);
                }
            }))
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
                    .child(pane.map_or_else(
                        || div().child("Morpheus"),
                        |pane| {
                            let name = pane.name(cx);
                            div().min_w_0().child(draggable(
                                agent_logo::with_tooltip(
                                    name,
                                    agent_logo::display(theme, name, px(16.))
                                        .id("chat-agent-logo")
                                        .min_w_0()
                                        .truncate(),
                                ),
                                DragSource::ChatPane(pane.id()),
                                name,
                                cx,
                            ))
                        },
                    ))
                    .children(pane.map(|pane| {
                        let id = pane.id();
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .when(pane.is_busy(cx), |controls| {
                                controls.child(button(theme, "stop-chat-agent", "Stop").on_click(
                                    cx.listener(move |chat, _, _, cx| {
                                        if let Some(pane) =
                                            chat.agents.panes.iter().find(|pane| pane.id() == id)
                                        {
                                            pane.stop(cx);
                                        }
                                    }),
                                ))
                            })
                    })),
            )
            .child(body)
    }

    pub(super) fn render_serving_details(&self, theme: &Theme, cx: &App) -> Div {
        let (provider, model, reasoning) = match self.focused_chat_agent(cx) {
            Some(pane) => {
                let (model, reasoning) = pane.model_details(cx);
                (None, model, reasoning)
            }
            None => (
                Some(self.config.provider.as_str()),
                self.config.model.as_deref(),
                self.config.reasoning.as_deref(),
            ),
        };
        let details = [(provider, false), (model, false), (reasoning, true)]
            .into_iter()
            .filter_map(|(value, is_reasoning)| {
                let value = value.filter(|value| !value.trim().is_empty())?;
                Some((is_reasoning, value.to_owned()))
            })
            .enumerate()
            .map(|(index, (is_reasoning, value))| {
                div()
                    .flex()
                    .min_w_0()
                    .gap(px(5.))
                    .when(is_reasoning, |level| level.flex_shrink_0())
                    .children((index != 0).then(|| div().flex_shrink_0().child("·")))
                    .child(div().min_w_0().truncate().child(value))
            });
        // Reserve no layout space. The labels fit inside the composer's bottom padding.
        div()
            .absolute()
            .left(px(16.))
            .right(px(16.))
            .bottom(px(-20.))
            .h(px(16.))
            .flex()
            .justify_end()
            .gap(px(5.))
            .line_height(px(16.))
            .text_size(px(11.))
            .text_color(theme.muted)
            .children(details)
    }
}
