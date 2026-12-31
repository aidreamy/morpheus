mod agent_loop;
mod agents_split;
mod commands;
mod coworkers;
mod github;
mod history;
mod permission;
mod prompt_correction;
mod question;
mod queue;
mod right_panel;
#[cfg(feature = "speak")]
mod speech;
mod split_chat;
mod tool_index;
mod tool_render;
mod transcript;
mod turn_activity;
mod usage;
mod voice;

use std::{
    cell::Cell,
    collections::HashMap,
    rc::Rc,
    sync::{
        Arc,
        atomic::AtomicBool,
    },
};

use aiface::connector::{ImageBlock, ToolCallMode};
use gpui::{
    App, Div, Entity, EntityId, EventEmitter, FocusHandle, Pixels, Size, Subscription, Window,
    deferred, div, prelude::*, px, relative,
};
use morpheus::types::{FilePart, Message, MessageRole, Part, Session, TextPart, now_ms};
use morpheus::{
    ModelEntry,
    assembly::config::AgentConfig,
    git::worktree::PaneWorktree,
    harness::{ContextManagerState, Mode},
    session::store::SessionStore,
    setup::Setup,
};

use crate::{
    component::mini_explorer::{ExplorerEvent, MiniExplorer},
    component::prompt::{
        CorrectRequested, Delivery, ModeChanged, Prompt, SkillFailed, StopRequested, Submitted,
        VoiceToggleRequested,
    },
    component::toast::{Toast, ToastVariant},
    keymap::{
        Cancel, CycleReasoning, CycleSubagentQueue, HideAgentPane, RestoreAgentPane,
        ShowSubagentList, StepPanel, StopAgentPane, TogglePaneZoom, ToggleThinking,
    },
    theme,
    ui::button,
};

use self::agent_loop::{Turn, TurnInput};
use self::commands::Compaction;
use self::queue::QueueOwner;
pub(crate) use agents_split::ExternalPane;
pub(crate) use history::forked_session;
pub(crate) use coworkers::ConfidenceTarget;
pub(crate) use github::{GitHubDispatch, GitHubTurnTarget};
pub(crate) use right_panel::View as PanelView;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attention {
    Question,
    Permission,
}

fn resolve_attention(
    stopping: bool,
    question: bool,
    permission: bool,
    pane_attention: Option<Attention>,
) -> Option<Attention> {
    if (!stopping && question) || pane_attention == Some(Attention::Question) {
        Some(Attention::Question)
    } else if (!stopping && permission) || pane_attention.is_some() {
        Some(Attention::Permission)
    } else {
        None
    }
}

pub(crate) struct TitleChanged;
impl EventEmitter<TitleChanged> for Chat {}

pub(crate) struct NativeBindingChanged(pub morpheus::session::native_history::Source);
impl EventEmitter<NativeBindingChanged> for Chat {}

pub(crate) struct AttentionChanged;
impl EventEmitter<AttentionChanged> for Chat {}

pub(super) fn issue_flag(theme: &theme::Theme) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .px(px(4.))
        .rounded(px(3.))
        .bg(theme.issue_flag)
        .text_color(theme::contrast_text(theme.issue_flag))
        .text_size(px(11.))
        .font_weight(gpui::FontWeight::BOLD)
        .child("I")
}

/// A transient notification the active chat wants the desktop to show.
#[derive(Clone, Debug)]
pub(crate) struct ToastRequested(pub Toast);
impl EventEmitter<ToastRequested> for Chat {}

const CONTENT_WIDTH: f32 = 760.;
const CONTENT_PADDING: f32 = 24.;

#[derive(Default)]
struct StreamRedraw(Rc<Cell<bool>>);

impl StreamRedraw {
    fn schedule<T: 'static>(&self, cx: &mut Context<T>) {
        if self.0.replace(true) {
            return;
        }
        let view = cx.entity_id();
        let pending = self.0.clone();
        // Async updates may arrive while a window is already on GPUI's update
        // stack. Resolve the view's current window once effects are flushed.
        cx.defer(move |cx| {
            if cx
                .with_window(view, |window, _| {
                    let pending = pending.clone();
                    window.on_next_frame(move |_, cx| {
                        pending.set(false);
                        cx.notify(view);
                    });
                })
                .is_none()
            {
                pending.set(false);
                cx.notify(view);
            }
        });
    }
}

pub(super) const UNAVAILABLE_TOOLS: &[&str] = &[
    "agents_compact",
    "agents_worktree",
    "agents_stop",
    #[cfg(feature = "embed")]
    "recall_search",
];

/// A tab owns its chat state for the lifetime of the tab.
pub(crate) struct Chat {
    prompt: Entity<Prompt>,
    _prompt_submission: Subscription,
    _prompt_mode: Subscription,
    _prompt_correction: Subscription,
    _prompt_skill_failed: Subscription,
    _prompt_voice: Subscription,
    _prompt_stop: Subscription,
    /// The in-flight one-shot correction of the composer's draft, if any.
    /// Held here so it means "running", and so dropping the chat drops it.
    prompt_correction: Option<gpui::Task<()>>,
    /// The flag the in-flight correction polls, so Esc can drop the request
    /// without waiting for the model answer.
    prompt_correction_cancel: Arc<AtomicBool>,
    shared_prompt: Option<Entity<Prompt>>,
    /// The folder picker opened by the pane footer's `/cwd` button.
    cwd_explorer: Option<(Entity<MiniExplorer>, Subscription)>,
    config: Arc<AgentConfig>,
    changing_worktree: bool,
    session: Session,
    /// Indexed at insertion and rebuilt when history is replaced or shifted.
    message_indices: HashMap<String, usize>,
    session_store: Option<SessionStore>,
    pending_pane_session: Option<String>,
    pane_instance_id: Option<String>,
    title_task: Option<gpui::Task<()>>,
    context: Option<Arc<ContextManagerState>>,
    transcript: std::cell::RefCell<transcript::Transcript>,
    transcript_view: Entity<transcript::View>,
    wallpaper_layer: Option<Entity<crate::app::WallpaperLayer>>,
    tool_index: tool_index::ToolIndex,
    stream_redraw: StreamRedraw,
    right_panel: right_panel::RightPanelState,
    subagents: right_panel::Subagents,
    agents: agents_split::AgentsSplit,
    coworkers: morpheus::harness::agent_coworkers::CoworkerRegistry,
    _coworker_watch: Option<gpui::Task<()>>,
    is_agent_pane: bool,
    /// Whether an Issues report created this chat or pane.
    issue_origin: bool,
    /// The chat's workspace directory, from which panes start. A pane's own
    /// `/cwd` override is applied on top of it, never written back here.
    workspace_cwd: std::path::PathBuf,
    /// This chat's `/cwd` override when it runs as an agent PANE. `None` for
    /// the main chat and for a pane still in the workspace directory.
    cwd_override: Option<std::path::PathBuf>,
    turn: Option<Turn>,
    native_restore_pending: bool,
    external_primary: Option<agent_loop::PrimaryExternalConnection>,
    external_primary_snapshot: Option<agent_loop::PrimaryExternalSnapshot>,
    external_primary_snapshot_loading: Option<agent_loop::PrimarySnapshotKey>,
    queue: queue::Queue,
    /// Station for this chat's turns (`/stations`). Starts from the global
    /// default; remote execution is not available yet and fails explicitly.
    station: String,
    compaction: Option<Compaction>,
    /// Session id of a background Issues turn; its output is appended to the
    /// matching log file when the turn ends.
    background_issue_log: Option<String>,
    next_approval: u64,
    pane_attention: HashMap<gpui::EntityId, Attention>,
    permission_focus: FocusHandle,
    native_question_return_focus: Option<FocusHandle>,
    #[cfg(feature = "speak")]
    speech: speech::Speech,
    voice: voice::Voice,
}

