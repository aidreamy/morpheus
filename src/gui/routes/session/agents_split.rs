//! Agent panes owned by one desktop chat. External panes retain a live transport.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui::{
    AnyView, App, AppContext as _, Context, Entity, EntityId, EventEmitter, FocusHandle, Render,
    ScrollHandle, Subscription, Window, div, prelude::*, px,
};
use morpheus::{
    assembly::{agent_runtime, config::AgentConfig},
    coordinator::turn::turn_picks,
    harness::{Mode, agent_mode::map_mode_to_agent},
};
use morpheus_agents::{
    acp::{self, SessionHandle, TurnOutcome},
    events::{AgentPermissionOption, AgentSessionMode, PanePermissionAnswer, SubagentEvent},
    model_picks::ModelPicks,
};
use tokio::sync::{mpsc, oneshot};

use super::{
    Attention, AttentionChanged, Chat, composer_frame, right_panel::Activity,
    split_chat::SplitChat, transcript,
};
use crate::{
    component::prompt::{Prompt, Submitted},
    component::toast::{Toast, ToastVariant},
    theme,
    ui::button,
};

pub(super) const MORPHEUS: &str = "morpheus";
pub(super) const MAX_PANES: usize = 9;

/// The argument tail when `text` is a `/cwd` invocation, `None` otherwise.
/// Only a bare name followed by whitespace (or nothing) is the command: a
/// path like `/cwd/x` is ordinary prose, which the grammar keeps from being
/// hijacked.
pub(super) fn cwd_args(text: &str) -> Option<&str> {
    let rest = text.trim().strip_prefix("/cwd")?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest.trim_start())
    } else {
        None
    }
}

#[derive(Default)]
pub(super) struct AgentsSplit {
    pub(super) panes: Vec<AgentPane>,
    pane_subscriptions: HashMap<EntityId, (Subscription, Subscription)>,
    pub(super) chat: SplitChat,
    pub(super) selected: Option<EntityId>,
    pub(super) zoomed: bool,
    pub(super) picking: bool,
    pub(super) picker_agents: Vec<&'static str>,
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
                    pane.cwd = pane
                        .cwd_override
                        .clone()
                        .unwrap_or_else(|| pane.workspace.clone());
                }),
            }
        }
    }
}

pub(super) enum AgentPane {
    Morpheus(Entity<Chat>),
    External(Entity<ExternalPane>),
}

