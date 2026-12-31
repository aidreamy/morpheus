//! Agent panes owned by one desktop chat. External panes retain a live transport.

use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui::{
    AnyView, App, AppContext as _, Context, Div, Entity, EntityId, EventEmitter, FocusHandle,
    KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, Render, Subscription, WeakEntity,
    Window, div, prelude::*, px,
};
use gpui_base::ElementExt;
use morpheus::{
    assembly::{agent_runtime, config::AgentConfig},
    coordinator::{
        agent_commands::{is_blocked, menu_description},
        turn::{ConfigTarget, match_option, model_option_id, turn_picks},
    },
    git::worktree::PaneWorktree,
    harness::{Mode, agent_mode::map_mode_to_agent},
    types::{AgentActivity, AgentPaneRef, HiddenPane, Part},
};
use morpheus_agents::{
    acp::{self, SessionHandle, TurnOutcome},
    events::{
        AgentCommand, AgentConfigOption, AgentPermissionOption, AgentSessionMode,
        PanePermissionAnswer, SubagentEvent, ToolCallStatus, ToolKind,
    },
    model_picks::ModelPicks,
};
use tokio::sync::{mpsc, oneshot};

use super::{
    Attention, AttentionChanged, Chat, ToastRequested, composer_frame,
    queue::{Entry, Queue, QueueOwner},
    right_panel::{Activity, REPLY_GAP, RowsChanged},
    split_chat::SplitChat,
    tool_render, transcript, turn_activity,
};
use crate::{
    component::prompt::{Delivery, ModeChanged, Prompt, SkillFailed, StopRequested, Submitted},
    component::toast::{Toast, ToastVariant},
    theme,
    ui::button,
    util::selectable::Text,
};

pub(super) const MORPHEUS: &str = "morpheus";
pub(super) const MAX_PANES: usize = 9;

#[derive(Default)]
pub(super) struct AgentsSplit {
    pub(super) panes: Vec<AgentPane>,
    pane_subscriptions: HashMap<EntityId, Vec<Subscription>>,
    pub(super) chat: SplitChat,
    pub(super) selected: Option<EntityId>,
    pub(super) zoomed: bool,
    pub(super) picking: bool,
    pub(super) picker_agents: Vec<&'static str>,
    /// Search bar for the `/agents` picker, created on first open. It is the
    /// same `Prompt` field the other filter views use.
    pub(super) picker_filter: Option<Entity<Prompt>>,
    /// Old entity ids of hidden panes that belonged to the chat split, so a
    /// restore can reattach them to the same layout within the running app.
    hidden_in_chat: Vec<u64>,
}

impl AgentsSplit {
    pub(super) fn selected(&self) -> Option<&AgentPane> {
        let id = self.selected?;
        self.panes.iter().find(|pane| pane.id() == id)
    }

    pub(super) fn set_zoomed(&mut self, expanded: bool, cx: &mut App) {
        self.zoomed = expanded;
        if let Some(pane) = self.selected() {
            pane.set_expanded(expanded, cx);
        }
    }

    pub(super) fn update_workspace(&self, config: &Arc<AgentConfig>, cx: &mut App) {
        for pane in &self.panes {
            match pane {
                AgentPane::Morpheus(chat) => {
                    chat.update(cx, |chat, _| chat.apply_workspace(config))
                }
                AgentPane::External(pane) => pane.update(cx, |pane, _| {
                    // A `/cwd` override outranks the workspace: a settings
                    // reload must not silently move the pane back.
                    pane.workspace = PathBuf::from(&config.cwd);
                    pane.refresh_cwd();
                }),
            }
        }
    }
}

pub(super) enum AgentPane {
    Morpheus(Entity<Chat>),
    External(Entity<ExternalPane>),
}

pub(super) fn pane_instance_id(entity: EntityId) -> String {
    format!(
        "gui-{}-{}-{entity}",
        morpheus::types::now_ms(),
        std::process::id(),
    )
}

impl AgentPane {
    pub(super) fn instance_id<'a>(&self, cx: &'a App) -> Option<&'a str> {
        match self {
            Self::Morpheus(chat) => chat.read(cx).pane_instance_id.as_deref(),
            Self::External(pane) => pane.read(cx).instance_id.as_deref(),
        }
    }
    fn set_expanded(&self, expanded: bool, cx: &mut App) {
        let prompt = self.prompt(cx).clone();
        prompt.update(cx, |prompt, cx| prompt.set_agent_expanded(expanded, cx));
        match self {
            Self::Morpheus(chat) => chat.update(cx, |_, cx| cx.notify()),
            Self::External(pane) => pane.update(cx, |_, cx| cx.notify()),
        }
    }

    pub(super) fn prompt<'a>(&self, cx: &'a App) -> &'a Entity<Prompt> {
        match self {
            Self::Morpheus(chat) => &chat.read(cx).prompt,
            Self::External(pane) => &pane.read(cx).prompt,
        }
    }

    pub(super) fn is_busy(&self, cx: &App) -> bool {
        match self {
            Self::Morpheus(chat) => chat.read(cx).is_busy(),
            Self::External(pane) => {
                let pane = pane.read(cx);
                pane.turn.is_some() || pane.restoring || pane.changing_worktree
            }
        }
    }

    pub(super) fn can_queue(&self, cx: &App) -> bool {
        match self {
            Self::Morpheus(chat) => chat.read(cx).can_queue(),
            Self::External(pane) => pane.read(cx).can_queue(),
        }
    }

    pub(super) fn request_mode(&self, cx: &App) -> Option<Mode> {
        match self {
            Self::Morpheus(chat) => chat.read(cx).request_mode(),
            Self::External(pane) => pane.read(cx).request_mode(),
        }
    }

    pub(super) fn apply_cwd_command(&self, args: &str, cx: &mut App) -> Result<String, String> {
        match self {
            Self::Morpheus(chat) => chat.update(cx, |chat, cx| chat.apply_cwd_command(args, cx)),
            Self::External(pane) => pane.update(cx, |pane, cx| pane.apply_cwd_command(args, cx)),
        }
    }

    pub(super) fn cwd(&self, cx: &App) -> PathBuf {
        match self {
            Self::Morpheus(chat) => PathBuf::from(chat.read(cx).cwd()),
            Self::External(pane) => pane.read(cx).cwd.clone(),
        }
    }

    pub(super) fn worktree<'a>(&self, cx: &'a App) -> Option<&'a PaneWorktree> {
        match self {
            Self::Morpheus(chat) => chat.read(cx).worktree(),
            Self::External(pane) => pane.read(cx).worktree.as_ref(),
        }
    }

    pub(super) fn set_worktree_busy(&self, busy: bool, cx: &mut App) {
        match self {
            Self::Morpheus(chat) => chat.update(cx, |chat, cx| chat.set_worktree_busy(busy, cx)),
            Self::External(pane) => pane.update(cx, |pane, cx| {
                pane.changing_worktree = busy;
                pane.prompt
                    .update(cx, |prompt, cx| prompt.set_busy(busy, cx));
                cx.notify();
            }),
        }
    }

    pub(super) fn set_worktree(&self, worktree: Option<PaneWorktree>, cx: &mut App) {
        match self {
            Self::Morpheus(chat) => chat.update(cx, |chat, cx| {
                chat.session.main_agent_worktree = worktree;
                chat.refresh_pane_cwd();
                chat.persist(None);
                cx.notify();
            }),
            Self::External(pane) => pane.update(cx, |pane, cx| {
                let previous = pane.cwd.clone();
                pane.worktree = worktree;
                pane.refresh_cwd();
                if pane.cwd != previous {
                    pane.session = None;
                }
                cx.notify();
            }),
        }
    }

    pub(super) fn reference(&self, mode: Mode, cx: &App) -> AgentPaneRef {
        let (session_id, worktree, cwd) = match self {
            Self::Morpheus(chat) => {
                let chat = chat.read(cx);
                (
                    chat.session_store
                        .as_ref()
                        .map(|_| chat.session.id.clone())
                        .or_else(|| chat.pending_pane_session.clone()),
                    chat.worktree().cloned(),
                    chat.cwd_override.clone(),
                )
            }
            Self::External(pane) => {
                let pane = pane.read(cx);
                (
                    pane.session_id.clone(),
                    pane.worktree.clone(),
                    pane.cwd_override.clone(),
                )
            }
        };
        AgentPaneRef::WithMode {
            agent: self.name(cx).to_owned(),
            session_id,
            worktree,
            mode,
            instance_id: self.instance_id(cx).map(str::to_owned),
            issue_origin: self.issue_origin(cx),
        }
        .with_cwd(cwd)
    }

    pub(super) fn issue_origin(&self, cx: &App) -> bool {
        match self {
            Self::Morpheus(chat) => chat.read(cx).issue_origin,
            Self::External(pane) => pane.read(cx).issue_origin,
        }
    }

    pub(super) fn model_details<'a>(&self, cx: &'a App) -> (Option<&'a str>, Option<&'a str>) {
        match self {
            Self::Morpheus(chat) => {
                let config = &chat.read(cx).config;
                (config.model.as_deref(), config.reasoning.as_deref())
            }
            Self::External(pane) => {
                let pane = pane.read(cx);
                (
                    pane.model_label
                        .as_deref()
                        .or(pane.observation.model.as_deref()),
                    pane.reasoning.as_deref(),
                )
            }
        }
    }

    pub(super) fn set_shared_prompt(&self, prompt: Option<Entity<Prompt>>, cx: &mut App) {
        match self {
            Self::Morpheus(chat) => chat.update(cx, |chat, cx| {
                chat.shared_prompt = prompt;
                cx.notify();
            }),
            Self::External(pane) => pane.update(cx, |pane, cx| {
                pane.shared_prompt = prompt;
                cx.notify();
            }),
        }
    }

    pub(super) fn submit(
        &self,
        text: &str,
        mode: Mode,
        images: Vec<Vec<u8>>,
        delivery: Delivery,
        coworker: Option<super::coworkers::DelegatedTurn>,
        cx: &mut App,
    ) {
        self.prompt(cx).clone().update(cx, |prompt, _| {
            prompt.set_initial_mode(mode);
        });
        match self {
            Self::Morpheus(chat) => chat.update(cx, |chat, cx| {
                chat.submit_turn(text.to_owned(), images, mode, delivery, coworker, cx)
            }),
            Self::External(pane) => pane.update(cx, |pane, cx| {
                pane.submit(text, images, delivery, coworker, cx)
            }),
        }
    }

    pub(super) fn github_ready(&self, cx: &App) -> bool {
        match self {
            Self::Morpheus(chat) => chat.read(cx).github_ready(),
            Self::External(pane) => {
                let pane = pane.read(cx);
                !pane.queue_busy() && pane.queue.is_empty() && !pane.queue.deferred()
            }
        }
    }

    pub(super) fn start_github_report(
        &self,
        cwd: &std::path::Path,
        mode: Mode,
        report: morpheus::github::issues::VerifiedReport,
        cx: &mut App,
    ) -> Result<(), &'static str> {
        if !self.github_ready(cx) || self.cwd(cx) != cwd {
            return Err("The agent pane changed during review. Review the report again.");
        }
        match self {
            Self::Morpheus(chat) => chat.update(cx, |chat, cx| {
                chat.start_github_report(cwd, mode, report, cx)
            }),
            Self::External(pane) => pane.update(cx, |pane, cx| {
                pane.prompt
                    .update(cx, |prompt, _| prompt.set_initial_mode(mode));
                pane.submit_with_display(
                    &report.external_input(mode),
                    Vec::new(),
                    Delivery::Turn,
                    None,
                    Some(&report.title),
                    cx,
                );
                Ok(())
            }),
        }
    }

    pub(super) fn id(&self) -> EntityId {
        match self {
            Self::Morpheus(chat) => chat.entity_id(),
            Self::External(pane) => pane.entity_id(),
        }
    }

    pub(super) fn probe_commands(&self, cx: &mut App) {
        if let Self::External(pane) = self {
            pane.update(cx, ExternalPane::probe_commands);
        }
    }

    pub(super) fn commands_loading(&self, cx: &App) -> bool {
        matches!(self, Self::External(pane) if pane.read(cx).snapshot_pending)
    }

    pub(super) fn external_model_option(&self, cx: &App) -> Option<AgentConfigOption> {
        match self {
            Self::Morpheus(_) => None,
            Self::External(pane) => pane.read(cx).model_option().cloned(),
        }
    }

    pub(super) fn external_config_option(
        &self,
        target: ConfigTarget,
        cx: &App,
    ) -> Option<AgentConfigOption> {
        match self {
            Self::Morpheus(_) => None,
            Self::External(pane) => pane.read(cx).config_option(target),
        }
    }

    pub(super) fn native_config_options(&self, cx: &App) -> Vec<AgentConfigOption> {
        match self {
            Self::Morpheus(_) => Vec::new(),
            Self::External(pane) => pane.read(cx).config_options.clone(),
        }
    }

    pub(super) fn native_commands(&self, cx: &App) -> Vec<AgentCommand> {
        match self {
            Self::Morpheus(_) => Vec::new(),
            Self::External(pane) => pane.read(cx).commands.clone(),
        }
    }

    pub(super) fn name<'a>(&'a self, cx: &'a App) -> &'a str {
        match self {
            Self::Morpheus(_) => MORPHEUS,
            Self::External(pane) => &pane.read(cx).agent,
        }
    }

    pub(super) fn status(&self, cx: &App) -> &'static str {
        match self {
            Self::Morpheus(chat) => chat.read(cx).status_label(),
            Self::External(pane) => pane.read(cx).status(),
        }
    }

    pub(super) fn prompt_status(&self, theme: &theme::Theme, cx: &App) -> Option<Div> {
        match self {
            Self::Morpheus(chat) => chat.read(cx).prompt_status(theme),
            Self::External(pane) => pane.read(cx).prompt_status(theme),
        }
    }

    pub(super) fn view(&self) -> AnyView {
        match self {
            Self::Morpheus(chat) => chat.clone().into(),
            Self::External(pane) => pane.clone().into(),
        }
    }

    pub(super) fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            Self::Morpheus(chat) => chat.read(cx).prompt_focus_handle(cx),
            Self::External(pane) => pane.read(cx).prompt.read(cx).focus_handle(cx),
        }
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus_handle(cx).focus(window, cx);
    }

    pub(super) fn focus_attention(&self, window: &mut Window, cx: &mut App) {
        let focus = match self {
            Self::Morpheus(chat) => chat.read(cx).attention_focus_handle(cx),
            Self::External(pane) => pane.read(cx).permission_focus.clone(),
        };
        focus.focus(window, cx);
    }

    pub(super) fn stop(&self, cx: &mut App) {
        match self {
            Self::Morpheus(chat) => chat.update(cx, Chat::stop),
            Self::External(pane) => pane.update(cx, ExternalPane::stop),
        }
    }
}

