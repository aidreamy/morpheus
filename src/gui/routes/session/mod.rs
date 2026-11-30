mod agent_loop;
mod agents_split;
mod commands;
mod permission;
mod right_panel;
#[cfg(feature = "speak")]
mod speech;
mod tool_render;
mod transcript;

use std::sync::Arc;

use aiface::connector::ToolCallMode;
use gpui::{App, Entity, ScrollHandle, Subscription, Window, div, prelude::*, px, relative};
use morpheus::types::{Message, MessageRole, Part, TextPart, now_ms};
use morpheus::{
    ModelEntry, assembly::config::AgentConfig, git::worktree::PaneWorktree,
    harness::ContextManagerState, session::store::generate_session_id, setup::Setup,
};

use crate::{
    component::prompt::{Prompt, Submitted},
    keymap::{
        Cancel, CycleSubagentQueue, ShowSubagentList, StepPanel, StopAgentPane, TogglePaneZoom,
    },
    theme,
    ui::button,
};

use self::agent_loop::Turn;
use self::commands::Compaction;
pub(crate) use right_panel::View as PanelView;

const CONTENT_WIDTH: f32 = 760.;
const CONTENT_PADDING: f32 = 24.;

pub(super) const UNAVAILABLE_TOOLS: &[&str] = &[
    "ask_questions",
    "agents_call",
    "agents_compact",
    "agents_worktree",
    "agents_task_create",
    "agents_task_claim",
    "agents_task_update",
    "agents_task_list",
    #[cfg(feature = "embed")]
    "recall_search",
];

/// A tab owns its chat state for the lifetime of the tab.
pub(crate) struct Chat {
    prompt: Entity<Prompt>,
    _prompt_submission: Subscription,
    config: Arc<AgentConfig>,
    worktree: Option<PaneWorktree>,
    changing_worktree: bool,
    session_id: String,
    title: String,
    messages: Vec<Message>,
    context: Option<ContextManagerState>,
    transcript_scroll: ScrollHandle,
    right_panel: right_panel::RightPanelState,
    subagents: right_panel::Subagents,
    agents: agents_split::AgentsSplit,
    is_agent_pane: bool,
    turn: Option<Turn>,
    compaction: Option<Compaction>,
    next_approval: u64,
    notice: Option<String>,
    #[cfg(feature = "speak")]
    speech: speech::Speech,
}

impl Chat {
    pub(crate) fn new(config: Arc<AgentConfig>, cx: &mut Context<Self>) -> Self {
        Self::with_prompt(config, false, cx)
    }

    fn new_agent_pane(config: Arc<AgentConfig>, cx: &mut Context<Self>) -> Self {
        Self::with_prompt(config, true, cx)
    }

    fn with_prompt(config: Arc<AgentConfig>, is_agent_pane: bool, cx: &mut Context<Self>) -> Self {
        let prompt = cx.new(|cx| {
            if is_agent_pane {
                Prompt::field("Message the agent", String::new(), false, cx)
            } else {
                Prompt::new(cx)
            }
        });
        let prompt_submission = cx.subscribe(&prompt, |chat, _, Submitted(text), cx| {
            chat.submit(text.clone(), cx);
        });
        Self {
            prompt,
            _prompt_submission: prompt_submission,
            config,
            worktree: None,
            changing_worktree: false,
            // Tabs created in the same millisecond still need distinct session IDs.
            session_id: format!("{}-{}", generate_session_id(), cx.entity_id()),
            title: String::new(),
            messages: Vec::new(),
            context: None,
            transcript_scroll: ScrollHandle::new(),
            right_panel: right_panel::RightPanelState::new(cx),
            subagents: right_panel::Subagents::default(),
            agents: agents_split::AgentsSplit::default(),
            is_agent_pane,
            turn: None,
            compaction: None,
            next_approval: 0,
            notice: None,
            #[cfg(feature = "speak")]
            speech: speech::Speech::default(),
        }
    }

    pub(crate) fn focus_prompt(&self, window: &mut Window, cx: &App) {
        self.prompt.read(cx).focus(window);
    }

