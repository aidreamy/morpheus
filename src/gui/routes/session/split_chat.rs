use std::rc::{Rc, Weak};

use gpui::{
    AnyElement, App, Context, CursorStyle, Div, EntityId, FocusHandle, ScrollHandle, Stateful,
    Subscription, Window, div, prelude::*, px,
};

use super::{Chat, agents_split::AgentPane};
use crate::{
    component::{agent_logo, prompt::AgentTarget},
    theme::{self, Theme},
    ui::button,
};

#[derive(Clone)]
pub(super) enum DragSource {
    Picker(&'static str),
    Pane(EntityId),
}

#[derive(Clone)]
struct AgentDrag {
    chat: EntityId,
    source: DragSource,
    name: String,
}

struct AgentDragPreview {
    name: String,
    _drag: Rc<()>,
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
            let active = Rc::new(());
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
    drag: Weak<()>,
}

struct ChatPane {
    agent: Option<EntityId>,
    focus: FocusHandle,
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
            _focus_in: focus_in,
        }
    }
}

impl SplitChat {
    pub(super) fn is_dragging(&self, cx: &App) -> bool {
        cx.has_active_drag() && self.drag.strong_count() > 0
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
        }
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
            DragSource::Pane(id) => Some(id),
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

    fn return_to_sidebar(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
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
            .child(feedback);
        div()
            .id("chat-split")
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(&self.agents.chat.scroll)
            .child(self.render_chat_pane(theme, main, owner, main_body.into_any_element(), cx))
            .children(self.agents.chat.panes.iter().filter_map(|slot| {
                let pane = self
                    .agents
                    .panes
                    .iter()
                    .find(|pane| Some(pane.id()) == slot.agent)?;
                Some(self.render_chat_pane(theme, slot, owner, pane.view().into_any_element(), cx))
            }))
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
            .min_w(px(240.))
            .min_h_0()
            .overflow_hidden()
            .when(agent.is_some(), |pane| {
                pane.border_l_1().border_color(theme.border)
            })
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
                        |pane| agent_logo::display(theme, pane.name(cx), px(16.)),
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
                            .child(
                                button(theme, "return-to-sidebar", "Move to sidebar").on_click(
                                    cx.listener(move |chat, _, window, cx| {
                                        chat.return_to_sidebar(id, window, cx);
                                    }),
                                ),
                            )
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