struct LiveSession(SessionHandle);

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

#[derive(Debug)]
struct Permission {
    id: String,
    title: String,
    arguments: Option<serde_json::Value>,
    options: Vec<AgentPermissionOption>,
}

struct ExternalTurn {
    generation: usize,
    mode: Mode,
    stop: Arc<AtomicBool>,
    answer: mpsc::UnboundedSender<PanePermissionAnswer>,
    permission: Option<Permission>,
    activity: AgentActivity,
    coworker: Option<super::coworkers::DelegatedTurn>,
}

impl ExternalTurn {
    fn request_stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if self.permission.take().is_some() {
            let _ = self.answer.send(PanePermissionAnswer::Cancel);
        }
    }

    fn respond(&mut self, generation: usize, id: &str, decision: PanePermissionAnswer) -> bool {
        if self.generation != generation
            || self
                .permission
                .as_ref()
                .is_none_or(|permission| permission.id != id)
        {
            return false;
        }
        self.permission = None;
        let _ = self.answer.send(decision);
        true
    }
}

pub(crate) struct ExternalPane {
    agent: String,
    /// The chat that owns this pane: a revert must persist the pane's new
    /// (unbound) reference through it.
    owner: WeakEntity<Chat>,
    pub(super) instance_id: Option<String>,
    pub(super) issue_origin: bool,
    /// The directory the pane ACTUALLY runs in (`workspace` unless a `/cwd`
    /// override is set). Every session open/prompt uses this field.
    cwd: PathBuf,
    /// The owning chat's workspace directory: what `cwd` returns to when the
    /// `/cwd` override is reset.
    workspace: PathBuf,
    /// The pane's own `/cwd` override, when set.
    cwd_override: Option<PathBuf>,
    worktree: Option<PaneWorktree>,
    restoring: bool,
    changing_worktree: bool,
    prompt: Entity<Prompt>,
    _submitted: Subscription,
    _skill_failed: Subscription,
    _stop_requested: Subscription,
    shared_prompt: Option<Entity<Prompt>>,
    session: Option<Arc<LiveSession>>,
    manager: Option<Arc<morpheus::mcp_server::ManagerEndpoint>>,
    session_id: Option<String>,
    /// Kept transcript of a reverted pane. The agent session cannot be
    /// truncated, so the next turn opens a fresh one primed with this.
    rewind_context: Option<String>,
    activity: Activity,
    activity_scroll: [transcript::Scroll; 3],
    activity_layout: usize,
    /// The activity area takes the arrows once the reader clicks it, like the
    /// main transcript: the prompt keeps them while it has focus.
    activity_focus: FocusHandle,
    activity_dirty: BTreeSet<usize>,
    stream_redraw: super::StreamRedraw,
    turn: Option<ExternalTurn>,
    queue: Queue,
    generation: usize,
    permission_focus: FocusHandle,
    result: Option<String>,
    modes: Option<Vec<AgentSessionMode>>,
    model_label: Option<String>,
    pub(super) observation: morpheus::agent_profiles::AgentObservation,
    pub(super) mode_current: Option<String>,
    commands: Vec<AgentCommand>,
    commands_loaded: bool,
    snapshot_pending: bool,
    config_options: Vec<AgentConfigOption>,
    picked_config_ids: Vec<String>,
    reasoning: Option<String>,
}

struct ProfileChanged;
impl EventEmitter<ProfileChanged> for ExternalPane {}
impl EventEmitter<AttentionChanged> for ExternalPane {}

impl ExternalPane {
    pub(super) fn is_bound(&self) -> bool {
        self.session_id.is_some()
    }

    fn needs_permission(&self) -> bool {
        self.turn
            .as_ref()
            .is_some_and(|turn| turn.permission.is_some())
    }

    pub(super) fn new(
        agent: String,
        cwd: PathBuf,
        skills_config: morpheus::setup::SkillsConfig,
        owner: WeakEntity<Chat>,
        cx: &mut Context<Self>,
    ) -> Self {
        let workspace = cwd.clone();
        let pane = cx.weak_entity();
        let owner_field = owner.clone();
        let history_owner = owner.clone();
        let toast_owner = owner.clone();
        let skills_cwd = cwd.to_string_lossy().into_owned();
        let prompt = cx.new(|cx| {
            Prompt::agent(Mode::Build, true, cx)
                .with_input_history(move |cx| {
                    history_owner
                        .read_with(cx, |chat, _| chat.input_history())
                        .unwrap_or_default()
                })
                .with_skills(skills_config, skills_cwd)
                .with_turn_status(move |_, cx| {
                    pane.read_with(cx, |pane, cx| pane.prompt_status(theme::current(cx)))
                        .ok()
                        .flatten()
                })
        });
        let submitted = cx.subscribe(&prompt, move |pane, _, Submitted(text, delivery), cx| {
            let _ = owner.update(cx, |chat, _| chat.record_input_history(text));
            let images = if pane.prompt.read(cx).mode() == Mode::Command {
                Vec::new()
            } else {
                pane.prompt.update(cx, |prompt, _| prompt.take_images())
            };
            pane.submit(text, images, *delivery, None, cx)
        });
        let skill_failed = cx.subscribe(&prompt, move |_, _, SkillFailed(error), cx| {
            let _ = toast_owner.update(cx, |chat, cx| {
                chat.toast(
                    Toast::new(format!("Skill: {error}"), ToastVariant::Warning)
                        .title("Skill")
                        .duration(std::time::Duration::from_secs(4)),
                    cx,
                );
            });
            cx.notify();
        });
        let stop_requested = cx.subscribe(&prompt, |pane, _, _: &StopRequested, cx| {
            pane.stop(cx);
        });
        Self {
            agent,
            owner: owner_field,
            instance_id: Some(pane_instance_id(cx.entity_id())),
            issue_origin: false,
            cwd,
            workspace,
            cwd_override: None,
            worktree: None,
            restoring: false,
            changing_worktree: false,
            prompt,
            _submitted: submitted,
            _skill_failed: skill_failed,
            _stop_requested: stop_requested,
            shared_prompt: None,
            session: None,
            manager: None,
            session_id: None,
            rewind_context: None,
            activity: Activity::default(),
            activity_scroll: std::array::from_fn(|_| transcript::Scroll::new()),
            activity_layout: 0,
            activity_focus: cx.focus_handle(),
            activity_dirty: BTreeSet::new(),
            stream_redraw: super::StreamRedraw::default(),
            turn: None,
            queue: Queue::default(),
            generation: 0,
            permission_focus: cx.focus_handle().tab_stop(true),
            result: None,
            modes: None,
            model_label: None,
            observation: Default::default(),
            mode_current: None,
            commands: Vec::new(),
            config_options: Vec::new(),
            picked_config_ids: Vec::new(),
            commands_loaded: false,
            snapshot_pending: false,
            reasoning: None,
        }
    }