impl AgentPane {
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
            Self::External(pane) => pane.read(cx).turn.is_some(),
        }
    }

    /// Whether this pane carries a `/cwd` override right now.
    pub(super) fn has_cwd_override(&self, cx: &App) -> bool {
        match self {
            Self::Morpheus(chat) => chat.read(cx).cwd_override.is_some(),
            Self::External(pane) => pane.read(cx).cwd_override.is_some(),
        }
    }

    /// The directory this pane works in right now.
    pub(super) fn cwd(&self, cx: &App) -> String {
        match self {
            Self::Morpheus(chat) => chat.read(cx).cwd().to_string(),
            Self::External(pane) => pane.read(cx).cwd.display().to_string(),
        }
    }

    /// Bind (or clear) this pane's `/cwd` override, returning the short
    /// outcome line. ACP panes close their live session (the workspace's
    /// identity changed); morpheus panes rebuild their config.
    pub(super) fn set_cwd(
        &self,
        cwd: Option<PathBuf>,
        cx: &mut App,
    ) -> Result<String, String> {
        match self {
            Self::Morpheus(chat) => chat.update(cx, |chat, cx| {
                chat.set_cwd_override(cwd, cx)?;
                Ok(format!("cwd: {}", morpheus::agent_cwd::display(std::path::Path::new(chat.cwd()))))
            }),
            Self::External(pane) => pane.update(cx, |pane, cx| {
                pane.set_cwd_override(cwd, cx)?;
                Ok(format!("cwd: {}", morpheus::agent_cwd::display(&pane.cwd)))
            }),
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
                (pane.model.as_deref(), pane.reasoning.as_deref())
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

    pub(super) fn submit(&self, text: &str, mode: Mode, cx: &mut App) {
        self.prompt(cx).clone().update(cx, |prompt, _| {
            prompt.set_initial_mode(mode);
        });
        match self {
            Self::Morpheus(chat) => {
                chat.update(cx, |chat, cx| chat.submit(text.to_owned(), Vec::new(), cx))
            }
            Self::External(pane) => pane.update(cx, |pane, cx| pane.submit(text, cx)),
        }
    }

    pub(super) fn id(&self) -> EntityId {
        match self {
            Self::Morpheus(chat) => chat.entity_id(),
            Self::External(pane) => pane.entity_id(),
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
            Self::Morpheus(chat) => match chat.read(cx).turn.as_ref() {
                Some(turn) if turn.stopping => "Stopping…",
                Some(turn) if turn.question.is_some() => "Needs answer",
                Some(turn) if turn.approval.is_some() => "Needs approval",
                Some(_) => "Running",
                None if chat.read(cx).is_busy() => "Working…",
                None => "Ready",
            },
            Self::External(pane) => pane.read(cx).status(),
        }
    }

    pub(super) fn view(&self) -> AnyView {
        match self {
            Self::Morpheus(chat) => chat.clone().into(),
            Self::External(pane) => pane.clone().into(),
        }
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &App) {
        match self {
            Self::Morpheus(chat) => chat.read(cx).focus_prompt(window, cx),
            Self::External(pane) => pane.read(cx).prompt.read(cx).focus(window),
        }
    }

    pub(super) fn focus_attention(&self, window: &mut Window, cx: &App) {
        match self {
            Self::Morpheus(chat) => chat.read(cx).focus_attention(window, cx),
            Self::External(pane) => pane.read(cx).permission_focus.focus(window),
        }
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
    stop: Arc<AtomicBool>,
    answer: mpsc::UnboundedSender<PanePermissionAnswer>,
    permission: Option<Permission>,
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

pub(super) struct ExternalPane {
    agent: String,
    /// The directory the pane ACTUALLY runs in (`workspace` unless a `/cwd`
    /// override is set). Every session open/prompt uses this field.
    cwd: PathBuf,
    /// The owning chat's workspace directory: what `cwd` returns to when the
    /// `/cwd` override is reset.
    workspace: PathBuf,
    /// The pane's own `/cwd` override, when set.
    cwd_override: Option<PathBuf>,
    prompt: Entity<Prompt>,
    _submitted: Subscription,
    shared_prompt: Option<Entity<Prompt>>,
    session: Option<Arc<LiveSession>>,
    session_id: Option<String>,
    activity: Activity,
    scroll: ScrollHandle,
    turn: Option<ExternalTurn>,
    generation: usize,
    permission_focus: FocusHandle,
    result: Option<String>,
    modes: Option<Vec<AgentSessionMode>>,
    model: Option<String>,
    reasoning: Option<String>,
}

impl EventEmitter<AttentionChanged> for ExternalPane {}

impl ExternalPane {
    fn needs_permission(&self) -> bool {
        self.turn
            .as_ref()
            .is_some_and(|turn| turn.permission.is_some())
    }

    pub(super) fn new(agent: String, cwd: PathBuf, cx: &mut Context<Self>) -> Self {
        let workspace = cwd.clone();
        let prompt = cx.new(|cx| Prompt::agent(&[Mode::Build, Mode::Ask], Mode::Build, cx));
        let submitted = cx.subscribe(&prompt, |pane, _, Submitted(text), cx| {
            pane.submit(text, cx)
        });
        Self {
            agent,
            cwd,
            workspace,
            cwd_override: None,
            prompt,
            _submitted: submitted,
            shared_prompt: None,
            session: None,
            session_id: None,
            activity: Activity::default(),
            scroll: ScrollHandle::new(),
            turn: None,
            generation: 0,
            permission_focus: cx.focus_handle().tab_stop(true),
            result: None,
            modes: None,
            model: None,
            reasoning: None,
        }
    }

    fn status(&self) -> &'static str {
        match &self.turn {
            Some(turn) if turn.stop.load(Ordering::Relaxed) => "Stopping…",
            Some(turn) if turn.permission.is_some() => "Needs approval",
            Some(_) => "Running",
            None => "Ready",
        }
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
        if self.turn.is_some() {
            return Err("The pane is working - run /cwd between messages.".to_string());
        }
        self.cwd = cwd.clone().unwrap_or_else(|| self.workspace.clone());
        self.cwd_override = cwd;
        // Drop the old workspace's live session (its Drop shuts it down);
        // `session_id` survives so the next turn resumes the conversation.
        self.session = None;
        self.result = None;
        cx.notify();
        Ok(())
    }

    fn submit(&mut self, text: &str, cx: &mut Context<Self>) {
        // `/cwd` is the pane's own directory move, never the agent's prompt:
        // intercept it before any turn is dispatched (a harness has no such
        // command, and sending it would just confuse the agent).
        if let Some(args) = cwd_args(text) {
            if self.shared_prompt.is_none() {
                self.prompt.update(cx, Prompt::clear_field);
            }
            self.result = Some(match self.apply_cwd_command(args, cx) {
                Ok(message) | Err(message) => message,
            });
            cx.notify();
            return;
        }
        if self.turn.is_some() || text.trim().is_empty() {
            return;
        }
        let input = text.to_owned();
        let agent = self.agent.clone();
        let cwd = self.cwd.clone();
        let resume = self.session_id.clone();
        let existing = self.session.clone();
        let mode = self.prompt.read(cx).mode();
        let modes = self.modes.clone();
        if self.shared_prompt.is_none() {
            self.prompt.update(cx, Prompt::clear_field);
        }
        self.prompt
            .update(cx, |prompt, cx| prompt.set_busy(true, cx));
        self.activity.apply(SubagentEvent::UserMessage {
            text: input.clone(),
        });
        self.result = None;
        self.scroll.scroll_to_bottom();
        self.generation += 1;
        let generation = self.generation;
        let stop = Arc::new(AtomicBool::new(false));
        let (answer, permission_rx) = mpsc::unbounded_channel();
        let (opened_tx, opened_rx) = oneshot::channel();
        let (events, mut updates) = mpsc::unbounded_channel();
        self.turn = Some(ExternalTurn {
            generation,
            stop: stop.clone(),
            answer,
            permission: None,
        });
        cx.notify();

        let worker = agent_runtime().spawn(async move {
            let (open_agent, open_cwd, open_resume) = (agent.clone(), cwd.clone(), resume.clone());
            let (session, picks) = tokio::task::spawn_blocking(move || {
                let picks = ModelPicks::new(&morpheus::setup::data_dir_override().join("agents"));
                let picks = turn_picks(None, &[], picks.get(&open_agent));
                let session = match existing {
                    Some(session) if session.0.is_alive() && session.0.matches_cwd(&open_cwd) => {
                        session
                    }
                    other => {
                        if let Some(old) = other {
                            old.0.shutdown();
                        }
                        Arc::new(LiveSession(acp::open_session(
                            &open_agent,
                            open_resume,
                            open_cwd,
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
                    &picks,
                    mapped.as_deref(),
                    Some(permission_rx),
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
        let following = self.scroll.offset().y + self.scroll.max_offset().height <= px(24.);
        let Some(turn) = self
            .turn
            .as_mut()
            .filter(|turn| turn.generation == generation)
        else {
            return;
        };
        match event {
            SubagentEvent::Modes { modes, .. } => self.modes = Some(modes),
            SubagentEvent::SessionModel {
                model,
                model_label,
                reasoning,
                ..
            } => {
                self.model = model_label.or(model);
                self.reasoning = reasoning;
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
                if !self.activity.apply(event) {
                    return;
                }
                if following {
                    self.scroll.scroll_to_bottom();
                }
            }
        }
        cx.notify();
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
        let stopping = self
            .turn
            .take()
            .is_some_and(|turn| turn.stop.load(Ordering::Relaxed));
        if had_permission {
            cx.emit(AttentionChanged);
        }
        self.prompt
            .update(cx, |prompt, cx| prompt.set_busy(false, cx));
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
                    {
                        self.activity.push_text(false, &outcome.output);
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
        let theme = theme::current(cx);
        let split = self.shared_prompt.is_some();
        let expanded = split || self.prompt.read(cx).agent_expanded();
        let body = div()
            .on_key_down(cx.listener(|pane, event: &gpui::KeyDownEvent, window, cx| {
                let modifiers = event.keystroke.modifiers;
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
                    pane.permission_focus.focus(window);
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
                    .child(format!("Allow {}?", permission.title))
                    .children(permission.arguments.as_ref().map(|args| {
                        div()
                            .max_h(px(100.))
                            .id("external-permission-arguments")
                            .overflow_y_scroll()
                            .text_color(theme.muted)
                            .child(args.to_string())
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
                                                    .focus(window);
                                            }
                                        }))
                                }),
                        ),
                    )
            });
        if expanded {
            let status = self
                .result
                .as_deref()
                .or_else(|| self.turn.as_ref().map(|_| self.status()));
            // The `/cwd` button is the pane's own directory control: clicking
            // it starts the edit in whichever prompt serves this pane (the
            // shared one in a split, its own otherwise).
            let cwd_button = button(
                theme,
                "external-cwd",
                format!("cwd · {}", morpheus::agent_cwd::label(&self.cwd)),
            )
            .on_click(cx.listener(|pane, _, window, cx| {
                let prompt = pane.shared_prompt.clone().unwrap_or_else(|| pane.prompt.clone());
                prompt.update(cx, |prompt, cx| prompt.set_text("/cwd ", cx));
                prompt.read(cx).focus(window);
            }));
            return body
                .child(transcript::frame(
                    theme,
                    &self.scroll,
                    self.activity.render_chat(theme),
                ))
                .child(composer_frame(false, |footer| {
                    footer
                        .children(permission)
                        .children(status.map(|status| {
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .mb(px(8.))
                                .text_size(px(12.))
                                .text_color(theme.muted)
                                .child(status.to_owned())
                                .when(!split && self.turn.is_some(), |line| {
                                    line.child(
                                        button(theme, "stop-external-agent", "Stop")
                                            .on_click(cx.listener(|pane, _, _, cx| pane.stop(cx))),
                                    )
                                })
                        }))
                        .children((!split).then(|| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .mb(px(6.))
                                .child(cwd_button)
                        }))
                        .children((!split).then(|| self.prompt.clone()))
                }));
        }
        body.children(permission)
            .child(
                div()
                    .id("agent-activity")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(7.))
                            .children(self.activity.render(theme)),
                    ),
            )
            .children(
                self.result
                    .clone()
                    .map(|result| div().text_color(theme.muted).child(result)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().child(self.prompt.clone()))
                    .children((!split).then(|| {
                        button(
                            theme,
                            "external-cwd",
                            format!("cwd · {}", morpheus::agent_cwd::label(&self.cwd)),
                        )
                        .on_click(cx.listener(|pane, _, window, cx| {
                            pane.prompt.update(cx, |prompt, cx| prompt.set_text("/cwd ", cx));
                            pane.prompt.read(cx).focus(window);
                        }))
                    }))
                    .child(if self.turn.is_some() {
                        button(theme, "stop-external-agent", "Stop")
                            .on_click(cx.listener(|pane, _, _, cx| pane.stop(cx)))
                    } else {
                        button(theme, "send-external-agent", "Send").on_click(cx.listener(
                            |pane, _, window, cx| {
                                pane.prompt
                                    .update(cx, |prompt, cx| prompt.submit(window, cx))
                            },
                        ))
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
        let pane = if agent.eq_ignore_ascii_case(MORPHEUS) {
            AgentPane::Morpheus(cx.new(|cx| Chat::new_agent_pane(self.config.clone(), cx)))
        } else {
            let Some(agent) = acp::all_agent_names()
                .into_iter()
                .find(|known| known.eq_ignore_ascii_case(agent))
            else {
                self.toast(
                    Toast::new(
                        format!("Unknown agent {agent}. Use /agents to open the picker."),
                        ToastVariant::Warning,
                    ),
                    cx,
                );
                return None;
            };
            let cwd = PathBuf::from(self.cwd());
            AgentPane::External(cx.new(|cx| ExternalPane::new(agent.to_owned(), cwd, cx)))
        };
        let id = pane.id();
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
        let mut model = None::<String>;
        let mut reasoning = None::<String>;
        let mut refresh = move |owner: &mut Chat, cx: &mut Context<Chat>| {
            let Some(pane) = owner.agents.panes.iter().find(|pane| pane.id() == id) else {
                return;
            };
            let next_status = pane.status(cx);
            let (next_model, next_reasoning) = pane.model_details(cx);
            // Streaming transcript updates only need to redraw their own pane.
            if status != next_status
                || model.as_deref() != next_model
                || reasoning.as_deref() != next_reasoning
            {
                status = next_status;
                model = next_model.map(str::to_owned);
                reasoning = next_reasoning.map(str::to_owned);
                owner.agent_pane_changed(id, cx);
            }
        };
        let changes = match &pane {
            AgentPane::Morpheus(chat) => cx.observe(chat, move |owner, _, cx| refresh(owner, cx)),
            AgentPane::External(pane) => cx.observe(pane, move |owner, _, cx| refresh(owner, cx)),
        };
        self.agents
            .pane_subscriptions
            .insert(id, (subscription, changes));
        self.agents.panes.push(pane);
        self.agents.picking = false;
        Some(id)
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
        self.agents.chat.remove(id);
        if self.prompt.read(cx).target() == Some(id) {
            self.focus_chat_pane(None, window, cx);
        }
        self.agents.pane_subscriptions.remove(&id);
        self.update_pane_attention(id, None, cx);
        self.agents.panes.remove(index).stop(cx);
        if self.agents.selected == Some(id) {
            self.agents.selected = None;
            self.agents.set_zoomed(false, cx);
            if super::right_panel::fits(window) {
                self.focus_prompt(window, cx);
            } else {
                self.right_panel.focus.focus(window);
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
            stop: Arc::new(AtomicBool::new(false)),
            answer,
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