    pub(crate) fn toggle_right_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.right_panel_open(window);
        if self.agents.zoomed && !right_panel::fits(window) {
            self.agents.zoomed = false;
        }
        self.right_panel.visibility = Some(!visible);
        if visible {
            self.focus_prompt(window, cx);
        } else if !right_panel::fits(window) {
            self.right_panel.focus.focus(window);
        }
        cx.notify();
    }

    fn right_panel_open(&self, window: &Window) -> bool {
        !self.is_agent_pane
            && (right_panel::fits(window) || !self.agents.zoomed)
            && self
                .right_panel
                .visibility
                .unwrap_or_else(|| right_panel::fits(window) && right_panel::has_content(self))
    }

    pub(crate) fn show_panel(
        &mut self,
        view: PanelView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.right_panel.visibility = Some(true);
        self.right_panel.view = view;
        if !right_panel::fits(window) {
            self.agents.zoomed = false;
        }
        match view {
            PanelView::Bash => &self.right_panel.bash_focus,
            PanelView::Subagents => &self.right_panel.subagent_focus,
            _ => &self.right_panel.focus,
        }
        .focus(window);
        cx.notify();
    }

    fn panel_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let pane_focused = self.right_panel.agent_focus.contains_focused(window, cx);
        if pane_focused
            && self
                .agents
                .selected()
                .is_some_and(|pane| pane.cancel_permission(cx))
        {
            return true;
        }
        if self.agents.zoomed {
            self.toggle_agent_zoom(window, cx);
        } else if self.right_panel.subagent_focus.contains_focused(window, cx)
            && self.right_panel.subagent_selection.take().is_some()
        {
            self.right_panel.subagent_focus.focus(window);
            cx.notify();
        } else if !right_panel::fits(window) && self.right_panel_open(window) {
            self.toggle_right_panel(window, cx);
        } else if self.right_panel.focus.contains_focused(window, cx) {
            self.focus_prompt(window, cx);
        } else {
            return false;
        }
        true
    }

    pub(crate) fn toggle_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt
            .update(cx, |prompt, cx| prompt.toggle_commands(window, cx));
    }

    pub(crate) fn open_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.config.model.as_ref().map(|model| ModelEntry {
            provider: if model == "auto" {
                String::new()
            } else {
                self.config.provider.clone()
            },
            model: model.clone(),
        });
        let base_urls = self.config.local_base_urls.clone();
        self.prompt.update(cx, |prompt, cx| {
            prompt.open_models(current, base_urls, window, cx)
        });
    }

    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self
            .prompt
            .update(cx, |prompt, cx| prompt.dismiss_commands(cx))
        {
            self.stop(cx);
        }
    }

    fn submit(&mut self, text: String, cx: &mut Context<Self>) {
        if self.is_busy() || text.trim().is_empty() {
            return;
        }
        if self.is_agent_pane {
            self.prompt.update(cx, Prompt::clear_field);
        }

        self.notice = None;
        self.push_text(MessageRole::User, text.clone());
        self.transcript_scroll.scroll_to_bottom();
        self.run_turn(text, cx);
    }

    pub(crate) fn title(&self) -> &str {
        &self.title
    }

    pub(crate) fn rename(&mut self, title: String, cx: &mut Context<Self>) {
        self.title = title;
        cx.notify();
    }

    pub(crate) fn tool_call_mode(&self) -> ToolCallMode {
        self.config.tool_call_mode
    }

    pub(crate) fn notice(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.notice = Some(message.into());
        cx.notify();
    }

    pub(crate) fn refresh_config(
        &mut self,
        setup: &Setup,
        shared: &AgentConfig,
        cx: &mut Context<Self>,
    ) {
        let next = self.worktree.as_ref().map_or_else(
            || shared.clone(),
            |worktree| AgentConfig::from_setup(setup, &worktree.path.to_string_lossy()),
        );
        let config = &self.config;
        self.config = Arc::new(AgentConfig {
            provider: config.provider.clone(),
            model: config.model.clone(),
            reasoning: config.reasoning.clone(),
            base_url: next.local_base_urls.get(&config.provider).cloned(),
            ..next
        });
        self.agents.update_workspace(&self.config, cx);
    }

    pub(crate) fn update_provider(
        &mut self,
        change: &super::ProviderChange,
        cx: &mut Context<Self>,
    ) {
        if self.config.provider != change.previous {
            return;
        }
        let config = Arc::make_mut(&mut self.config);
        if let Some(provider) = &change.replacement {
            config.provider.clone_from(provider);
            config.base_url = config.local_base_urls.get(provider).cloned();
        } else {
            config.provider.clear();
            config.model = Some("auto".into());
            config.reasoning = None;
            config.base_url = None;
        }
        cx.notify();
    }

    pub(crate) fn matches_model(&self, model: &ModelEntry) -> bool {
        self.config.model.as_ref() == Some(&model.model)
            && (model.provider.is_empty() || self.config.provider == model.provider)
    }

    pub(crate) fn reasoning(&self) -> Option<&str> {
        self.config.reasoning.as_deref()
    }

    pub(crate) fn apply_model(
        &mut self,
        model: &ModelEntry,
        reasoning: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let config = Arc::make_mut(&mut self.config);
        config.model = Some(model.model.clone());
        config.reasoning = reasoning;
        if model.provider.is_empty() {
            self.notice = Some("Model set to auto for this chat.".into());
        } else {
            config.base_url = config.local_base_urls.get(&model.provider).cloned();
            config.provider.clone_from(&model.provider);
            self.notice = Some(format!(
                "Model set to {} / {} for this chat.",
                model.provider, model.model
            ));
        }
        cx.notify();
    }

    pub(crate) fn worktree(&self) -> Option<&PaneWorktree> {
        self.worktree.as_ref()
    }

    pub(crate) fn cwd(&self) -> &str {
        &self.config.cwd
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.turn.is_some() || self.compaction.is_some() || self.changing_worktree
    }

    pub(crate) fn set_worktree_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.changing_worktree = busy;
        if busy {
            self.notice = None;
        }
        self.prompt
            .update(cx, |prompt, cx| prompt.set_busy(busy, cx));
        cx.notify();
    }

    pub(crate) fn set_worktree(
        &mut self,
        worktree: Option<PaneWorktree>,
        setup: &Setup,
        shared: &AgentConfig,
        cx: &mut Context<Self>,
    ) {
        self.worktree = worktree;
        self.refresh_config(setup, shared, cx);
    }

    fn push_text(&mut self, role: MessageRole, text: String) {
        self.messages.push(text_message(
            format!("msg-gui-{}", self.messages.len()),
            role,
            text,
        ));
    }

    fn error(&mut self, error: String) {
        self.messages.push(text_message(
            format!("msg-err-gui-{}", self.messages.len()),
            MessageRole::Assistant,
            format!("Error: {error}"),
        ));
    }
}