    fn status(&self) -> &'static str {
        match &self.turn {
            Some(turn) if turn.stop.load(Ordering::Relaxed) => "Stopping…",
            Some(turn) if turn.permission.is_some() => "Needs approval",
            Some(_) => "Running",
            None if self.restoring => "Restoring history…",
            None if self.changing_worktree => "Opening worktree…",
            None if self.manager.is_some() => "Manager",
            None => "Ready",
        }
    }

    fn prompt_status(&self, theme: &theme::Theme) -> Option<Div> {
        let turn = self.turn.as_ref()?;
        Some(
            if turn.stop.load(Ordering::Relaxed) || turn.permission.is_some() {
                tool_render::indicator(self.status(), theme.muted, false)
            } else {
                turn_activity::status(theme, turn.activity)
            },
        )
    }

    fn refresh_cwd(&mut self) {
        self.cwd = self
            .cwd_override
            .as_ref()
            .or_else(|| self.worktree.as_ref().map(|tree| &tree.path))
            .unwrap_or(&self.workspace)
            .clone();
    }

    fn restore(&mut self, reference: &AgentPaneRef, cx: &mut Context<Self>) {
        self.issue_origin = reference.issue_origin();
        if let Some(id) = reference.instance_id() {
            self.instance_id = Some(id.into());
        }
        self.worktree = reference.worktree().cloned();
        self.cwd_override = reference.cwd().map(PathBuf::from);
        self.refresh_cwd();
        self.session_id = reference.session_id().map(str::to_owned);
        let Some(session_id) = self.session_id.clone() else {
            return;
        };
        let agent = self.agent.clone();
        let cwd = self.cwd.clone();
        self.restoring = true;
        self.prompt
            .update(cx, |prompt, cx| prompt.set_busy(true, cx));
        let (events, mut replay) = mpsc::unbounded_channel();
        let worker = agent_runtime()
            .spawn(async move { acp::replay(&agent, session_id, cwd, events).await });
        cx.spawn(async move |pane, cx| {
            let mut activity = Activity::default();
            let mut observation = morpheus::agent_profiles::AgentObservation::default();
            while let Some(event) = replay.recv().await {
                observation.observe(&event);
                let _ = activity.apply(event);
            }
            let result = worker.await;
            let _ = pane.update(cx, |pane, cx| {
                pane.restoring = false;
                pane.prompt
                    .update(cx, |prompt, cx| prompt.set_busy(false, cx));
                match result {
                    Ok(Ok(())) => {
                        activity.finish(false);
                        pane.activity = activity;
                        pane.activity_dirty.clear();
                        pane.observation = observation;
                        pane.activity_scroll = std::array::from_fn(|_| transcript::Scroll::new());
                    }
                    Ok(Err(error)) => pane.result = Some(error),
                    Err(error) => pane.result = Some(error.to_string()),
                }
                if std::mem::take(&mut pane.snapshot_pending) {
                    pane.probe_commands(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn probe_commands(&mut self, cx: &mut Context<Self>) {
        if self.commands_loaded || self.snapshot_pending || self.turn.is_some() {
            return;
        }
        self.snapshot_pending = true;
        self.refresh_native_menu(cx);
        if self.restoring {
            return;
        }
        let agent = self.agent.clone();
        let session = self.session_id.clone();
        let cwd = self.cwd.clone();
        let requested_cwd = cwd.clone();
        let generation = self.generation;
        let worker =
            agent_runtime().spawn(async move { acp::session_snapshot(&agent, session, cwd).await });
        cx.spawn(async move |pane, cx| {
            let result = worker.await;
            let _ = pane.update(cx, |pane, cx| {
                pane.snapshot_pending = false;
                if pane.generation == generation
                    && pane.cwd == requested_cwd
                    && let Ok(Ok(snapshot)) = result
                {
                    pane.modes = Some(snapshot.modes);
                    pane.config_options = snapshot.config_options;
                    pane.mode_current = Some(snapshot.current_mode);
                    pane.set_commands(snapshot.commands, cx);
                } else {
                    pane.refresh_native_menu(cx);
                }
            });
        })
        .detach();
    }

    fn config_option(&self, target: ConfigTarget) -> Option<AgentConfigOption> {
        match_option(&self.config_options, target)
            .filter(|option| !option.values.is_empty())
            .cloned()
    }

    fn model_option(&self) -> Option<&AgentConfigOption> {
        match_option(&self.config_options, ConfigTarget::ByCategory("model"))
            .filter(|option| !option.values.is_empty())
    }

    fn set_commands(&mut self, mut commands: Vec<AgentCommand>, cx: &mut Context<Self>) {
        for command in &mut commands {
            command.name = command.name.trim().trim_start_matches('/').to_owned();
            command.description = menu_description(&command.description);
        }
        commands.retain(|command| {
            !command.name.is_empty()
                && !command.name.contains(char::is_whitespace)
                && !is_blocked(&self.agent, &command.name)
        });
        self.observation.observe(&SubagentEvent::Commands {
            commands: commands.clone(),
        });
        self.commands = commands;
        self.commands_loaded = true;
        self.refresh_native_menu(cx);
    }

    fn refresh_native_menu(&self, cx: &mut Context<Self>) {
        self.prompt.update(cx, |prompt, cx| {
            prompt.set_native_context(
                self.commands.clone(),
                self.config_options.clone(),
                self.agent.clone(),
                self.snapshot_pending,
                cx,
            );
        });
        cx.emit(ProfileChanged);
        cx.notify();
    }

    fn select_config(
        &mut self,
        id: &str,
        value: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let is_model = model_option_id(&self.config_options) == Some(id);
        if self.turn.is_some() || self.restoring || self.changing_worktree {
            let message = if is_model {
                "Wait for the pane to finish before changing its model."
            } else {
                "Wait for the pane to finish before changing its settings."
            };
            return Err(message.into());
        }
        let option = self
            .config_options
            .iter_mut()
            .find(|option| option.id == id)
            .filter(|option| option.values.iter().any(|item| item.value == value))
            .ok_or(if is_model {
                "The selected model is no longer available."
            } else {
                "The selected value is no longer available."
            })?;
        if is_model {
            let mut picks = ModelPicks::new(&morpheus::setup::data_dir_override().join("agents"));
            picks.set(&self.agent, value)?;
        }
        option.current = value.to_owned();
        if !self.picked_config_ids.iter().any(|picked| picked == id) {
            self.picked_config_ids.push(id.to_owned());
        }
        if is_model {
            self.model_label = option
                .values
                .iter()
                .find(|item| item.value == value)
                .map(|item| item.name.clone());
            if self.observation.model.as_deref() != Some(value) {
                self.observation.tools.clear();
                self.reasoning = None;
                self.observation.reasoning = None;
                self.observation.provider = if morpheus_agents::opencode::is_native(&self.agent) {
                    value
                        .split_once('/')
                        .map(|(provider, _)| provider.to_owned())
                } else {
                    None
                };
            }
            self.observation.model = Some(value.to_owned());
        } else if id == "provider" {
            self.observation.provider = Some(value.to_owned());
        }
        cx.emit(ProfileChanged);
        cx.notify();
        Ok(())
    }

    /// Apply a parsed `/cwd` tail, returning the one-line outcome shown in
    /// the pane's status area.
    fn apply_cwd_command(&mut self, args: &str, cx: &mut Context<Self>) -> Result<String, String> {
        use morpheus::agent_cwd::{CwdCommand, display, parse_command, resolve};
        match parse_command(Some(args)) {
            CwdCommand::Show => Ok(format!("cwd: {}", display(&self.cwd))),
            CwdCommand::Reset => {
                if self.cwd_override.is_none() {
                    return Ok(format!("cwd: {} (no override)", display(&self.cwd)));
                }
                self.set_cwd_override(None, cx)?;
                Ok(format!("cwd: {}", display(&self.cwd)))
            }
            CwdCommand::Set(raw) => {
                let path = resolve(&raw, &self.cwd)?;
                self.set_cwd_override(Some(path), cx)?;
                Ok(format!("cwd: {}", display(&self.cwd)))
            }
        }
    }

    /// Bind (or clear) the pane's working directory. A live session is
    /// closed: the harness keys a workspace per cwd, so the next turn opens
    /// one in the new directory while the session id is kept for a resume.
    fn set_cwd_override(
        &mut self,
        cwd: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.turn.is_some() || self.restoring || self.changing_worktree {
            return Err("The pane is working - run /cwd between messages.".to_string());
        }
        self.cwd_override = cwd;
        self.refresh_cwd();
        // Drop the old workspace's live session (its Drop shuts it down);
        // `session_id` survives so the next turn resumes the conversation.
        self.session = None;
        self.result = None;
        cx.notify();
        Ok(())
    }

    fn can_queue(&self) -> bool {
        self.turn
            .as_ref()
            .is_some_and(|turn| !turn.stop.load(Ordering::Relaxed))
    }

    fn request_mode(&self) -> Option<Mode> {
        self.turn
            .as_ref()
            .filter(|_| self.can_queue())
            .map(|turn| turn.mode)
    }

    /// The activity area has focus: the arrows and the paging keys move the
    /// pane's conversation instead of the draft.
    fn activity_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers != Modifiers::none() {
            return;
        }
        let Some(step) = transcript::ScrollStep::from_key(&event.keystroke.key) else {
            return;
        };
        self.activity_scroll[self.activity_layout].scroll(step);
        cx.notify();
        cx.stop_propagation();
    }

    fn focus_activity(&mut self, _: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.activity_focus.focus(window, cx);
    }

    /// Whether the pane can take a message action right now. A live turn (or
    /// a restore) owns the transcript, so a rewind has to wait for it.
    pub(crate) fn can_rewind(&self) -> bool {
        self.turn.is_none() && !self.restoring && !self.changing_worktree
    }

    /// The prompt text at `row`, for the pane's message actions.
    pub(crate) fn prompt_text(&self, row: usize) -> Option<&str> {
        self.activity.prompt(row)
    }

    /// The chat that owns this pane. Persisting the panes reads every pane, so
    /// the caller does it after this pane's own update returns.
    pub(crate) fn owner(&self) -> WeakEntity<Chat> {
        self.owner.clone()
    }

    /// The rows through `row` as a forked conversation, plus the new title.
    pub(crate) fn fork_prefix(
        &self,
        row: usize,
    ) -> Option<(
        Vec<morpheus::types::Message>,
        morpheus::harness::ContextManagerState,
        String,
    )> {
        if !self.can_rewind() {
            return None;
        }
        let (messages, context) = self.activity.prefix(row);
        (!messages.is_empty()).then(|| (messages, context, format!("{} (fork)", self.agent)))
    }

    /// Rewind the pane to `row`: drop that prompt and everything after it,
    /// hand the prompt back for editing, and abandon the agent session. ACP
    /// has no truncate, so the honest equivalent is a fresh session on the
    /// next turn, primed with the kept transcript (`rewind_context`).
    pub(crate) fn rewind(
        &mut self,
        row: usize,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if !self.can_rewind() {
            return Err("The agent is working - wait for it to finish.");
        }
        let text = self
            .activity
            .prompt(row)
            .map(str::to_owned)
            .ok_or("That row is not one of your prompts.")?;
        let summary = self.activity.summary(row);
        let old = self.activity.len();
        if !self.activity.rewind(row) {
            return Err("Could not rewind this message.");
        }
        for scroll in &self.activity_scroll {
            scroll.remove_rows(row..old);
        }
        self.activity_dirty.retain(|&dirty| dirty < row);
        self.stream_redraw.schedule(cx);
        // The agent session cannot be truncated: drop the binding so the next
        // turn starts a fresh one, and a restore cannot re-bind the one this
        // rewind abandoned.
        self.session = None;
        self.session_id = None;
        self.rewind_context = (!summary.is_empty()).then_some(summary);
        self.result = None;
        let target = self.shared_prompt.as_ref().unwrap_or(&self.prompt).clone();
        if target.read(cx).value().is_empty() && !target.read(cx).has_images() {
            target.update(cx, |prompt, cx| {
                prompt.restore_submission(text, Vec::new(), cx)
            });
        }
        cx.notify();
        Ok(())
    }

    fn submit(
        &mut self,
        text: &str,
        images: Vec<Vec<u8>>,
        delivery: Delivery,
        coworker: Option<super::coworkers::DelegatedTurn>,
        cx: &mut Context<Self>,
    ) {
        self.submit_with_display(text, images, delivery, coworker, None, cx);
    }

    fn submit_with_display(
        &mut self,
        text: &str,
        images: Vec<Vec<u8>>,
        delivery: Delivery,
        coworker: Option<super::coworkers::DelegatedTurn>,
        display: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        // A running turn must fall through to the queue below: `can_queue`
        // is only true while a turn runs. `queue_busy` rejects the rest.
        if self.restoring
            || self.changing_worktree
            || (text.trim().is_empty() && images.is_empty())
        {
            return;
        }
        if let Some(command) = text
            .trim_start()
            .strip_prefix('/')
            .and_then(|input| input.split_whitespace().next())
            && is_blocked(&self.agent, command)
        {
            self.result =
                Some("Use the pane's mode control to change its permission policy.".into());
            cx.notify();
            return;
        }
        let mode = self.prompt.read(cx).mode();
        if coworker.is_none() && (self.can_queue() || self.queue.deferred()) {
            let delivery = if self.request_mode() == Some(mode) {
                delivery
            } else {
                Delivery::Turn
            };
            self.queue.enqueue(text.to_owned(), images, mode, delivery);
            cx.notify();
            return;
        }
        if self.queue_busy() {
            return;
        }
        let input = coworker
            .as_ref()
            .map_or_else(|| text.to_owned(), |turn| turn.peer_context(text));
        // A reverted pane has no agent session left: the next turn opens a
        // fresh one primed with the kept transcript, so the rewind keeps its
        // context instead of dropping it.
        let input = match self.rewind_context.take() {
            Some(summary) => {
                let block = morpheus::session::rewind::rewind_prompt_block(&summary);
                format!("{block}{input}")
            }
            None => input,
        };
        let agent = self.agent.clone();
        let cwd = self.cwd.clone();
        let resume = self.session_id.clone();
        let existing = self.session.clone();
        let manager = self.manager.clone();
        let requires_approval = mode != Mode::Yolo || manager.is_some();
        let requires_ask = display.is_some() && mode == Mode::Ask;
        let modes = self.modes.clone();
        let config_options = self.config_options.clone();
        let picked_config_ids = self.picked_config_ids.clone();
        self.prompt.update(cx, |prompt, cx| {
            prompt.set_busy(true, cx);
            prompt.set_queueable(true, Some(mode), cx);
        });
        self.activity.push_prompt(
            display.unwrap_or(text).to_owned(),
            images
                .iter()
                .map(|png| Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, png.clone())))
                .collect(),
        );
        self.result = None;
        for scroll in &self.activity_scroll {
            scroll.scroll_to_bottom();
        }
        self.generation += 1;
        let generation = self.generation;
        let stop = Arc::new(AtomicBool::new(false));
        let (answer, permission_rx) = mpsc::unbounded_channel();
        let (opened_tx, opened_rx) = oneshot::channel();
        let (events, mut updates) = mpsc::unbounded_channel();
        self.turn = Some(ExternalTurn {
            generation,
            mode,
            stop: stop.clone(),
            answer,
            permission: None,
            activity: AgentActivity::Working,
            coworker,
        });
        cx.notify();

        let worker = agent_runtime().spawn(async move {
            let (open_agent, open_cwd, open_resume) = (agent.clone(), cwd.clone(), resume.clone());
            let (session, picks) = tokio::task::spawn_blocking(move || {
                let picks = ModelPicks::new(&morpheus::setup::data_dir_override().join("agents"));
                let picks = turn_picks(
                    Some(&config_options),
                    &picked_config_ids,
                    picks.get(&open_agent),
                );
                let session = match existing {
                    Some(session) if session.0.is_alive() && session.0.matches_cwd(&open_cwd) => {
                        session
                    }
                    other => {
                        if let Some(old) = other {
                            old.0.shutdown();
                        }
                        let server = manager
                            .as_ref()
                            .map(|endpoint| endpoint.registration())
                            .transpose()
                            .map_err(|error| error.to_string())?;
                        Arc::new(LiveSession(acp::open_session_with_mcp(
                            &open_agent,
                            open_resume,
                            open_cwd,
                            server.into_iter().collect(),
                        )?))
                    }
                };
                Ok::<_, String>((session, picks))
            })
            .await
            .map_err(|error| error.to_string())??;
            if stop.load(Ordering::Relaxed) || opened_tx.send(session.clone()).is_err() {
                return Err("Turn stopped before the agent started.".to_owned());
            }
            if requires_ask {
                return Ok(session
                    .0
                    .run_turn_requiring_mode(
                        acp::LivePrompt {
                            text: input,
                            images,
                            picks,
                            expected_session: None,
                            require_existing_session: false,
                            interactive_questions: false,
                        },
                        morpheus::harness::agent_mode::require_ask_mode,
                        requires_approval.then_some(permission_rx),
                        stop,
                        events,
                    )
                    .await);
            }
            let mapped = if let Some(native) = session.0.native_modes(&stop).await? {
                let ids = if mode == Mode::Ask {
                    ["ask", "plan"]
                } else {
                    ["build", "code"]
                };
                ids.into_iter()
                    .find_map(|id| native.iter().find(|entry| entry.id == id))
                    .map(|entry| entry.id.clone())
            } else {
                let modes = match modes {
                    Some(modes) => modes,
                    None if mode == Mode::Ask && !stop.load(Ordering::Relaxed) => {
                        acp::session_snapshot(&agent, resume, cwd).await?.modes
                    }
                    None => Vec::new(),
                };
                map_mode_to_agent(mode, &modes)
            };
            if stop.load(Ordering::Relaxed) {
                return Err("Turn stopped before the prompt was sent.".to_owned());
            }
            if mode == Mode::Ask && mapped.is_none() {
                return Err("This agent does not expose an Ask or Plan mode.".to_owned());
            }
            Ok(session
                .0
                .run_turn(
                    input,
                    images,
                    &picks,
                    mapped.as_deref(),
                    requires_approval.then_some(permission_rx),
                    stop,
                    events,
                )
                .await)
        });

        cx.spawn(async move |pane, cx| {
            if let Ok(session) = opened_rx.await {
                let installed = pane
                    .update(cx, |pane, _| {
                        if !pane.is_current(generation) {
                            return false;
                        }
                        pane.session = Some(session.clone());
                        true
                    })
                    .unwrap_or(false);
                if !installed {
                    session.0.shutdown();
                    return;
                }
            }
            while let Some(event) = updates.recv().await {
                if pane
                    .update(cx, |pane, cx| pane.receive(generation, event, cx))
                    .is_err()
                {
                    return;
                }
            }
            let outcome = worker
                .await
                .map_err(|error| error.to_string())
                .and_then(|outcome| outcome);
            let _ = pane.update(cx, |pane, cx| pane.finish(generation, outcome, cx));
        })
        .detach();
    }

    fn is_current(&self, generation: usize) -> bool {
        self.turn
            .as_ref()
            .is_some_and(|turn| turn.generation == generation)
    }

    fn receive(&mut self, generation: usize, event: SubagentEvent, cx: &mut Context<Self>) {
        let Some(turn) = self
            .turn
            .as_mut()
            .filter(|turn| turn.generation == generation)
        else {
            return;
        };
        self.observation.observe(&event);
        match event {
            SubagentEvent::Commands { commands } => {
                self.set_commands(commands, cx);
            }
            SubagentEvent::ConfigOptions { options } => {
                self.config_options = options;
                self.refresh_native_menu(cx);
            }
            SubagentEvent::Modes { current, modes, .. } => {
                self.mode_current = Some(current);
                self.modes = Some(modes);
                cx.emit(ProfileChanged);
            }
            SubagentEvent::SessionModel {
                model_label,
                reasoning,
                ..
            } => {
                self.model_label = model_label;
                self.reasoning = reasoning;
                cx.emit(ProfileChanged);
            }
            SubagentEvent::PermissionRequest {
                call_id,
                title,
                raw_input,
                options,
                ..
            } => {
                if turn.stop.load(Ordering::Relaxed) || turn.permission.is_some() {
                    return;
                }
                turn.permission = Some(Permission {
                    id: call_id,
                    title,
                    arguments: raw_input,
                    options,
                });
                cx.emit(AttentionChanged);
            }
            event => {
                let activity = match &event {
                    SubagentEvent::Thought { .. } => AgentActivity::Pondering,
                    SubagentEvent::ToolCall { tool, kind, .. } => tool
                        .as_deref()
                        .map(AgentActivity::for_tool)
                        .filter(|activity| *activity != AgentActivity::Working)
                        .unwrap_or(match kind {
                            ToolKind::Search | ToolKind::Fetch => AgentActivity::Searching,
                            ToolKind::Think => AgentActivity::Pondering,
                            _ => AgentActivity::Working,
                        }),
                    SubagentEvent::Message { .. }
                    | SubagentEvent::ToolCallUpdate {
                        status: Some(ToolCallStatus::Completed | ToolCallStatus::Failed),
                        ..
                    } => AgentActivity::Working,
                    _ => turn.activity,
                };
                let activity_changed = turn.activity != activity;
                turn.activity = activity;
                if let Some(change) = self.activity.apply(event) {
                    self.activity_changed(change);
                } else if !activity_changed {
                    return;
                }
                self.stream_redraw.schedule(cx);
                return;
            }
        }
        cx.notify();
    }

    fn activity_changed(&mut self, change: RowsChanged) {
        let removed = change.removed;
        if !removed.is_empty() {
            for scroll in &self.activity_scroll {
                scroll.remove_rows(removed.clone());
            }
            self.activity_dirty = std::mem::take(&mut self.activity_dirty)
                .into_iter()
                .filter(|row| !removed.contains(row))
                .map(|row| {
                    if row < removed.start {
                        row
                    } else {
                        row - removed.len()
                    }
                })
                .collect();
            self.activity_dirty.insert(removed.start);
        }
        self.activity_dirty.extend(change.remeasure);
    }

    fn finish(
        &mut self,
        generation: usize,
        outcome: Result<TurnOutcome, String>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_current(generation) {
            return;
        }
        let had_permission = self.needs_permission();
        let turn = self.turn.take().expect("the generation was checked");
        let stopping = turn.stop.load(Ordering::Relaxed);
        if let Some(coworker) = turn.coworker {
            coworker.complete(super::coworkers::external_report(&outcome, stopping));
        }
        if had_permission {
            cx.emit(AttentionChanged);
        }
        self.prompt.update(cx, |prompt, cx| {
            prompt.set_busy(false, cx);
            prompt.set_queueable(false, None, cx);
        });
        let resume_queue = !stopping && outcome.as_ref().is_ok_and(|outcome| !outcome.failed);
        self.activity.finish_rows(resume_queue, |row| {
            self.activity_dirty.insert(row);
        });
        match outcome {
            Ok(outcome) => {
                if let Some(session_id) = outcome.session_id {
                    self.session_id = Some(session_id);
                }
                if outcome.failed {
                    if let Some(session) = self.session.take() {
                        session.0.shutdown();
                    }
                    self.result = Some(outcome.output);
                } else {
                    if !outcome.output.trim().is_empty()
                        && !self.activity.ends_with_message(&outcome.output)
                        && let Some(change) = self.activity.push_text(&outcome.output)
                    {
                        self.activity_changed(change);
                    }
                    if outcome.stop_reason != "end_turn" {
                        self.result = Some(outcome.stop_reason.replace('_', " "));
                    }
                }
            }
            Err(error) => self.result = Some(error),
        }
        if stopping && self.result.is_none() {
            self.result = Some("Turn stopped.".into());
        }
        self.queue.end_turn(resume_queue, !resume_queue);
        self.pump(cx);
        cx.notify();
    }

    fn answer(
        &mut self,
        generation: usize,
        id: &str,
        decision: PanePermissionAnswer,
        cx: &mut Context<Self>,
    ) -> bool {
        let answered = self
            .turn
            .as_mut()
            .is_some_and(|turn| turn.respond(generation, id, decision));
        if answered {
            cx.emit(AttentionChanged);
            cx.notify();
        }
        answered
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.queue.clear();
        self.prompt
            .update(cx, |prompt, cx| prompt.set_queueable(false, None, cx));
        let had_permission = self.needs_permission();
        if let Some(turn) = &mut self.turn {
            turn.request_stop();
            if had_permission {
                cx.emit(AttentionChanged);
            }
            cx.notify();
        }
    }
}

impl QueueOwner for ExternalPane {
    fn pending(&self) -> &Queue {
        &self.queue
    }

    fn pending_mut(&mut self) -> &mut Queue {
        &mut self.queue
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        if !self.queue_busy()
            && let Some(entry) = self.queue.pop_deferred()
        {
            self.prompt
                .update(cx, |prompt, _| prompt.set_initial_mode(entry.mode));
            self.submit(&entry.text, entry.images.clone(), Delivery::Turn, None, cx);
        }
    }

    fn focus_composer(&self, window: &mut Window, cx: &mut App) {
        self.shared_prompt
            .as_ref()
            .unwrap_or(&self.prompt)
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    }

    fn queue_busy(&self) -> bool {
        self.turn.is_some() || self.restoring || self.changing_worktree
    }

    fn accepts_request(&self, _: &Entry) -> bool {
        self.can_queue()
    }
}

impl Drop for ExternalPane {
    fn drop(&mut self) {
        if let Some(turn) = &mut self.turn {
            turn.request_stop();
        }
        if let Some(session) = &self.session {
            session.0.shutdown();
        }
    }
}

impl Render for ExternalPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *theme::current(cx);
        let theme = &theme;
        let split = self.shared_prompt.is_some();
        let expanded = split || self.prompt.read(cx).agent_expanded();
        let body = div()
            .on_key_down(cx.listener(|pane, event: &gpui::KeyDownEvent, window, cx| {
                let modifiers = event.keystroke.modifiers;
                // The page keys scroll the pane's activity from its composer
                // too, the same contract the transcript keeps.
                if modifiers == gpui::Modifiers::none()
                    && pane.prompt.read(cx).is_focused(window)
                    && let Some(step) = transcript::ScrollStep::from_key(&event.keystroke.key)
                    && matches!(
                        step,
                        transcript::ScrollStep::PageUp | transcript::ScrollStep::PageDown
                    )
                {
                    pane.activity_scroll[pane.activity_layout].scroll(step);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if event.keystroke.key == "tab"
                    && (modifiers == gpui::Modifiers::none()
                        || modifiers
                            == (gpui::Modifiers {
                                shift: true,
                                ..gpui::Modifiers::none()
                            }))
                    && pane.prompt.read(cx).is_focused(window)
                    && pane.needs_permission()
                {
                    pane.permission_focus.focus(window, cx);
                    cx.stop_propagation();
                }
            }))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .when(!expanded, |body| body.gap(px(8.)));
        let permission = self
            .turn
            .as_ref()
            .and_then(|turn| {
                turn.permission
                    .as_ref()
                    .map(|permission| (turn.generation, permission))
            })
            .map(|(generation, permission)| {
                div()
                    .id("external-permission-request")
                    .on_key_down(|event, window, cx| crate::routes::handle_tab(event, window, cx))
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(theme.surface)
                    .child(Text::new(
                        &theme,
                        "permission-title",
                        format!("Allow {}?", permission.title),
                    ))
                    .children(permission.arguments.as_ref().map(|args| {
                        div()
                            .max_h(px(100.))
                            .id("external-permission-arguments")
                            .overflow_y_scroll()
                            .text_color(theme.muted)
                            .child(Text::new(&theme, "permission-arguments", args.to_string()))
                    }))
                    .child(
                        div().flex().flex_wrap().gap(px(4.)).children(
                            permission
                                .options
                                .iter()
                                .map(|option| {
                                    (
                                        option.name.clone(),
                                        PanePermissionAnswer::Selected(option.id.clone()),
                                    )
                                })
                                .chain(std::iter::once((
                                    "Cancel".into(),
                                    PanePermissionAnswer::Cancel,
                                )))
                                .enumerate()
                                .map(|(index, (label, decision))| {
                                    let id = permission.id.clone();
                                    button(theme, ("external-permission", index), label)
                                        .when(index == 0, |button| {
                                            button.track_focus(&self.permission_focus)
                                        })
                                        .on_click(cx.listener(move |pane, _, window, cx| {
                                            if pane.answer(generation, &id, decision.clone(), cx) {
                                                pane.shared_prompt
                                                    .as_ref()
                                                    .unwrap_or(&pane.prompt)
                                                    .read(cx)
                                                    .focus_handle(cx)
                                                    .focus(window, cx);
                                            }
                                        }))
                                }),
                        ),
                    )
            });
        let row_count = self.activity.len();
        let streaming = self.turn.is_some();
        // Compact streaming reserves room for the animated caret. Its
        // narrower rows must not overwrite the other layouts' measurements.
        let layout = if expanded { 2 } else { usize::from(streaming) };
        if self.activity_layout != layout {
            self.activity_scroll[layout].copy_anchor(&self.activity_scroll[self.activity_layout]);
            self.activity_layout = layout;
        }
        let dirty = std::mem::take(&mut self.activity_dirty);
        for scroll in &self.activity_scroll {
            for &row in &dirty {
                scroll.remeasure(row);
            }
            scroll.append_to(row_count);
        }
        let pane = cx.weak_entity();
        let pane_id = pane.entity_id();
        let theme_copy = *theme;
        let scroll = &self.activity_scroll[layout];
        let activity = scroll.render(
            if expanded {
                "transcript"
            } else {
                "agent-activity"
            },
            px(if expanded { super::CONTENT_PADDING } else { 0. }),
            move |row, _, cx| {
                pane.read_with(cx, |pane, _| {
                    let gutter = if streaming && !expanded {
                        turn_activity::INLINE_LOGO_GUTTER
                    } else {
                        px(0.)
                    };
                    let (body, starts_block) = pane
                        .activity
                        .render_row(theme_copy, row, expanded, streaming);
                    // Only the user's own prompts get the message actions:
                    // Revert, Fork and Copy act on the input, not the output.
                    let body = if pane.activity.prompt(row).is_some() {
                        let actions = button(&theme_copy, ("agent-message-actions", row), "⋯")
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme_copy.muted)
                            .on_click(move |_, window, cx| {
                                window.dispatch_action(
                                    Box::new(crate::keymap::PaneMessageHistory(pane_id, row)),
                                    cx,
                                );
                            });
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(body)
                            .child(div().flex().justify_end().child(actions))
                            .into_any_element()
                    } else {
                        body.into_any_element()
                    };
                    let gap = if row == 0 {
                        px(0.)
                    } else if !starts_block {
                        px(REPLY_GAP)
                    } else if expanded {
                        transcript::ENTRY_GAP
                    } else {
                        px(7.)
                    };
                    if expanded {
                        transcript::transcript_row(theme_copy, gap, body).into_any_element()
                    } else {
                        div()
                            .w_full()
                            .pr(gutter)
                            .pt(gap)
                            .child(body)
                            .into_any_element()
                    }
                })
                .unwrap_or_else(|_| div().into_any_element())
            },
        );
        let activity = scroll
            .with_scroll_pill(
                activity,
                theme_copy,
                if expanded {
                    "external-transcript-scroll-pill"
                } else {
                    "external-activity-scroll-pill"
                },
            )
            .contain_text_selection("agent-activity-selection");
        let activity = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .track_focus(&self.activity_focus)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::focus_activity))
            .on_key_down(cx.listener(Self::activity_key))
            .child(activity);
        if expanded {
            return body.child(activity).child(composer_frame(false, |footer| {
                footer
                    .children(permission)
                    .children(self.render_queue(theme, cx))
                    .children(self.result.as_ref().map(|result| {
                        div()
                            .mb(px(8.))
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .child(Text::new(&theme, "agent-result", result.clone()))
                    }))
                    .children((!split && self.turn.is_some()).then(|| {
                        div().flex().justify_end().child(
                            button(theme, "stop-external-agent", "Stop")
                                .on_click(cx.listener(|pane, _, _, cx| pane.stop(cx))),
                        )
                    }))
                    .children((!split).then(|| self.prompt.clone()))
            }));
        }
        body.children(permission)
            .children(self.render_queue(theme, cx))
            .child(activity)
            .children(self.result.as_ref().map(|result| {
                div().text_color(theme.muted).child(Text::new(
                    &theme,
                    "agent-result",
                    result.clone(),
                ))
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().child(self.prompt.clone()))
                    .when(!self.queue_busy() || self.can_queue(), |row| {
                        let label = if self.can_queue() {
                            "Next turn"
                        } else {
                            "Send"
                        };
                        row.child(button(theme, "send-external-agent", label).on_click(
                            cx.listener(|pane, _, window, cx| {
                                pane.prompt
                                    .update(cx, |prompt, cx| prompt.submit(window, cx));
                            }),
                        ))
                    })
                    .when(self.turn.is_some(), |row| {
                        row.child(
                            button(theme, "stop-external-agent", "Stop")
                                .on_click(cx.listener(|pane, _, _, cx| pane.stop(cx))),
                        )
                    }),
            )
    }
}