impl Chat {
    pub(crate) fn new(config: Arc<AgentConfig>, cx: &mut Context<Self>) -> Self {
        Self::with_prompt(config, false, cx)
    }

    fn new_agent_pane(
        config: Arc<AgentConfig>,
        coworkers: morpheus::harness::agent_coworkers::CoworkerRegistry,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut chat = Self::with_prompt(config, true, cx);
        chat.pane_instance_id = Some(agents_split::pane_instance_id(cx.entity_id()));
        chat.coworkers = coworkers;
        chat
    }

    fn with_prompt(config: Arc<AgentConfig>, is_agent_pane: bool, cx: &mut Context<Self>) -> Self {
        cx.on_release(|chat, _| {
            if chat.turn.is_some() {
                chat.persist(None);
            }
        })
        .detach();
        let owner = cx.entity();
        let transcript_view = cx.new(|cx| {
            cx.observe(&owner, |_, _, cx| cx.notify()).detach();
            transcript::View::new(owner.downgrade(), cx)
        });
        let chat = cx.weak_entity();
        let status_owner = chat.clone();
        let skills_config = config.skills_config.clone();
        let skills_cwd = config.cwd.clone();
        let prompt = cx.new(|cx| {
            let prompt = if is_agent_pane {
                let history = chat.clone();
                Prompt::agent(config.initial_mode, false, cx).with_input_history(move |cx| {
                    history
                        .read_with(cx, |chat, _| chat.input_history())
                        .unwrap_or_default()
                })
            } else {
                let mut prompt = Prompt::new(cx);
                let mode = Setup::load()
                    .persisted_mode()
                    .unwrap_or(config.initial_mode);
                prompt.set_initial_mode(mode);
                let history = chat.clone();
                prompt
                    .with_model_label(move |agent, cx| {
                        chat.read_with(cx, |chat, cx| chat.prompt_model_label(agent, cx))
                            .unwrap_or_default()
                    })
                    .with_input_history(move |cx| {
                        history
                            .read_with(cx, |chat, _| chat.input_history())
                            .unwrap_or_default()
                    })
                    .with_image_attachments()
            };
            prompt
                .with_skills(skills_config, skills_cwd)
                .with_turn_status(move |agent, cx| {
                    status_owner
                        .read_with(cx, |chat, cx| {
                            let theme = theme::current(cx);
                            match agent {
                                Some(id) => chat
                                    .agents
                                    .panes
                                    .iter()
                                    .find(|pane| pane.id() == id)?
                                    .prompt_status(theme, cx),
                                None => chat.prompt_status(theme),
                            }
                        })
                        .ok()
                        .flatten()
                })
        });
        let prompt_submission = cx.subscribe(&prompt, |chat, _, Submitted(text, delivery), cx| {
            if let Some(id) = chat.focused_chat_agent(cx).map(|pane| pane.id()) {
                let mode = chat.prompt.read(cx).mode();
                // A pane accepts the same attachments the main agent does; a
                // command turn is text-only either way.
                let images = if mode == morpheus::harness::Mode::Command {
                    Vec::new()
                } else {
                    chat.prompt.update(cx, |prompt, _| prompt.take_images())
                };
                chat.record_input_history(text);
                if let Some(pane) = chat.agents.panes.iter().find(|pane| pane.id() == id) {
                    pane.submit(text, mode, images, *delivery, None, cx);
                }
            } else {
                let images = if chat.prompt.read(cx).main_mode() == morpheus::harness::Mode::Command
                {
                    Vec::new()
                } else {
                    chat.prompt.update(cx, |prompt, _| prompt.take_images())
                };
                chat.submit(text.clone(), images, *delivery, cx);
            }
        });
        let prompt_mode = cx.subscribe(&prompt, |chat, _, _: &ModeChanged, cx| {
            if chat.session.execution.primary_mode.is_some() {
                let mode = chat.prompt.read(cx).main_mode();
                if chat.session.execution.primary_mode != Some(mode) {
                    chat.session.execution.primary_mode = Some(mode);
                    chat.persist(None);
                }
            }
            chat.persist_panes(cx);
            chat.refresh_native_commands(cx);
        });
        let prompt_correction = cx.subscribe(&prompt, |chat, _, _: &CorrectRequested, cx| {
            chat.correct_prompt(cx);
        });
        let prompt_skill_failed = cx.subscribe(&prompt, |chat, _, SkillFailed(error), cx| {
            chat.toast(
                Toast::new(format!("Skill: {error}"), ToastVariant::Warning)
                    .title("Skill")
                    .duration(std::time::Duration::from_secs(4)),
                cx,
            );
        });
        let prompt_voice = cx.subscribe(&prompt, |chat, _, _: &VoiceToggleRequested, cx| {
            chat.toggle_voice(cx);
        });
        let prompt_stop = cx.subscribe(&prompt, |chat, _, _: &StopRequested, cx| {
            chat.stop_prompt_owner(cx);
        });
        let coworkers = morpheus::harness::agent_coworkers::CoworkerRegistry::default();
        let coworker_watch = (!is_agent_pane).then(|| Self::watch_coworkers(coworkers.clone(), cx));
        Self {
            prompt,
            _prompt_submission: prompt_submission,
            _prompt_mode: prompt_mode,
            _prompt_correction: prompt_correction,
            _prompt_skill_failed: prompt_skill_failed,
            _prompt_voice: prompt_voice,
            _prompt_stop: prompt_stop,
            prompt_correction: None,
            prompt_correction_cancel: Arc::new(AtomicBool::new(false)),
            shared_prompt: None,
            cwd_explorer: None,
            workspace_cwd: std::path::PathBuf::from(&config.cwd),
            cwd_override: None,
            config,
            changing_worktree: false,
            session: history::empty_session(cx.entity_id()),
            message_indices: HashMap::new(),
            session_store: None,
            pending_pane_session: None,
            pane_instance_id: None,
            title_task: None,
            context: None,
            transcript: std::cell::RefCell::default(),
            transcript_view,
            wallpaper_layer: (!is_agent_pane).then(|| cx.new(crate::app::WallpaperLayer::new)),
            tool_index: tool_index::ToolIndex::default(),
            stream_redraw: StreamRedraw::default(),
            right_panel: right_panel::RightPanelState::new(cx),
            subagents: right_panel::Subagents::default(),
            agents: agents_split::AgentsSplit::default(),
            coworkers,
            _coworker_watch: coworker_watch,
            is_agent_pane,
            issue_origin: false,
            turn: None,
            native_restore_pending: false,
            external_primary: None,
            external_primary_snapshot: None,
            external_primary_snapshot_loading: None,
            queue: queue::Queue::default(),
            station: morpheus::setup::Setup::load().stations.default,
            compaction: None,
            background_issue_log: None,
            next_approval: 0,
            pane_attention: HashMap::new(),
            permission_focus: cx.focus_handle().tab_stop(true),
            native_question_return_focus: None,
            #[cfg(feature = "speak")]
            speech: speech::Speech::default(),
            voice: voice::Voice::default(),
        }
    }

    pub(crate) fn wallpaper_viewport(&self, cx: &App) -> Option<Rc<Cell<Size<Pixels>>>> {
        self.wallpaper_layer
            .as_ref()
            .map(|layer| layer.read(cx).viewport())
    }

    /// The composer that owns typing in this chat: the shared band in split
    /// mode, the chat's own prompt otherwise.
    pub(super) fn composer(&self) -> &Entity<Prompt> {
        self.shared_prompt.as_ref().unwrap_or(&self.prompt)
    }