fn text_message(id: String, role: MessageRole, text: String) -> Message {
    Message {
        id,
        role,
        parts: vec![Part::Text(TextPart {
            text,
            synthetic: false,
        })],
        created_at: now_ms(),
        agent: None,
        model: None,
    }
}

impl Render for Chat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *theme::current(cx);
        let approval = self.turn.as_ref().and_then(|turn| turn.approval.as_ref());
        let status = self
            .turn
            .as_ref()
            .map(|turn| {
                if turn.stopping {
                    "Stopping…".into()
                } else if turn.approval.is_some() {
                    "Waiting for approval".into()
                } else if let Some(tool) = &turn.tool {
                    format!("Running {tool}…")
                } else {
                    "Working…".into()
                }
            })
            .or_else(|| {
                self.compaction
                    .as_ref()
                    .map(|_| "Compacting context…".into())
            })
            .or_else(|| self.changing_worktree.then(|| "Opening worktree…".into()));
        let notice = self.notice.clone().or_else(|| {
            self.worktree
                .as_ref()
                .map(|worktree| format!("Worktree · {}", worktree.branch))
        });
        let column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(transcript::render(
                &theme,
                &self.messages,
                &self.transcript_scroll,
                #[cfg(feature = "speak")]
                &self.speech.audio,
                #[cfg(feature = "speak")]
                &cx.entity().downgrade(),
            ))
            .child(
                div()
                    .flex()
                    .justify_center()
                    .max_h(relative(1.))
                    .px(px(if self.is_agent_pane {
                        8.
                    } else {
                        CONTENT_PADDING
                    }))
                    .pb(px(if self.is_agent_pane {
                        8.
                    } else {
                        CONTENT_PADDING
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_h_0()
                            .w_full()
                            .min_w_0()
                            .max_w(px(CONTENT_WIDTH))
                            .children(approval.map(|approval| {
                                let id = approval.id;
                                let view = cx.entity().downgrade();
                                permission::render(theme, approval, move |action, _, window, cx| {
                                    let _ = view.update(cx, |chat, cx| {
                                        chat.approve(id, action, cx);
                                        chat.focus_prompt(window, cx);
                                    });
                                })
                            }))
                            .children([status, notice].into_iter().flatten().map(|status| {
                                div()
                                    .flex_shrink_0()
                                    .mb(px(8.))
                                    .line_height(px(16.))
                                    .text_size(px(12.))
                                    .text_color(theme.muted)
                                    .child(status)
                            }))
                            .child(if self.is_agent_pane {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(div().min_w_0().flex_1().child(self.prompt.clone()))
                                    .child(if self.turn.is_some() {
                                        button(&theme, "stop-morpheus-pane", "Stop")
                                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                                    } else {
                                        button(&theme, "send-morpheus-pane", "Send").on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.prompt.update(cx, |prompt, cx| {
                                                    prompt.submit(window, cx)
                                                });
                                            }),
                                        )
                                    })
                            } else {
                                div().child(self.prompt.clone())
                            }),
                    ),
            );

        let zoomed = self
            .agents
            .zoomed
            .then(|| self.agents.selected())
            .flatten()
            .map(|pane| right_panel::agent_details(&theme, self, pane, None, cx));
        div()
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(!self.is_agent_pane, |chat| {
                chat.key_context("Session")
                    .on_action(cx.listener(|this, action: &StepPanel, window, cx| {
                        if this.right_panel.bash_focus.contains_focused(window, cx) {
                            this.right_panel.bash_history = !action.0;
                        } else if this.right_panel.subagent_focus.contains_focused(window, cx)
                            && let Some(index) = this.right_panel.subagent_selection
                        {
                            this.right_panel.subagent_selection =
                                Some(this.subagents.step(index, action.0));
                        }
                        cx.notify();
                    }))
                    .on_action(
                        cx.listener(|this, action: &CycleSubagentQueue, window, cx| {
                            if let Some(index) = this
                                .subagents
                                .cycle_queue(this.right_panel.subagent_selection, action.0)
                            {
                                this.right_panel.subagent_selection = Some(index);
                                if this.right_panel.view == PanelView::Overview {
                                    this.right_panel.subagent_focus.focus(window);
                                    cx.notify();
                                } else {
                                    this.show_panel(PanelView::Subagents, window, cx);
                                }
                            }
                        }),
                    )
                    .on_action(cx.listener(|this, _: &ShowSubagentList, window, cx| {
                        if this.right_panel.subagent_focus.contains_focused(window, cx) {
                            this.right_panel.subagent_selection = None;
                            this.right_panel.subagent_focus.focus(window);
                            cx.notify();
                        } else {
                            cx.propagate();
                        }
                    }))
                    .on_action(cx.listener(|this, _: &TogglePaneZoom, window, cx| {
                        this.toggle_agent_zoom(window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &StopAgentPane, _, cx| {
                        if let Some(pane) = this.agents.selected() {
                            pane.stop(cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                        if !this.panel_escape(window, cx) {
                            cx.propagate();
                        }
                    }))
            })
            .when(zoomed.is_none(), |chat| chat.child(column))
            .children(zoomed)
            .when(self.right_panel_open(window), |chat| {
                chat.child(right_panel::render(&theme, self, window, cx))
            })
    }
}