impl Chat {
    pub(crate) fn open_agents(&mut self, args: &str, window: &mut Window, cx: &mut Context<Self>) {
        if args.is_empty() {
            self.show_panel(super::PanelView::Overview, window, cx);
            self.agents.picking = !self.agents.picking;
            if self.agents.picking {
                self.agents.picker_agents = acp::installed_agents_snapshot();
                let filter = self.agents.picker_filter.get_or_insert_with(|| {
                    let field =
                        cx.new(|cx| Prompt::field("Search agents", String::new(), false, cx));
                    cx.observe(&field, |_, _, cx| cx.notify()).detach();
                    field
                });
                // Every open starts from a clean filter, like the TUI picker.
                filter.update(cx, |field, cx| field.clear_field(cx));
                filter.read(cx).focus_handle(cx).focus(window, cx);
            } else {
                self.focus_prompt(window, cx);
            }
            cx.notify();
        } else {
            self.add_agent(args, window, cx);
        }
    }

    pub(super) fn add_agent(&mut self, agent: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.create_agent(agent, cx) {
            self.select_agent(id, window, cx);
        }
    }

    pub(super) fn create_agent(&mut self, agent: &str, cx: &mut Context<Self>) -> Option<EntityId> {
        if self.agents.panes.len() >= MAX_PANES {
            self.toast(
                Toast::new(
                    "The session already has nine agent panes.",
                    ToastVariant::Warning,
                ),
                cx,
            );
            return None;
        }
        let id = self.insert_agent(agent, None, None, cx)?;
        self.persist_panes(cx);
        Some(id)
    }