    /// PageUp/PageDown scroll the conversation from the composer too: the TUI
    /// keeps them out of the prompt's editing keys, so they never reach the
    /// transcript's own focus there.
    fn page_conversation(
        &self,
        event: &gpui::KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.modifiers != gpui::Modifiers::none() {
            return false;
        }
        let step = match event.keystroke.key.as_str() {
            "pageup" => transcript::ScrollStep::PageUp,
            "pagedown" => transcript::ScrollStep::PageDown,
            _ => return false,
        };
        if !self.composer().read(cx).is_focused(window) {
            return false;
        }
        self.transcript.borrow().scroll(step);
        cx.notify();
        true
    }

    /// Whether a composer owns the keyboard: the chat's own, or one of its
    /// panes'. Chat-wide chords stand back while it does.
    pub(super) fn composer_focused(&self, window: &Window, cx: &App) -> bool {
        self.composer().read(cx).is_focused(window)
            || self
                .agents
                .panes
                .iter()
                .any(|pane| pane.prompt(cx).read(cx).is_focused(window))
    }

    pub(crate) fn prompt_focus_handle(&self, cx: &App) -> FocusHandle {
        if self.agents.zoomed
            && let Some(pane) = self.agents.selected()
        {
            pane.focus_handle(cx)
        } else {
            self.shared_prompt
                .as_ref()
                .unwrap_or(&self.prompt)
                .read(cx)
                .focus_handle(cx)
        }
    }

    fn focus_prompt(&self, window: &mut Window, cx: &mut App) {
        self.prompt_focus_handle(cx).focus(window, cx);
    }