    pub(super) fn can_create_issue_pane(&self) -> Result<(), &'static str> {
        if self.agents.panes.len() >= MAX_PANES {
            Err("All agent pane slots are in use. Close a pane or change Issues destination.")
        } else {
            Ok(())
        }
    }

    pub(super) fn create_issue_pane(
        &mut self,
        agent: &str,
        cwd: &std::path::Path,
        mode: Mode,
        cx: &mut Context<Self>,
    ) -> Result<EntityId, &'static str> {
        self.can_create_issue_pane()?;
        if agent != MORPHEUS && !acp::installed_agents_snapshot().contains(&agent) {
            return Err("This harness is unavailable. Choose an installed harness in Settings.");
        }
        let reference = AgentPaneRef::WithMode {
            agent: agent.to_owned(),
            mode,
            worktree: None,
            session_id: None,
            instance_id: None,
            issue_origin: true,
        }
        .with_cwd((self.workspace_cwd != cwd).then(|| cwd.to_owned()));
        self.insert_agent(agent, Some(&reference), None, cx)
            .ok_or("Could not create the agent pane.")
    }

    fn insert_agent(
        &mut self,
        agent: &str,
        reference: Option<&AgentPaneRef>,
        at: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Option<EntityId> {
        let pane = if agent.eq_ignore_ascii_case(MORPHEUS) {
            let mut config = self.config.clone();
            Arc::make_mut(&mut config).cwd = self.workspace_cwd.to_string_lossy().into_owned();
            let coworkers = self.coworkers.clone();
            AgentPane::Morpheus(cx.new(|cx| Chat::new_agent_pane(config, coworkers, cx)))
        } else {
            let known = acp::all_agent_names()
                .into_iter()
                .find(|known| known.eq_ignore_ascii_case(agent));
            let agent = match (known, reference) {
                (Some(known), _) => known,
                (None, Some(reference)) => reference.agent(),
                (None, None) => {
                    self.toast(
                        Toast::new(
                            format!("Unknown agent {agent}. Use /agents to open the picker."),
                            ToastVariant::Warning,
                        ),
                        cx,
                    );
                    return None;
                }
            };
            let cwd = self.workspace_cwd.clone();
            let skills_config = self.config.skills_config.clone();
            let owner = cx.weak_entity();
            AgentPane::External(cx.new(|cx| {
                ExternalPane::new(agent.to_owned(), cwd, skills_config, owner, cx)
            }))
        };
        let id = pane.id();
        if let Some(reference) = reference {
            match &pane {
                AgentPane::Morpheus(chat) => {
                    chat.update(cx, |chat, cx| chat.restore_pane(reference, cx))
                }
                AgentPane::External(pane) => {
                    pane.update(cx, |pane, cx| pane.restore(reference, cx))
                }
            }
        }
        let mode = reference
            .and_then(AgentPaneRef::mode)
            .unwrap_or(Mode::Build);
        pane.prompt(cx)
            .clone()
            .update(cx, |prompt, _| prompt.set_initial_mode(mode));
        let subscription = match &pane {
            AgentPane::Morpheus(chat) => {
                cx.subscribe(chat, move |owner, chat, _: &AttentionChanged, cx| {
                    let pending = chat.read(cx).attention();
                    owner.update_pane_attention(id, pending, cx);
                })
            }
            AgentPane::External(pane) => {
                cx.subscribe(pane, move |owner, pane, _: &AttentionChanged, cx| {
                    let pending = pane
                        .read(cx)
                        .needs_permission()
                        .then_some(Attention::Permission);
                    owner.update_pane_attention(id, pending, cx);
                })
            }
        };
        let mut status = pane.status(cx);
        let mut queueable = pane.can_queue(cx);
        let mut request_mode = pane.request_mode(cx);
        let mut model = None::<String>;
        let mut reasoning = None::<String>;
        let mut refresh = move |owner: &mut Chat, cx: &mut Context<Chat>| {
            let Some(pane) = owner.agents.panes.iter().find(|pane| pane.id() == id) else {
                return;
            };
            let next_status = pane.status(cx);
            let next_queueable = pane.can_queue(cx);
            let next_request_mode = pane.request_mode(cx);
            let (next_model, next_reasoning) = pane.model_details(cx);
            // Streaming transcript updates only need to redraw their own pane.
            if status != next_status
                || queueable != next_queueable
                || request_mode != next_request_mode
                || model.as_deref() != next_model
                || reasoning.as_deref() != next_reasoning
            {
                status = next_status;
                queueable = next_queueable;
                request_mode = next_request_mode;
                model = next_model.map(str::to_owned);
                reasoning = next_reasoning.map(str::to_owned);
                owner.persist_panes(cx);
                owner.coworkers.wake_dispatch();
                owner.agent_pane_changed(id, cx);
            }
        };
        let changes = match &pane {
            AgentPane::Morpheus(chat) => cx.observe(chat, move |owner, _, cx| refresh(owner, cx)),
            AgentPane::External(pane) => cx.observe(pane, move |owner, _, cx| refresh(owner, cx)),
        };
        let prompt = pane.prompt(cx).clone();
        let mode = cx.subscribe(&prompt, |owner, _, _: &ModeChanged, cx| {
            owner.persist_panes(cx);
        });
        let mut subscriptions = vec![subscription, changes, mode];
        if let AgentPane::External(pane) = &pane {
            subscriptions.push(cx.subscribe(pane, |owner, _, _: &ProfileChanged, cx| {
                owner.refresh_native_commands(cx);
                owner.sync_coworkers(cx);
            }));
        }
        if let AgentPane::Morpheus(chat) = &pane {
            subscriptions.push(cx.subscribe(chat, |_, _, toast: &ToastRequested, cx| {
                cx.emit(toast.clone());
            }));
        }
        self.agents.pane_subscriptions.insert(id, subscriptions);
        let at = at.map_or(self.agents.panes.len(), |at| at.min(self.agents.panes.len()));
        self.agents.panes.insert(at, pane);
        self.sync_coworkers(cx);
        self.agents.picking = false;
        Some(id)
    }

    /// The external pane with `id`. The desktop routes a message action that
    /// fired inside the pane transcript through it.
    pub(crate) fn external_pane(&self, id: EntityId) -> Option<Entity<ExternalPane>> {
        self.agents.panes.iter().find_map(|pane| match pane {
            AgentPane::External(pane) if pane.entity_id() == id => Some(pane.clone()),
            _ => None,
        })
    }

    pub(crate) fn external_model_option(
        &self,
        pane: EntityId,
        cx: &App,
    ) -> Option<AgentConfigOption> {
        self.agents
            .panes
            .iter()
            .find(|item| item.id() == pane)?
            .external_model_option(cx)
    }

    pub(crate) fn select_external_model(
        &mut self,
        pane_id: EntityId,
        option: &str,
        value: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.select_external_config(pane_id, option, value, cx)
    }

    pub(crate) fn select_external_config(
        &mut self,
        pane_id: EntityId,
        option: &str,
        value: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let pane = self
            .agents
            .panes
            .iter()
            .find_map(|pane| match pane {
                AgentPane::External(pane) if pane.entity_id() == pane_id => Some(pane),
                _ => None,
            })
            .ok_or("The agent pane was closed.")?;
        pane.update(cx, |pane, cx| pane.select_config(option, value, cx))
    }

    pub(super) fn restore_panes(&mut self, cx: &mut Context<Self>) {
        let references = self.session.agents_panes.clone().unwrap_or_default();
        for reference in references.iter().take(MAX_PANES) {
            self.insert_agent(reference.agent(), Some(reference), None, cx);
        }
        for pane in &self.agents.panes {
            let AgentPane::External(pane) = pane else {
                continue;
            };
            if let Some(owner) = pane
                .read(cx)
                .instance_id
                .as_ref()
                .filter(|id| self.session.execution.is_pane_manager(id))
                && let Some(store) = &self.session_store
            {
                let id = pane.entity_id().as_u64();
                let endpoint = morpheus::mcp_server::ManagerEndpoint::bind_for_session(
                    agent_runtime().handle(),
                    self.coworkers.clone(),
                    id,
                    morpheus::mcp_server::ManagerHistory::new(
                        store.clone(),
                        self.session.id.clone(),
                        owner.clone(),
                    ),
                );
                if let Ok(endpoint) = endpoint {
                    pane.update(cx, |pane, cx| {
                        pane.manager = Some(Arc::new(endpoint));
                        cx.notify();
                    });
                }
            }
        }
    }

    pub(crate) fn update_manager(
        &mut self,
        target: EntityId,
        workers: Option<&[EntityId]>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use morpheus::mcp_server::ManagerEndpoint;
        let pane = self
            .agents
            .panes
            .iter()
            .find(|pane| pane.id() == target)
            .ok_or("Focus an agent pane.")?;
        let id = pane
            .instance_id(cx)
            .ok_or("The pane is missing its session identity.")?;
        let mut execution = self.session.execution.clone();
        execution
            .primary_mode
            .get_or_insert(self.prompt.read(cx).main_mode());
        if let Some(workers) = workers {
            let selected = self
                .agents
                .panes
                .iter()
                .filter(|pane| workers.contains(&pane.id()))
                .filter_map(|pane| pane.instance_id(cx).map(str::to_owned))
                .collect::<std::collections::BTreeSet<_>>();
            if selected.len() != workers.len() {
                return Err(
                    "A selected worker left the split. Reopen the manager scope picker.".into(),
                );
            }
            execution.set_manager_workers(id, selected)?;
        } else {
            execution.toggle_pane_manager(id);
        }
        if execution.primary_mode != Some(self.prompt.read(cx).main_mode()) && self.is_busy() {
            return Err("Finish or stop the primary turn before changing its Manager role.".into());
        }
        for pane in &self.agents.panes {
            let Some(instance) = pane.instance_id(cx) else {
                continue;
            };
            if self.session.execution.is_pane_manager(instance)
                != execution.is_pane_manager(instance)
                && (pane.is_busy(cx)
                    || matches!(pane, AgentPane::External(pane) if pane.read(cx).queue_busy()))
            {
                return Err("Wait for the affected panes to finish or stop their turns before changing the manager.".into());
            }
        }
        let endpoint = if let AgentPane::External(pane) = pane
            && execution.is_pane_manager(id)
            && pane.read(cx).manager.is_none()
        {
            Some(Arc::new(
                ManagerEndpoint::bind_for_session(
                    agent_runtime().handle(),
                    self.coworkers.clone(),
                    target.as_u64(),
                    morpheus::mcp_server::ManagerHistory::new(
                        self.session_store
                            .clone()
                            .ok_or("The chat session is unavailable.")?,
                        self.session.id.clone(),
                        id.to_owned(),
                    ),
                )
                .map_err(|error| format!("Could not start manager MCP: {error}"))?,
            ))
        } else {
            None
        };
        self.session.execution = execution;
        for pane in &self.agents.panes {
            let AgentPane::External(pane) = pane else {
                continue;
            };
            let enable = if pane.entity_id() == target {
                endpoint.clone()
            } else {
                None
            };
            pane.update(cx, |pane, cx| {
                let managing = pane
                    .instance_id
                    .as_deref()
                    .is_some_and(|id| self.session.execution.is_pane_manager(id));
                if let Some(endpoint) = enable {
                    pane.manager = Some(endpoint);
                } else if pane.manager.is_some() && !managing {
                    pane.manager = None;
                } else {
                    return;
                }
                pane.session = None;
                cx.notify();
            });
        }
        let mode = self.session.execution.primary_mode;
        let manager_available = self.session.execution.allows_primary_manager();
        self.prompt.update(cx, |prompt, _| {
            if let Some(mode) = mode {
                prompt.set_initial_mode(mode);
            }
            prompt.set_primary_manager_available(manager_available);
        });
        self.persist_panes(cx);
        self.persist(None);
        cx.notify();
        Ok(())
    }

    pub(crate) fn manager_scope_options(
        &self,
        target: EntityId,
        edit: bool,
        cx: &App,
    ) -> Result<Vec<(EntityId, String, bool)>, &'static str> {
        let pane = self
            .agents
            .panes
            .iter()
            .find(|pane| pane.id() == target)
            .ok_or("Focus an agent pane.")?;
        let state = &self.session.execution;
        let id = pane
            .instance_id(cx)
            .ok_or("The pane is missing its session identity.")?;
        if edit != state.is_pane_manager(id) {
            return Err(if edit {
                "Use /manager add to set an initial scope."
            } else {
                "Use /manager edit to change this manager's scope."
            });
        }
        let roster = self
            .coworkers
            .scope(morpheus::harness::agent_coworkers::list_coworkers);
        let assigned = state.manager_workers(id);
        let options = roster
            .iter()
            .filter_map(|pane| {
                let entity = EntityId::from(pane.coworker_id);
                let worker = pane.profile.as_ref()?.instance_id.as_deref()?;
                if entity == target || state.is_pane_manager(worker) {
                    return None;
                }
                let selected = assigned.is_some_and(|ids| ids.contains(worker));
                let previous = state
                    .worker_owner(worker)
                    .filter(|_| !selected)
                    .and_then(|owner| {
                        roster.iter().find(|candidate| {
                            candidate
                                .profile
                                .as_ref()
                                .and_then(|profile| profile.instance_id.as_deref())
                                == Some(owner)
                        })
                    });
                let label = morpheus::session::execution::scope_worker_label(
                    &pane.agent,
                    &pane.id,
                    &pane.cwd,
                    previous.map(|owner| owner.id.as_str()),
                );
                Some((entity, label, selected))
            })
            .collect::<Vec<_>>();
        if options.is_empty() {
            return Err("There are no worker panes available for this manager.");
        }
        Ok(options)
    }

    pub(super) fn pane_mode(&self, pane: &AgentPane, cx: &App) -> Mode {
        if self.prompt.read(cx).target() == Some(pane.id()) {
            self.prompt.read(cx).mode()
        } else {
            pane.prompt(cx).read(cx).mode()
        }
    }

    pub(crate) fn persist_panes(&mut self, cx: &mut Context<Self>) {
        if self.is_agent_pane {
            return;
        }
        let panes = (!self.agents.panes.is_empty()).then(|| {
            self.agents
                .panes
                .iter()
                .map(|pane| pane.reference(self.pane_mode(pane, cx), cx))
                .collect()
        });
        if self.session.agents_panes == panes {
            self.sync_coworkers(cx);
            return;
        }
        self.session.agents_panes = panes;
        self.session.agents_mode_open = self.session.agents_panes.is_some();
        let old_mode = self.session.execution.primary_mode;
        self.session.execution.retain_panes(
            self.session
                .agents_panes
                .iter()
                .flatten()
                .filter_map(|pane| pane.instance_id()),
        );
        let mode = self
            .session
            .execution
            .primary_mode
            .filter(|mode| Some(*mode) != old_mode);
        let manager_available = self.session.execution.allows_primary_manager();
        self.prompt.update(cx, |prompt, _| {
            if let Some(mode) = mode {
                prompt.set_initial_mode(mode);
            }
            prompt.set_primary_manager_available(manager_available);
        });
        self.sync_coworkers(cx);
        if self.turn.is_none()
            && self.claim_session(cx)
            && let Some(store) = &self.session_store
        {
            store.save_session_async(&self.session);
        }
    }

    /// Hide the focused pane without deleting it: stop its turn, push a
    /// `HiddenPane` onto the session's LIFO stack at its current index, and
    /// remove it from the visible roster and chat split. The bound agent
    /// session stays on disk for a later restore.
    fn focused_pane_id(&self, window: &Window, cx: &App) -> Option<EntityId> {
        if self.is_agent_pane {
            return None;
        }
        if let Some(id) = self
            .prompt
            .read(cx)
            .target()
            .filter(|id| self.agents.chat.contains(*id))
        {
            return Some(id);
        }
        if let Some(id) = self.agents.chat.focused_agent(window, cx).flatten() {
            return Some(id);
        }
        let pane = self.agents.selected()?;
        let focused = self.agents.zoomed
            || self.right_panel.agent_focus.contains_focused(window, cx)
            || pane.prompt(cx).read(cx).is_focused(window);
        focused.then(|| pane.id())
    }

    pub(super) fn hide_focused_agent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(id) = self.focused_pane_id(window, cx) else {
            return false;
        };
        let Some(index) = self
            .agents
            .panes
            .iter()
            .position(|pane| pane.id() == id)
        else {
            return false;
        };
        let pane = &self.agents.panes[index];
        let mode = self.pane_mode(pane, cx);
        let reference = pane.reference(mode, cx);
        let in_chat = self.agents.chat.contains(id);
        if in_chat {
            self.agents.hidden_in_chat.push(id.as_u64());
        }
        self.session.agents_hidden.push(HiddenPane {
            pane: reference,
            index,
            pane_id: id.as_u64(),
        });
        self.detach_agent(id, index, window, cx);
        true
    }

    /// Restore the last hidden pane at its saved position. While a prompt has
    /// focus, Ctrl+Z stays with the editor's undo instead.
    pub(super) fn restore_last_hidden_agent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.is_agent_pane {
            return false;
        }
        let prompt_focused = self.prompt.read(cx).is_focused(window)
            || self
                .agents
                .panes
                .iter()
                .any(|pane| pane.prompt(cx).read(cx).is_focused(window))
            || self
                .agents
                .picker_filter
                .as_ref()
                .is_some_and(|field| field.read(cx).is_focused(window))
            || self
                .turn
                .as_ref()
                .and_then(|turn| turn.question.as_ref())
                .is_some_and(|form| form.has_focus(window, cx));
        if prompt_focused {
            return false;
        }
        let Some(hidden) = self.session.agents_hidden.pop() else {
            return false;
        };
        let agent = hidden.pane.agent().to_owned();
        let reference = hidden.pane.clone();
        let index = hidden.index;
        let in_chat = self
            .agents
            .hidden_in_chat
            .iter()
            .rposition(|id| *id == hidden.pane_id)
            .map(|position| self.agents.hidden_in_chat.remove(position))
            .is_some();
        let Some(id) = self.insert_agent(&agent, Some(&reference), Some(index), cx) else {
            self.session.agents_hidden.push(hidden);
            return false;
        };
        self.persist_panes(cx);
        if in_chat {
            self.attach_chat_pane(id, window, cx);
        } else {
            self.select_agent(id, window, cx);
        }
        cx.notify();
        true
    }

    /// Toggle every reasoning block in the focused conversation. When some
    /// block is expanded, collapse all; when all are collapsed, expand all.
    pub(super) fn toggle_thinking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_agent_pane {
            self.toggle_reasoning(cx);
            return;
        }
        if let Some(id) = self
            .prompt
            .read(cx)
            .target()
            .filter(|id| self.agents.chat.contains(*id))
        {
            if let Some(chat) = self.morpheus_pane(id) {
                chat.update(cx, |chat, cx| chat.toggle_reasoning(cx));
            }
            return;
        }
        if let Some(id) = self.agents.chat.focused_agent(window, cx).flatten() {
            if let Some(chat) = self.morpheus_pane(id) {
                chat.update(cx, |chat, cx| chat.toggle_reasoning(cx));
            }
            return;
        }
        if !self.prompt.read(cx).is_focused(window)
            && let Some(AgentPane::Morpheus(chat)) = self.agents.selected()
        {
            let chat = chat.clone();
            chat.update(cx, |chat, cx| chat.toggle_reasoning(cx));
            return;
        }
        if self.agents.selected.is_some() && !self.prompt.read(cx).is_focused(window) {
            return;
        }
        self.toggle_reasoning(cx);
    }

    fn toggle_reasoning(&mut self, cx: &mut Context<Self>) {
        let any_expanded = self.session.messages.iter().any(|message| {
            message.parts.iter().any(|part| {
                matches!(part, Part::Reasoning(part) if !part.text.trim().is_empty() && !part.collapsed)
            })
        });
        let collapse = any_expanded;
        let mut changed = false;
        for (index, message) in self.session.messages.iter_mut().enumerate() {
            let mut modified = false;
            for part in &mut message.parts {
                if let Part::Reasoning(part) = part
                    && !part.text.trim().is_empty()
                    && part.collapsed != collapse
                {
                    part.collapsed = collapse;
                    modified = true;
                }
            }
            if modified {
                self.transcript.get_mut().invalidate(index);
                changed = true;
            }
        }
        if changed {
            self.persist(None);
            cx.notify();
        }
    }

    pub(super) fn select_agent(
        &mut self,
        id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agents.chat.contains(id) {
            self.agents.set_zoomed(false, cx);
            if !super::right_panel::fits(window) {
                self.right_panel.visibility = Some(false);
            }
            self.focus_chat_pane(Some(id), window, cx);
            return;
        }
        let Some(pane) = self.agents.panes.iter().find(|pane| pane.id() == id) else {
            return;
        };
        if self.agents.selected != Some(id) {
            if let Some(previous) = self.agents.selected() {
                previous.set_expanded(false, cx);
            }
            self.agents.selected = Some(id);
            pane.set_expanded(self.agents.zoomed, cx);
        }
        self.right_panel.view = super::PanelView::Overview;
        self.right_panel.visibility = Some(true);
        pane.focus(window, cx);
        pane.probe_commands(cx);
        cx.notify();
    }

    pub(super) fn close_agent(
        &mut self,
        id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.agents.panes.iter().position(|pane| pane.id() == id) else {
            return;
        };
        self.detach_agent(id, index, window, cx);
    }

    fn detach_agent(
        &mut self,
        id: EntityId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agents.chat.remove(id);
        if self.prompt.read(cx).target() == Some(id) {
            self.focus_chat_pane(None, window, cx);
        }
        self.agents.pane_subscriptions.remove(&id);
        self.update_pane_attention(id, None, cx);
        self.agents.panes.remove(index).stop(cx);
        self.persist_panes(cx);
        if self.agents.selected == Some(id) {
            self.agents.selected = None;
            self.agents.set_zoomed(false, cx);
            if super::right_panel::fits(window) {
                self.focus_prompt(window, cx);
            } else {
                self.right_panel.focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn focus_agent_slot(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = index.checked_sub(1) {
            if let Some(pane) = self.agents.panes.get(index) {
                self.select_agent(pane.id(), window, cx);
            }
        } else {
            self.agents.set_zoomed(false, cx);
            if !super::right_panel::fits(window) {
                self.right_panel.visibility = Some(false);
            }
            self.focus_chat_pane(None, window, cx);
        }
    }

    pub(super) fn toggle_agent_zoom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agents.selected().is_some() {
            self.agents.set_zoomed(!self.agents.zoomed, cx);
            if let Some(pane) = self.agents.selected() {
                pane.focus(window, cx);
            }
            if !self.agents.zoomed {
                self.right_panel.view = super::PanelView::Overview;
                self.right_panel.visibility = Some(true);
            }
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_answers_are_bound_to_the_request_and_turn() {
        let (answer, mut rx) = mpsc::unbounded_channel();
        let mut turn = ExternalTurn {
            generation: 2,
            mode: Mode::Build,
            stop: Arc::new(AtomicBool::new(false)),
            answer,
            coworker: None,
            activity: AgentActivity::Working,
            permission: Some(Permission {
                id: "current".into(),
                title: String::new(),
                arguments: None,
                options: Vec::new(),
            }),
        };
        assert!(!turn.respond(1, "current", PanePermissionAnswer::Cancel));
        assert!(!turn.respond(2, "other", PanePermissionAnswer::Cancel));
        assert!(rx.try_recv().is_err());
        turn.request_stop();
        assert_eq!(rx.try_recv().unwrap(), PanePermissionAnswer::Cancel);
        assert!(!turn.respond(2, "current", PanePermissionAnswer::Selected("allow".into())));
    }
}