    pub(crate) fn toggle_right_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.right_panel_open(window);
        if self.agents.zoomed && !right_panel::fits(window) {
            self.agents.set_zoomed(false, cx);
        }
        self.right_panel.visibility = Some(!visible);
        if visible {
            self.focus_prompt(window, cx);
        } else if !right_panel::fits(window) {
            self.right_panel.focus.focus(window, cx);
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
            self.agents.set_zoomed(false, cx);
        }
        match view {
            PanelView::Bash => &self.right_panel.bash_focus,
            PanelView::Subagents => &self.right_panel.subagent_focus,
            _ => &self.right_panel.focus,
        }
        .focus(window, cx);
        cx.notify();
    }

    fn interrupt_focused_agent(
        &mut self,
        dismiss_commands: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.right_panel.agent_focus.contains_focused(window, cx) {
            let Some(pane) = self.agents.selected().filter(|pane| pane.is_busy(cx)) else {
                return false;
            };
            pane.stop(cx);
            pane.focus(window, cx);
            return true;
        }
        if let Some(agent) = self.agents.chat.focused_agent(window, cx) {
            self.set_prompt_owner(agent, cx);
        } else if self.agents.zoomed || !self.prompt.read(cx).is_focused(window) {
            return false;
        }

        if dismiss_commands && self.dismiss_commands(cx) {
            return true;
        }
        if self.stop_prompt_owner(cx) || dismiss_commands {
            self.focus_prompt(window, cx);
            return true;
        }
        false
    }

    fn panel_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(pane) = self.focused_chat_agent(cx) {
            let dismissed = match pane {
                agents_split::AgentPane::Morpheus(pane) => pane
                    .clone()
                    .update(cx, |pane, cx| pane.dismiss_queue(window, cx)),
                agents_split::AgentPane::External(pane) => pane
                    .clone()
                    .update(cx, |pane, cx| pane.dismiss_queue(window, cx)),
            };
            if dismissed {
                return true;
            }
        }
        if self.dismiss_queue(window, cx) {
            return true;
        }
        if let Some(prompt) = self
            .agents
            .panes
            .iter()
            .map(|pane| pane.prompt(cx))
            .find(|prompt| prompt.read(cx).is_focused(window))
            .cloned()
            && prompt.update(cx, |prompt, cx| prompt.dismiss_commands(cx))
        {
            return true;
        }
        if self.interrupt_focused_agent(true, window, cx) {
            return true;
        }
        if self.agents.zoomed {
            self.toggle_agent_zoom(window, cx);
        } else if self.right_panel.subagent_focus.contains_focused(window, cx)
            && self.right_panel.subagent_selection.take().is_some()
        {
            self.right_panel.subagent_focus.focus(window, cx);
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
        let prompt = self
            .agents
            .panes
            .iter()
            .map(|pane| pane.prompt(cx))
            .find(|prompt| prompt.read(cx).is_focused(window))
            .unwrap_or(&self.prompt)
            .clone();
        prompt.update(cx, |prompt, cx| prompt.toggle_commands(window, cx));
    }

    pub(crate) fn morpheus_pane(&self, id: EntityId) -> Option<Entity<Chat>> {
        self.agents.panes.iter().find_map(|pane| match pane {
            agents_split::AgentPane::Morpheus(chat) if chat.entity_id() == id => Some(chat.clone()),
            _ => None,
        })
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
        self.shared_prompt
            .as_ref()
            .unwrap_or(&self.prompt)
            .update(cx, |prompt, cx| {
                prompt.open_models(current, base_urls, window, cx)
            });
    }

    pub(crate) fn primary_harness(&self) -> &morpheus::session::execution::PrimaryHarness {
        &self.session.execution.primary_harness
    }

    fn primary_agent_name(&self, mode: Mode) -> Option<&str> {
        match self.primary_harness() {
            morpheus::session::execution::PrimaryHarness::External { agent, .. }
                if !self.is_agent_pane && mode != Mode::Command =>
            {
                Some(agent)
            }
            _ => None,
        }
    }

    pub(crate) fn primary_config_option(
        &self,
        target: morpheus::coordinator::turn::ConfigTarget,
    ) -> Option<morpheus_agents::events::AgentConfigOption> {
        let mut option =
            morpheus::coordinator::turn::match_option(&self.primary_metadata()?.options, target)?
                .clone();
        if option.values.is_empty() {
            return None;
        }
        if let Some((_, current)) = self
            .session
            .execution
            .primary_config_picks(std::path::Path::new(&self.config.cwd))
            .into_iter()
            .find(|(id, _)| id == &option.id)
        {
            option.current = current;
        }
        Some(option)
    }

    pub(crate) fn primary_model_option(
        &self,
    ) -> Option<morpheus_agents::events::AgentConfigOption> {
        self.primary_config_option(morpheus::coordinator::turn::ConfigTarget::ByCategory(
            "model",
        ))
    }

    pub(crate) fn select_primary_model(
        &mut self,
        id: &str,
        value: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.select_primary_config(id, value, cx)
    }

    pub(crate) fn select_primary_config(
        &mut self,
        id: &str,
        value: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let metadata = self.primary_metadata();
        let is_model = metadata.as_ref().is_some_and(|metadata| {
            morpheus::coordinator::turn::model_option_id(&metadata.options) == Some(id)
        });
        if self.is_busy() {
            let message = if is_model {
                "Finish the turn before changing the external model."
            } else {
                "Finish the turn before changing external settings."
            };
            return Err(message.into());
        }
        let valid = metadata.is_some_and(|metadata| {
            metadata.options.iter().any(|option| {
                option.id == id && option.values.iter().any(|item| item.value == value)
            })
        });
        if !valid {
            let message = if is_model {
                "The external model choices changed. Reopen /models."
            } else {
                "The external harness choices changed. Reopen the command."
            };
            return Err(message.into());
        }
        if !self.session.execution.select_primary_config(
            std::path::Path::new(&self.config.cwd),
            id.to_owned(),
            value.to_owned(),
        ) {
            return Err(if is_model {
                "The external session is unavailable. Start a turn and reopen /models."
            } else {
                "The external session is unavailable. Start a turn and reopen the command."
            }
            .into());
        }
        self.persist(None);
        cx.notify();
        Ok(())
    }

    pub(crate) fn native_history_binding(
        &self,
        source: morpheus::session::native_history::Source,
        workspace: &std::path::Path,
    ) -> Option<&str> {
        (morpheus::session::native_history::Source::for_session_id(self.session_id())
            == Some(source)
            && self.primary_harness() == &source.harness())
            .then(|| self.session.execution.primary_binding(workspace))
            .flatten()
    }

    pub(crate) fn can_switch_primary_harness(&self) -> Result<(), &'static str> {
        if self.is_busy() || !self.queue.is_empty() {
            return Err("Finish the turn and queued prompts before changing harness.");
        }
        Ok(())
    }

    pub(crate) fn select_primary_harness(
        &mut self,
        harness: morpheus::session::execution::PrimaryHarness,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        self.can_switch_primary_harness()?;
        if self.session.execution.primary_harness != harness {
            if !self.claim_session(cx) {
                return Err("Could not open the session.");
            }
            self.external_primary = None;
            let external = harness != morpheus::session::execution::PrimaryHarness::Morpheus;
            self.session.execution.primary_harness = harness;
            self.session.execution.primary_mode = Some(
                self.prompt
                    .update(cx, |prompt, _| prompt.set_primary_harness(external, None)),
            );
            self.persist(None);
            self.sync_coworkers(cx);
            self.refresh_native_commands(cx);
            cx.notify();
        }
        Ok(())
    }

    fn dismiss_commands(&self, cx: &mut Context<Self>) -> bool {
        self.prompt
            .update(cx, |prompt, cx| prompt.dismiss_commands(cx))
    }

    fn stop_prompt_owner(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(pane) = self.focused_chat_agent(cx) {
            if !pane.is_busy(cx) {
                return false;
            }
            pane.stop(cx);
        } else if self.is_busy() {
            self.stop(cx);
        } else {
            return false;
        }
        true
    }

    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.dismiss_commands(cx) {
            self.stop_prompt_owner(cx);
        }
    }

    fn submit(
        &mut self,
        text: String,
        images: Vec<Vec<u8>>,
        delivery: Delivery,
        cx: &mut Context<Self>,
    ) {
        let mode = self.prompt.read(cx).main_mode();
        self.submit_turn(text, images, mode, delivery, None, cx);
    }

    pub(crate) fn station(&self) -> &str {
        &self.station
    }

    pub(crate) fn set_station(&mut self, id: String, cx: &mut Context<Self>) {
        if !morpheus::setup::Setup::load()
            .stations
            .remote
            .iter()
            .any(|station| station.id == id)
            && id != morpheus::setup::stations::LOCAL_STATION
        {
            self.toast(
                Toast::new(
                    "The station is no longer configured.",
                    ToastVariant::Warning,
                )
                .title("Station")
                .duration(std::time::Duration::from_secs(4)),
                cx,
            );
            return;
        }
        self.station = id;
        self.pump_queue(cx);
        cx.notify();
    }

    pub(crate) fn remote_station_message(&self) -> Option<String> {
        Self::remote_station_message_for_station(&self.station)
    }

    pub(crate) fn remote_station_message_for_station(station: &str) -> Option<String> {
        if station == morpheus::setup::stations::LOCAL_STATION {
            return None;
        }
        let setup = morpheus::setup::Setup::load();
        let label = setup
            .stations
            .remote
            .iter()
            .find(|candidate| candidate.id == station)
            .map_or(station, |candidate| candidate.label.as_str());
        Some(format!(
            "Remote station “{label}” cannot run turns yet. Pick the local station with /stations."
        ))
    }

    fn reject_remote_submission(
        &mut self,
        message: String,
        text: String,
        images: Vec<Vec<u8>>,
        mode: Mode,
        cx: &mut Context<Self>,
    ) {
        let prompt = self
            .shared_prompt
            .as_ref()
            .cloned()
            .unwrap_or_else(|| self.prompt.clone());
        let occupied = {
            let prompt = prompt.read(cx);
            // Command turns never consume attachments, so images still in
            // the composer belong to the retained draft and must not block
            // restoring the rejected command text beside them.
            !prompt.value().is_empty()
                || (mode != Mode::Command && prompt.has_images())
        };
        let message = if occupied {
            format!(
                "{message} The rejected message was not restored because the composer already has a draft."
            )
        } else {
            prompt.update(cx, |prompt, cx| {
                prompt.restore_submission(text, images, cx);
            });
            message
        };
        self.toast(
            Toast::new(message, ToastVariant::Warning)
                .title("Station")
                .duration(std::time::Duration::from_secs(5)),
            cx,
        );
    }

    fn submit_turn(
        &mut self,
        text: String,
        images: Vec<Vec<u8>>,
        mode: Mode,
        delivery: Delivery,
        coworker: Option<coworkers::DelegatedTurn>,
        cx: &mut Context<Self>,
    ) {
        if text.trim().is_empty() && images.is_empty() {
            return;
        }
        if let Some(message) = self.remote_station_message() {
            if let Some(coworker) = coworker {
                coworker.complete(coworkers::morpheus_report(
                    None,
                    Some(message.as_str()),
                    false,
                ));
            } else {
                self.reject_remote_submission(message, text, images, mode, cx);
            }
            return;
        }
        if self.native_restore_pending && coworker.is_none() {
            let prompt = self
                .shared_prompt
                .as_ref()
                .cloned()
                .unwrap_or_else(|| self.prompt.clone());
            prompt.update(cx, |prompt, cx| {
                prompt.restore_submission(text, images, cx);
            });
            self.toast(
                Toast::new(
                    "Wait for the snapshot restore to finish.",
                    ToastVariant::Warning,
                )
                .title("Restore snapshot")
                .duration(std::time::Duration::from_secs(4)),
                cx,
            );
            return;
        }
        if coworker.is_none() && (self.can_queue() || self.queue.deferred()) {
            self.enqueue(text, images, mode, delivery, cx);
        } else if !self.is_busy() {
            self.start_submission(text, images, mode, coworker, cx);
        }
    }

    fn start_submission(
        &mut self,
        text: String,
        images: Vec<Vec<u8>>,
        mode: Mode,
        coworker: Option<coworkers::DelegatedTurn>,
        cx: &mut Context<Self>,
    ) {
        if let Some(message) = self.remote_station_message() {
            if let Some(coworker) = coworker {
                coworker.complete(coworkers::morpheus_report(
                    None,
                    Some(message.as_str()),
                    false,
                ));
            } else {
                self.reject_remote_submission(message, text, images, mode, cx);
            }
            return;
        }
        if !self.claim_session(cx) {
            if let Some(coworker) = coworker {
                coworker.complete(coworkers::morpheus_report(
                    None,
                    Some("Could not open the pane session."),
                    false,
                ));
            } else {
                self.shared_prompt
                    .as_ref()
                    .unwrap_or(&self.prompt)
                    .update(cx, |prompt, cx| {
                        prompt.restore_submission(text, images, cx);
                    });
            }
            return;
        }
        let images: Vec<_> = images.iter().map(|png| ImageBlock::png(png)).collect();
        self.record_submission(&text, &images, cx);
        self.run_turn(
            TurnInput::Composer {
                text,
                images,
                mode,
                coworker,
            },
            cx,
        );
    }

    fn record_submission(&mut self, text: &str, images: &[ImageBlock], cx: &mut Context<Self>) {
        if self.session.title.is_empty() && !self.session.title_generated {
            self.session.title = text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(72)
                .collect();
            if !self.session.title.is_empty() {
                cx.emit(TitleChanged);
            }
        }
        let mut parts = Vec::new();
        if !text.trim().is_empty() {
            self.push_input_history(text, false);
            parts.push(Part::Text(TextPart {
                text: text.to_owned(),
                synthetic: false,
            }));
        }
        parts.extend(images.iter().map(|image| {
            Part::File(FilePart {
                filename: "image.png".to_owned(),
                mime: image.media_type.clone(),
                image_data: Some(Arc::from(image.data.as_str())),
            })
        }));
        self.push_message(Message {
            id: format!("msg-gui-{}", self.session.messages.len()),
            role: MessageRole::User,
            parts,
            created_at: now_ms(),
            agent: None,
            model: None,
        });
        self.transcript.get_mut().scroll_to_bottom();
    }

    pub(crate) fn attention(&self) -> Option<Attention> {
        let turn = self.turn.as_ref();
        resolve_attention(
            turn.is_some_and(|turn| turn.stopping),
            turn.is_some_and(|turn| turn.question.is_some()),
            turn.is_some_and(|turn| turn.approval.is_some()),
            self.pane_attention(),
        )
    }

    pub(crate) fn pane_attention(&self) -> Option<Attention> {
        if self
            .pane_attention
            .values()
            .any(|value| *value == Attention::Question)
        {
            Some(Attention::Question)
        } else if self.pane_attention.is_empty() {
            None
        } else {
            Some(Attention::Permission)
        }
    }

    fn attention_focus_handle(&self, cx: &App) -> FocusHandle {
        if let Some(turn) = &self.turn {
            if let Some(focus) = turn.question.as_ref().and_then(|form| form.first_focus(cx)) {
                return focus;
            }
            if turn.approval.is_some() {
                return self.permission_focus.clone();
            }
        }
        self.prompt_focus_handle(cx)
    }

    pub(crate) fn reveal_attention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(attention) = self.attention() else {
            return;
        };
        let own = self
            .turn
            .as_ref()
            .filter(|turn| !turn.stopping)
            .is_some_and(|turn| match attention {
                Attention::Question => turn.question.is_some(),
                Attention::Permission => turn.approval.is_some(),
            });
        if own {
            self.focus_agent_slot(0, window, cx);
            self.attention_focus_handle(cx).focus(window, cx);
        } else if let Some(id) = self
            .agents
            .panes
            .iter()
            .map(|pane| pane.id())
            .find(|id| self.pane_attention.get(id) == Some(&attention))
        {
            self.select_agent(id, window, cx);
            if let Some(pane) = self.agents.panes.iter().find(|pane| pane.id() == id) {
                pane.focus_attention(window, cx);
            }
        }
    }

    fn update_pane_attention(
        &mut self,
        id: gpui::EntityId,
        pending: Option<Attention>,
        cx: &mut Context<Self>,
    ) {
        let previous = match pending {
            Some(attention) => self.pane_attention.insert(id, attention),
            None => self.pane_attention.remove(&id),
        };
        if previous != pending {
            cx.emit(AttentionChanged);
            cx.notify();
        }
    }

    /// Durable prompt history for the composer, oldest first. Older sessions
    /// recorded before the durable list existed fall back to their user
    /// transcript messages.
    pub(super) fn input_history(&self) -> Vec<String> {
        if !self.session.input_history.is_empty() {
            return self.session.input_history.clone();
        }
        self.session
            .messages
            .iter()
            .filter(|message| message.role == MessageRole::User)
            .map(|message| {
                message
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        Part::Text(part) => Some(part.text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect()
    }

    fn push_input_history(&mut self, text: &str, persist: bool) {
        if text.trim().is_empty() {
            return;
        }
        if self.session.input_history.is_empty() {
            let seed = self.input_history();
            self.session.input_history = seed;
        }
        self.session.input_history.push(text.to_owned());
        if persist && let Some(store) = &self.session_store {
            store.save_session(&self.session);
        }
    }

    /// Record a prompt sent to an agent pane or a delegated chat pane in the
    /// chat's own history, so it survives a restart and feeds the composer's
    /// ↑/↓ history.
    pub(super) fn record_input_history(&mut self, text: &str) {
        self.push_input_history(text, true);
    }

    pub(crate) fn title(&self) -> &str {
        &self.session.title
    }

    pub(crate) fn rename(&mut self, title: String, cx: &mut Context<Self>) {
        self.title_task = None;
        self.session.title = title;
        self.session.title_generated = true;
        if let Some(store) = &self.session_store {
            store.update_title(&self.session.id, &self.session.title);
        }
        cx.emit(TitleChanged);
        cx.notify();
    }

    pub(crate) fn tool_call_mode(&self) -> ToolCallMode {
        self.config.tool_call_mode
    }

    /// Hand a transient notification to the desktop overlay. Errors from a
    /// turn stay in the transcript; this is for action feedback that does not
    /// belong in the conversation.
    pub(crate) fn toast(&self, toast: Toast, cx: &mut Context<Self>) {
        cx.emit(ToastRequested(toast));
    }

    pub(crate) fn refresh_config(
        &mut self,
        setup: &Setup,
        shared: &AgentConfig,
        cx: &mut Context<Self>,
    ) {
        let workspace = self
            .session
            .main_agent_worktree
            .as_ref()
            .map(|worktree| worktree.path.as_path())
            .or(self.session.execution.native_workspace());
        let mut next = workspace.map_or_else(
            || shared.clone(),
            |workspace| AgentConfig::from_setup(setup, &workspace.to_string_lossy()),
        );
        // A pane's own `/cwd` override survives a settings reload: the
        // workspace is recorded, then the override is re-applied on top.
        self.workspace_cwd = std::path::PathBuf::from(&next.cwd);
        if let Some(cwd) = &self.cwd_override {
            next.cwd = cwd.to_string_lossy().into_owned();
        }
        let next = next;
        let config = &self.config;
        let workspace_changed = config.cwd != next.cwd;
        self.config = Arc::new(AgentConfig {
            provider: config.provider.clone(),
            model: config.model.clone(),
            reasoning: config.reasoning.clone(),
            base_url: next.local_base_urls.get(&config.provider).cloned(),
            ..next
        });
        let skills_config = self.config.skills_config.clone();
        let skills_cwd = self.config.cwd.clone();
        self.prompt.update(cx, |prompt, cx| {
            if workspace_changed {
                prompt.cancel_pending_catalog();
            }
            prompt.refresh_skills(skills_config, skills_cwd, cx);
        });
        self.agents.update_workspace(&Arc::new(shared.clone()), cx);
        if workspace_changed {
            self.refresh_native_commands(cx);
        }
        self.sync_coworkers(cx);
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

    /// Cycle the active model's reasoning effort (Ctrl+R), the same walk the
    /// reasoning dialog of `/models` offers, and say where it landed - the GUI
    /// shows no reasoning indicator of its own.
    pub(crate) fn cycle_reasoning(&mut self, cx: &mut Context<Self>) {
        let model = self.config.model.clone().unwrap_or_default();
        let levels = if model == "auto" {
            morpheus::config::auto_reasoning_levels()
        } else if morpheus::config::model_supports_reasoning(&model) {
            morpheus::config::model_reasoning_levels(&model)
        } else {
            return;
        };
        if levels.len() <= 1 {
            return;
        }
        let current = self.reasoning().unwrap_or("default").to_owned();
        let start = levels.iter().position(|level| *level == current).unwrap_or(0);
        let next = levels[(start + 1) % levels.len()].clone();
        let entry = ModelEntry {
            provider: self.config.provider.clone(),
            model,
        };
        let reasoning = (next != "default").then(|| next.clone());
        self.apply_model(&entry, reasoning, cx);
        self.toast(
            Toast::new(format!("Reasoning effort: {next}"), ToastVariant::Info).title("Models"),
            cx,
        );
    }

    pub(crate) fn apply_model(
        &mut self,
        model: &ModelEntry,
        reasoning: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.is_agent_pane && !self.is_busy() && !self.claim_session(cx) {
            return;
        }
        let config = Arc::make_mut(&mut self.config);
        config.model = Some(model.model.clone());
        config.reasoning = reasoning;
        if !model.provider.is_empty() {
            config.base_url = config.local_base_urls.get(&model.provider).cloned();
            config.provider.clone_from(&model.provider);
        }
        if !self.is_busy() {
            if self.is_agent_pane {
                self.session.provider = Some(self.config.provider.clone());
                self.session.model.clone_from(&self.config.model);
                self.session.reasoning.clone_from(&self.config.reasoning);
                if let Some(store) = &self.session_store {
                    store.save_session_async(&self.session);
                }
            } else {
                self.persist(None);
            }
        }
        cx.notify();
    }

    pub(crate) fn worktree(&self) -> Option<&PaneWorktree> {
        self.session.main_agent_worktree.as_ref()
    }

    pub(crate) fn cwd(&self) -> &str {
        &self.config.cwd
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.turn.is_some() || self.compaction.is_some() || self.changing_worktree
    }

    pub(crate) fn begin_native_restore(&mut self, cx: &mut Context<Self>) -> bool {
        if self.native_restore_pending {
            return false;
        }
        self.native_restore_pending = true;
        cx.notify();
        true
    }

    pub(crate) fn cancel_native_restore(&mut self, cx: &mut Context<Self>) {
        self.native_restore_pending = false;
        cx.notify();
    }

    pub(super) fn status_label(&self) -> &'static str {
        match self.turn.as_ref() {
            Some(turn) if turn.stopping => "Stopping…",
            Some(turn) if turn.question.is_some() => "Needs answer",
            Some(turn) if turn.approval.is_some() => "Needs approval",
            Some(_) => "Running",
            None if self.is_busy() => "Working…",
            None => "Ready",
        }
    }

    pub(super) fn primary_agent_label(&self, cx: &App) -> &str {
        let mode = self.prompt.read(cx).main_mode();
        self.primary_agent_name(mode).unwrap_or("Morpheus")
    }

    pub(crate) fn set_worktree_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.changing_worktree = busy;
        self.prompt
            .update(cx, |prompt, cx| prompt.set_busy(busy, cx));
        if !busy {
            self.pump_queue(cx);
        }
        cx.notify();
    }

    pub(crate) fn set_worktree(
        &mut self,
        worktree: Option<PaneWorktree>,
        setup: &Setup,
        shared: &AgentConfig,
        cx: &mut Context<Self>,
    ) {
        let previous = std::path::PathBuf::from(self.cwd());
        self.session.main_agent_worktree = worktree;
        self.refresh_config(setup, shared, cx);
        if !self.is_agent_pane {
            let target = std::path::PathBuf::from(self.cwd());
            if morpheus::session::rewind::prepare_external_workspace_move(
                &mut self.session,
                &previous,
                &target,
            ) {
                self.external_primary = None;
            }
        }
        self.persist(None);
    }

    pub(crate) fn worktree_target(
        &self,
        pane: Option<EntityId>,
        cx: &App,
    ) -> Option<(std::path::PathBuf, bool, bool)> {
        match pane {
            None => Some((self.cwd().into(), self.is_busy(), self.worktree().is_some())),
            Some(id) => self
                .agents
                .panes
                .iter()
                .find(|pane| pane.id() == id)
                .map(|pane| (pane.cwd(cx), pane.is_busy(cx), pane.worktree(cx).is_some())),
        }
    }

    pub(crate) fn worktree_in_use(
        &self,
        path: &std::path::Path,
        skip_chat: bool,
        skip_pane: Option<EntityId>,
        cx: &App,
    ) -> bool {
        use morpheus::git::worktree::same_path;
        (!skip_chat && same_path(std::path::Path::new(self.cwd()), path))
            || self
                .agents
                .panes
                .iter()
                .any(|pane| Some(pane.id()) != skip_pane && same_path(&pane.cwd(cx), path))
    }

    pub(crate) fn set_target_worktree_busy(
        &mut self,
        pane: Option<EntityId>,
        busy: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = pane {
            if let Some(pane) = self.agents.panes.iter().find(|pane| pane.id() == id) {
                pane.set_worktree_busy(busy, cx);
            }
        } else {
            self.set_worktree_busy(busy, cx);
        }
    }

    pub(crate) fn set_target_worktree(
        &mut self,
        pane: Option<EntityId>,
        worktree: Option<PaneWorktree>,
        config: &AgentConfig,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = pane {
            if let Some(pane) = self.agents.panes.iter().find(|pane| pane.id() == id) {
                pane.set_worktree(worktree, cx);
                self.persist_panes(cx);
            }
        } else {
            self.set_worktree(worktree, &Setup::load(), config, cx);
        }
    }

    /// Adopt a new shared workspace config without dropping this pane's own
    /// `/cwd` override (used when the desktop rebuilds every pane's config).
    pub(crate) fn apply_workspace(&mut self, config: &Arc<AgentConfig>) {
        self.workspace_cwd = std::path::PathBuf::from(&config.cwd);
        let mut next = (**config).clone();
        next.provider.clone_from(&self.config.provider);
        next.model.clone_from(&self.config.model);
        next.reasoning.clone_from(&self.config.reasoning);
        next.base_url = next.local_base_urls.get(&next.provider).cloned();
        self.config = Arc::new(next);
        self.refresh_pane_cwd();
    }

    /// Open the folder picker for the agent pane that owns the shared prompt.
    /// Picking a folder applies it as that pane's `/cwd`, the same path the
    /// typed command takes.
    pub(super) fn open_cwd_explorer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(start) = self.focused_chat_agent(cx).map(|pane| pane.cwd(cx)) else {
            return;
        };
        let explorer = cx.new(|cx| MiniExplorer::new(start, cx));
        let events = cx.subscribe_in(
            &explorer,
            window,
            |chat, _, event, window, cx| match event {
                ExplorerEvent::Picked(path) => {
                    let id = chat.focused_chat_agent(cx).map(|pane| pane.id());
                    chat.close_cwd_explorer(window, cx);
                    if let Some(id) = id {
                        let path = path.to_string_lossy().into_owned();
                        chat.set_focused_pane_cwd(Some(id), &path, cx);
                    }
                }
                ExplorerEvent::Dismissed => chat.close_cwd_explorer(window, cx),
            },
        );
        explorer.read(cx).focus_handle(cx).focus(window, cx);
        self.cwd_explorer = Some((explorer, events));
        cx.notify();
    }

    pub(super) fn close_cwd_explorer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cwd_explorer.take().is_some() {
            self.focus_prompt(window, cx);
            cx.notify();
        }
    }

    /// `/cwd` on the agent pane that currently owns the shared prompt. The
    /// main agent is not a pane: with no target this explains instead of
    /// moving the chat's own directory (which only `/worktree` can do).
    pub(crate) fn set_focused_pane_cwd(
        &mut self,
        pane: Option<EntityId>,
        args: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = pane else {
            self.toast(
                Toast::new(
                    "Only agent panes have their own working directory - focus a pane first. \
                     Use /worktree for the main agent.",
                    ToastVariant::Warning,
                )
                .title("Working directory")
                .duration(std::time::Duration::from_secs(5)),
                cx,
            );
            return;
        };
        self.set_pane_cwd(id, args, cx);
        self.persist_panes(cx);
    }

    /// Apply a `/cwd` tail to one pane (by entity id). The pane's own base
    /// directory resolves a relative path, so `/cwd ../other` is relative to
    /// where the pane is now, not to the workspace.
    pub(crate) fn set_pane_cwd(&mut self, id: EntityId, args: &str, cx: &mut Context<Self>) {
        let Some(pane) = self.agents.panes.iter().find(|pane| pane.id() == id) else {
            return;
        };
        let outcome = pane.apply_cwd_command(args, cx);

        let (message, variant) = match outcome {
            Ok(message) => (message, ToastVariant::Info),
            Err(message) => (message, ToastVariant::Error),
        };
        self.toast(
            Toast::new(message, variant)
                .title("Working directory")
                .duration(std::time::Duration::from_secs(6)),
            cx,
        );
    }

    /// Apply one `/cwd` tail to THIS chat when it runs as an agent pane,
    /// returning the outcome line. Relative paths resolve against the pane's
    /// current directory, like the TUI's command.
    fn apply_cwd_command(&mut self, args: &str, cx: &mut Context<Self>) -> Result<String, String> {
        use morpheus::agent_cwd::{CwdCommand, display, parse_command, resolve};

        let base = std::path::PathBuf::from(self.cwd());
        match parse_command(Some(args)) {
            CwdCommand::Show => Ok(format!("cwd: {}", display(&base))),
            CwdCommand::Reset => {
                if self.cwd_override.is_none() {
                    return Ok(format!("cwd: {} (no override)", display(&base)));
                }
                self.set_cwd_override(None, cx)?;
                Ok(format!(
                    "cwd: {}",
                    display(std::path::Path::new(self.cwd()))
                ))
            }
            CwdCommand::Set(raw) => {
                let path = resolve(&raw, &base)?;
                self.set_cwd_override(Some(path), cx)?;
                Ok(format!(
                    "cwd: {}",
                    display(std::path::Path::new(self.cwd()))
                ))
            }
        }
    }

    /// Bind (or clear) this chat's pane-level `/cwd` override. Refused while
    /// the pane is working: changing the workspace under a live turn would
    /// leave the stream reporting a directory it no longer runs in.
    pub(crate) fn set_cwd_override(
        &mut self,
        cwd: Option<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.is_busy() {
            return Err("The pane is working - run /cwd between messages.".to_string());
        }
        if let Some(workspace) = self.session.execution.native_workspace()
            && cwd
                .as_deref()
                .is_some_and(|path| !morpheus::git::worktree::same_path(path, workspace))
        {
            return Err("This native session belongs to its original workspace.".into());
        }
        self.cwd_override = cwd;
        self.refresh_pane_cwd();
        cx.notify();
        Ok(())
    }

    fn refresh_pane_cwd(&mut self) {
        let next = self
            .cwd_override
            .as_ref()
            .or_else(|| {
                self.session
                    .main_agent_worktree
                    .as_ref()
                    .map(|tree| &tree.path)
            })
            .unwrap_or(&self.workspace_cwd);
        Arc::make_mut(&mut self.config).cwd = next.to_string_lossy().into_owned();
    }

    fn message_index(&self, id: &str) -> Option<usize> {
        self.message_indices.get(id).copied()
    }

    #[cfg(feature = "speak")]
    fn invalidate_transcript_message(&mut self, id: &str) {
        if let Some(index) = self.message_index(id) {
            self.transcript.get_mut().invalidate(index);
        }
    }

    fn index_message(&mut self, index: usize) {
        self.message_indices
            .entry(self.session.messages[index].id.clone())
            .or_insert(index);
    }

    fn rebuild_message_indices(&mut self) {
        self.message_indices.clear();
        for index in 0..self.session.messages.len() {
            self.index_message(index);
        }
        self.tool_index = tool_index::ToolIndex::new(&self.session.messages);
    }

    fn reset_transcript(&mut self) {
        self.transcript.get_mut().reset();
        self.rebuild_message_indices();
    }

    fn push_message(&mut self, message: Message) {
        let index = self.session.messages.len();
        self.session.messages.push(message);
        self.index_message(index);
    }

    fn push_text(&mut self, role: MessageRole, text: String) {
        self.push_message(text_message(
            format!("msg-gui-{}", self.session.messages.len()),
            role,
            text,
        ));
    }

    fn error(&mut self, error: String) {
        self.push_message(text_message(
            format!("msg-err-gui-{}", self.session.messages.len()),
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

fn composer_frame(compact: bool, content: impl FnOnce(Div) -> Div) -> Div {
    let padding = px(if compact { 8. } else { CONTENT_PADDING });
    div()
        .flex()
        .justify_center()
        .max_h(relative(1.))
        .px(padding)
        .pb(padding)
        .child(content(
            div()
                .flex()
                .flex_col()
                .min_h_0()
                .w_full()
                .min_w_0()
                .max_w(px(CONTENT_WIDTH)),
        ))
}

impl Chat {
    fn prompt_status(&self, theme: &theme::Theme) -> Option<Div> {
        self.turn
            .as_ref()
            .map(|turn| {
                let label = if turn.stopping {
                    "Stopping…"
                } else if turn.question.is_some() {
                    "Waiting for answers"
                } else if turn.approval.is_some() {
                    "Waiting for approval"
                } else {
                    return turn_activity::status(theme, turn.activity);
                };
                tool_render::indicator(label, theme.muted, turn.stopping)
            })
            .or_else(|| {
                self.compaction
                    .as_ref()
                    .map(|_| tool_render::indicator("Compacting context…", theme.muted, true))
            })
            .or_else(|| {
                self.changing_worktree
                    .then(|| tool_render::indicator("Opening worktree…", theme.muted, true))
            })
    }
}

impl Render for Chat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self
            .native_question_return_focus
            .take()
            .is_some_and(|focus| focus.contains_focused(window, cx))
            && self.attention().is_none()
        {
            self.focus_prompt(window, cx);
        }
        let theme = *theme::current(cx);
        let attached = self.shared_prompt.is_some();
        let compact = self.is_agent_pane && !attached && !self.prompt.read(cx).agent_expanded();
        let active_prompt = self.composer().read(cx);
        let main_mode = active_prompt.main_mode();
        let owner = attached.then(|| cx.entity_id());
        let focus_prompt = !self.agents.zoomed
            && active_prompt.target() == owner
            && active_prompt.can_yield_focus(window);
        let question = self
            .turn
            .as_mut()
            .and_then(|turn| turn.question.as_mut())
            .map(|form| question::render(&theme, form, window, focus_prompt, cx));
        let approval = self.turn.as_ref().and_then(|turn| turn.approval.as_ref());
        let transcript = self
            .transcript_view
            .clone()
            .cached(div().flex_1().min_h_0().min_w_0().style().clone());
        let queue = self.render_queue(&theme, cx);
        let feedback = |footer: Div| {
            footer
                .children(queue)
                .children(question)
                .children(approval.map(|approval| {
                    let id = approval.id;
                    let view = cx.entity().downgrade();
                    permission::render(
                        theme,
                        approval,
                        &self.permission_focus,
                        move |action, _, window, cx| {
                            let _ = view.update(cx, |chat, cx| {
                                chat.approve(id, action, cx);
                                chat.focus_prompt(window, cx);
                            });
                        },
                    )
                }))
        };
        let prompt =
            if compact {
                let mode = self.prompt.read(cx).mode();
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().min_w_0().flex_1().child(self.prompt.clone()))
                    .when(cfg!(feature = "listen"), |row| {
                        row.child(crate::component::prompt::voice_button::render(
                            &theme,
                            self.voice.is_active(),
                            self.voice.is_processing(),
                            theme::mode_accent(mode, &theme),
                            cx.listener(|this, _, _, cx| this.toggle_voice(cx)),
                        ))
                    })
                    .when(self.turn.is_none() || self.can_queue(), |row| {
                        let label = if self.can_queue() {
                            "Next turn"
                        } else {
                            "Send"
                        };
                        row.child(button(&theme, "send-morpheus-pane", label).on_click(
                            cx.listener(|this, _, window, cx| {
                                this.prompt
                                    .update(cx, |prompt, cx| prompt.submit(window, cx));
                            }),
                        ))
                    })
                    .when(self.turn.is_some(), |row| {
                        row.child(
                            button(&theme, "stop-morpheus-pane", "Stop")
                                .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                        )
                    })
            } else {
                div().child(self.prompt.clone())
            };
        let brand = self.primary_agent_name(main_mode);
        let managing = !self.is_agent_pane && main_mode == Mode::Manager;
        let usage = self.primary_metadata().and_then(|metadata| metadata.usage);
        let header = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(CONTENT_PADDING))
            .pt(px(12.))
            .pb(px(4.))
            .children(brand.map(|agent| {
                crate::component::agent_logo::with_tooltip(
                    agent,
                    crate::component::agent_logo::display(&theme, agent, px(18.))
                        .id("primary-harness-logo"),
                )
            }))
            .when(self.issue_origin, |header| header.child(issue_flag(&theme)))
            .children(managing.then_some("Manager"))
            .children(usage.map(|(tokens, limit)| {
                div()
                    .text_color(theme.muted)
                    .child(format!("{tokens} / {limit} tokens"))
            }));
        let split_empty = self.agents.chat.is_empty();
        let main_docked = !split_empty && !self.agents.chat.has_main();
        let mut docked_main = None;
        let column = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            // Paint the clipped backdrop first and keep it outside the scrollable transcript.
            .children(self.wallpaper_layer.as_ref().map(|layer| {
                layer.clone().cached(div().absolute().inset_0().style().clone())
            }));
        let column = if split_empty {
            column
                .children(
                    (brand.is_some() || managing || usage.is_some() || self.issue_origin)
                        .then_some(header),
                )
                .child(transcript)
                .child(composer_frame(compact, |footer| {
                    feedback(footer).children((!attached).then_some(prompt))
                }))
        } else if main_docked {
            docked_main = Some(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(transcript)
                    .child(composer_frame(true, feedback)),
            );
            column
                .child(self.render_chat_split(&theme, div().into_any_element(), div(), cx))
                .child(composer_frame(false, |footer| footer.child(prompt)))
        } else {
            column
                .child(self.render_chat_split(
                    &theme,
                    transcript.into_any_element(),
                    composer_frame(false, feedback),
                    cx,
                ))
                .child(composer_frame(false, |footer| footer.child(prompt)))
        };
        let column = if self.is_agent_pane {
            column.into_any_element()
        } else {
            self.chat_drop_target(column, &theme, cx).into_any_element()
        };

        let sidebar_open = self.right_panel_open(window);
        let show_sidebar_during_drag = matches!(
            self.agents.chat.drag_source(cx),
            Some(split_chat::DragSource::ChatPane(_))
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
            .on_key_down(cx.listener(|chat, event: &gpui::KeyDownEvent, window, cx| {
                if chat.page_conversation(event, window, cx) {
                    cx.stop_propagation();
                    return;
                }
                let modifiers = event.keystroke.modifiers;
                if event.keystroke.key != "tab"
                    || (modifiers != gpui::Modifiers::none()
                        && modifiers
                            != (gpui::Modifiers {
                                shift: true,
                                ..gpui::Modifiers::none()
                            }))
                    || !chat.prompt.read(cx).is_focused(window)
                {
                    return;
                }
                if let Some(pane) = chat.focused_chat_agent(cx) {
                    if chat.pane_attention.contains_key(&pane.id()) {
                        pane.focus_attention(window, cx);
                        cx.stop_propagation();
                    }
                    return;
                }
                let Some(turn) = chat.turn.as_ref() else {
                    return;
                };
                if let Some(form) = &turn.question {
                    form.focus_first(window, cx);
                } else if turn.approval.is_some() {
                    chat.permission_focus.focus(window, cx);
                } else {
                    return;
                }
                cx.stop_propagation();
            }))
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
                                    this.right_panel.subagent_focus.focus(window, cx);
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
                            this.right_panel.subagent_focus.focus(window, cx);
                            cx.notify();
                        } else {
                            cx.propagate();
                        }
                    }))
                    .on_action(cx.listener(|this, _: &TogglePaneZoom, window, cx| {
                        this.toggle_agent_zoom(window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &HideAgentPane, window, cx| {
                        if !this.hide_focused_agent(window, cx) {
                            cx.propagate();
                        }
                    }))
                    .on_action(cx.listener(|this, _: &RestoreAgentPane, window, cx| {
                        // Ctrl+Z undoes the draft while a composer has the
                        // keyboard; restoring a hidden pane is the same chord
                        // OUTSIDE it, as in the TUI.
                        if this.composer_focused(window, cx)
                            || !this.restore_last_hidden_agent(window, cx)
                        {
                            cx.propagate();
                        }
                    }))
                    .on_action(cx.listener(|this, _: &ToggleThinking, window, cx| {
                        this.toggle_thinking(window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &CycleReasoning, _: &mut Window, cx| {
                        if let Some(agents_split::AgentPane::Morpheus(pane)) =
                            this.focused_chat_agent(cx)
                        {
                            pane.update(cx, |pane, cx| pane.cycle_reasoning(cx));
                        } else {
                            this.cycle_reasoning(cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &StopAgentPane, window, cx| {
                        if !this.interrupt_focused_agent(false, window, cx) {
                            cx.propagate();
                        }
                    }))
                    .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                        if this.cancel_prompt_correction(cx) {
                            return;
                        }
                        if !this.panel_escape(window, cx) {
                            cx.propagate();
                        }
                    }))
            })
            .when(!self.is_agent_pane, |chat| {
                chat.on_action(
                    cx.listener(|this, _: &crate::keymap::ToggleVoiceInput, _: &mut Window, cx| {
                        if let Some(agents_split::AgentPane::Morpheus(pane)) =
                            this.focused_chat_agent(cx)
                        {
                            pane.update(cx, |pane, cx| pane.toggle_voice(cx));
                        } else {
                            this.toggle_voice(cx);
                        }
                    }),
                )
            })
            .when(!self.is_agent_pane && cfg!(feature = "speak"), |chat| {
                #[cfg(feature = "speak")]
                let chat =
                    chat.on_action(cx.listener(|this, _: &crate::keymap::SpeakLatest, _, cx| {
                        if let Some(agents_split::AgentPane::Morpheus(pane)) =
                            this.focused_chat_agent(cx)
                        {
                            pane.clone().update(cx, |pane, cx| pane.speak_latest(cx));
                        } else {
                            this.speak_latest(cx);
                        }
                    }));
                chat
            })
            .when(zoomed.is_none(), |chat| chat.child(column))
            .children(zoomed.map(|view| {
                self.chat_drop_target(div().flex_1().min_w_0().flex().child(view), &theme, cx)
            }))
            .when(sidebar_open, |chat| {
                chat.child(right_panel::render(&theme, self, window, cx, docked_main))
            })
            .when(!sidebar_open && show_sidebar_during_drag, |chat| {
                chat.child(self.render_sidebar_drop_preview(&theme, cx))
            })
            .children(self.cwd_explorer.as_ref().map(|(explorer, _)| {
                deferred(
                    div()
                        .id("cwd-explorer-overlay")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .flex()
                        .items_start()
                        .justify_center()
                        .p(px(16.))
                        .pt(px(96.))
                        .bg(theme.scrim)
                        .on_click(cx.listener(|chat, _, window, cx| {
                            chat.close_cwd_explorer(window, cx);
                        }))
                        .child(
                            div()
                                .id("cwd-explorer-panel")
                                .on_click(|_, _, cx| cx.stop_propagation())
                                .child(explorer.clone()),
                        ),
                )
            }))
    }
}

#[cfg(test)]
mod attention_tests {
    use super::*;

    #[test]
    fn attention_prioritizes_main_questions_and_keeps_pane_permissions() {
        assert_eq!(resolve_attention(false, false, false, None), None);
        assert_eq!(
            resolve_attention(false, true, false, Some(Attention::Permission)),
            Some(Attention::Question)
        );
        assert_eq!(
            resolve_attention(false, false, true, None),
            Some(Attention::Permission)
        );
        assert_eq!(
            resolve_attention(true, true, true, Some(Attention::Permission)),
            Some(Attention::Permission)
        );
        assert_eq!(resolve_attention(true, true, true, None), None);
        assert_eq!(
            resolve_attention(false, false, true, Some(Attention::Question)),
            Some(Attention::Question)
        );
    }
}
