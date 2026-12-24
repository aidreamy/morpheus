//! Per-chat control state: saved sessions, the open session, mode, live ACP
//! handles and stop signal.
//!
//! Every chat has exactly one [`ChatControl`]. It is created on the first
//! message from that chat and shared by the router (which answers commands and
//! routes messages) and the concurrent turns. Commands can inspect or update
//! chat state while an agent is working.
//!
//! A chat has saved sessions. One may be open at a time; opening one is always
//! explicit (`/session -c <id>`), never an automatic restart resume. Each
//! session owns its roster, ACP bindings, working directories and main context.
//! Changes are persisted on every mutation. A failed write is reported back to
//! the user (the in-memory state stays authoritative for the running process).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use morpheus_agents::acp::{self, SessionHandle};
use morpheus_agents::events::{AgentConfigOption, AgentSessionMode};
use morpheus_agents::model_picks::ModelPicks;

use crate::harness::{ContextManagerState, Mode};
use crate::setup::{Setup, SkillsConfig, data_dir_override};

use super::commands::{self, Action, AgentCommand, CwdCommand, IncomingCommand, SessionCommand};
use super::executor::{self, AcpSession, AcpTurnResult};
use super::mode;
use super::selection;
use super::state::{ChatStore, STATE_VERSION, StoredChat, StoredSession};
use crate::agent_profiles::{
    AgentObservation, AgentProfile, Confidence, ConfidenceCommand, ConfidencePreferences,
};

#[derive(Default)]
struct PendingTurns {
    count: usize,
    main: usize,
    instances: HashMap<String, usize>,
}

/// Keeps the routed targets and their session stable until execution ends.
pub(super) struct TurnReservation {
    pending: Arc<Mutex<PendingTurns>>,
    key: Option<String>,
    pub(super) stop: Arc<AtomicBool>,
}

impl Drop for TurnReservation {
    fn drop(&mut self) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        pending.count -= 1;
        match self.key.take() {
            Some(key) => {
                if let std::collections::hash_map::Entry::Occupied(mut entry) =
                    pending.instances.entry(key)
                {
                    *entry.get_mut() -= 1;
                    if *entry.get() == 0 {
                        entry.remove();
                    }
                }
            }
            None => pending.main -= 1,
        }
    }
}

/// The display name can change while a turn is running. Keep the stable ID
/// and read the latest name without waiting for disk writes or chat commands.
#[derive(Clone)]
pub(super) struct SessionLabel {
    id: String,
    name: Arc<Mutex<Option<String>>>,
}

impl SessionLabel {
    pub(super) fn reply(&self, body: String) -> String {
        let name = self.name.lock().unwrap_or_else(|error| error.into_inner());
        match name.as_deref() {
            Some(name) => format!("*Session {name}* (`{}`)\n\n{body}", self.id),
            None => format!("*Session* `{}`\n\n{body}", self.id),
        }
    }
}

struct LiveSession {
    label: SessionLabel,
    mode: Mode,
    acp: HashMap<String, AcpSession>,
    observations: HashMap<String, AgentObservation>,
    stop: Arc<AtomicBool>,
    pending: Arc<Mutex<PendingTurns>>,
}

impl LiveSession {
    fn new(session: &StoredSession, mode: Mode) -> Self {
        Self {
            label: SessionLabel {
                id: session.id.clone(),
                name: Arc::new(Mutex::new(session.name.clone())),
            },
            mode,
            acp: HashMap::new(),
            observations: HashMap::new(),
            stop: Arc::default(),
            pending: Arc::default(),
        }
    }

    fn has_pending_turns(&self) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .count
            != 0
    }

    fn shutdown(&mut self) {
        for (_, agent) in self.acp.drain() {
            agent.shutdown();
        }
        self.observations.clear();
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Mode, saved sessions, open session and cancellation for one chat.
pub struct ChatControl {
    store: ChatStore,
    chat_key: String,
    mode: Mode,
    installed: Vec<String>,
    registered: Vec<String>,
    /// Saved sessions for this chat (including the open one once it exists).
    history: Vec<StoredSession>,
    /// Id of the open session, chosen in memory only (never auto-restored).
    active: Option<String>,
    confidence: ConfidencePreferences,
    live: HashMap<String, LiveSession>,
    /// The `setup.json` default for simulated typing, used until the chat
    /// makes its own `/human` choice.
    humanize_default: bool,
    /// The chat's own `/human` choice, persisted; `None` until it is used.
    humanize_choice: Option<bool>,
    /// Where `/agent model` writes its picks (injected by tests).
    model_dir: PathBuf,
    /// Skill discovery config + workspace cwd for `/skill` and `/skill:<name>`.
    skills_config: SkillsConfig,
    skills_cwd: String,
}

impl ChatControl {
    /// Load a chat's persisted state, resolving the installed agents now.
    pub async fn load(
        store: ChatStore,
        chat_key: String,
        initial_mode: Mode,
        humanize_default: bool,
        skills_config: SkillsConfig,
        skills_cwd: String,
    ) -> Self {
        let installed = acp::installed_agents_snapshot()
            .into_iter()
            .map(str::to_string)
            .collect();
        let registered = acp::all_agent_names()
            .into_iter()
            .map(str::to_string)
            .collect();
        let mut control = Self::with_agents_at(
            store,
            chat_key,
            initial_mode,
            installed,
            registered,
            data_dir_override().join("agents"),
            humanize_default,
        )
        .await;
        control.skills_config = skills_config;
        control.skills_cwd = skills_cwd;
        control
    }

    /// [`Self::load`] with the agent registry, model-pick directory and the
    /// simulated-typing default injected: the testable core.
    pub async fn with_agents_at(
        store: ChatStore,
        chat_key: String,
        initial_mode: Mode,
        installed: Vec<String>,
        registered: Vec<String>,
        model_dir: PathBuf,
        humanize_default: bool,
    ) -> Self {
        let state = store.load(&chat_key).await;
        let history = state
            .sessions
            .into_iter()
            .map(|mut session| {
                session.roster = selection::sanitize_roster(session.roster);
                prune_bindings(&mut session);
                session
            })
            .collect();
        Self {
            store,
            chat_key,
            mode: initial_mode,
            installed,
            registered,
            history,
            active: None,
            confidence: state.confidence,
            live: HashMap::new(),
            humanize_default,
            humanize_choice: state.humanize,
            model_dir,
            skills_config: SkillsConfig::default(),
            skills_cwd: String::new(),
        }
    }

    fn session(&self, id: &str) -> Option<&StoredSession> {
        self.history.iter().find(|session| session.id == id)
    }

    fn session_mut(&mut self, id: &str) -> Option<&mut StoredSession> {
        self.history.iter_mut().find(|session| session.id == id)
    }

    pub(super) fn active_id(&self) -> Option<&str> {
        self.active.as_deref()
    }

    fn active_session(&self) -> Option<&StoredSession> {
        self.active_id().and_then(|id| self.session(id))
    }

    fn active_session_mut(&mut self) -> Option<&mut StoredSession> {
        let id = self.active.clone()?;
        self.session_mut(&id)
    }

    pub(super) fn ensure_active_id(&mut self) -> &str {
        if self.active.is_none() {
            let session = new_session(&self.history);
            self.active = Some(session.id.clone());
            self.history.push(session);
        }
        self.active
            .as_deref()
            .expect("an active session was assigned")
    }

    fn ensure_active(&mut self) -> &mut StoredSession {
        let id = self.ensure_active_id().to_owned();
        self.session_mut(&id).expect("the active session is stored")
    }

    pub(super) fn resolve_session(&self, reference: &str) -> Option<&str> {
        self.session(reference)
            .or_else(|| {
                let reference = reference.to_lowercase();
                self.history.iter().find(|session| {
                    session
                        .name
                        .as_ref()
                        .is_some_and(|name| name.to_lowercase() == reference)
                })
            })
            .map(|session| session.id.as_str())
    }

    pub(super) fn no_session(reference: &str) -> String {
        format!("No saved session `{reference}` in this chat. Send `/sessions` to list them.")
    }

    pub(super) fn touch_session(&mut self, id: &str, input: &str) {
        let session = self
            .session_mut(id)
            .expect("turns belong to a saved session");
        if session.title.is_empty() {
            session.title = title_from_input(input);
        }
        session.updated_at = now_ms();
    }

    fn live_session(&mut self, id: &str) -> &mut LiveSession {
        let history = &self.history;
        let mode = self.mode;
        self.live.entry(id.to_string()).or_insert_with(|| {
            let session = history
                .iter()
                .find(|session| session.id == id)
                .expect("live state belongs to a saved session");
            LiveSession::new(session, mode)
        })
    }

    pub(super) fn session_label(&mut self, id: &str) -> SessionLabel {
        self.live_session(id).label.clone()
    }

    fn shutdown_active(&mut self) {
        if let Some(id) = self.active.as_ref()
            && let Some(live) = self.live.get_mut(id)
        {
            live.shutdown();
        }
    }

    fn has_pending_turns(&self, id: &str) -> bool {
        self.live
            .get(id)
            .is_some_and(LiveSession::has_pending_turns)
    }

    /// The mode the next turn runs in.
    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode_for(self.active_id())
    }

    pub(super) fn mode_for(&self, id: Option<&str>) -> Mode {
        id.and_then(|id| self.live.get(id))
            .map_or(self.mode, |session| session.mode)
    }

    /// The selected instances of the open session (empty when none is open).
    #[must_use]
    pub fn roster(&self) -> &[String] {
        self.roster_for(self.active_id())
    }

    /// Whether the chat shows a typing indicator while an agent works:
    /// the chat's own `/human` choice, else the `setup.json` default.
    #[must_use]
    pub fn humanize(&self) -> bool {
        self.humanize_choice.unwrap_or(self.humanize_default)
    }

    /// Installed and registered agents, snapshotted at chat creation.
    #[must_use]
    pub fn installed(&self) -> &[String] {
        &self.installed
    }

    pub(super) fn roster_for(&self, id: Option<&str>) -> &[String] {
        id.and_then(|id| self.session(id))
            .map_or(&[], |session| session.roster.as_slice())
    }

    pub(super) fn context(&self, id: &str) -> Option<ContextManagerState> {
        self.session(id).and_then(|session| session.context.clone())
    }

    fn binding(&self, id: &str, key: &str) -> Option<String> {
        self.session(id)
            .and_then(|session| session.acp_sessions.get(key).cloned())
    }

    fn session_id(&self, key: &str) -> Option<String> {
        self.active_id().and_then(|id| self.binding(id, key))
    }

    pub(super) fn pane_cwd_or(&self, id: &str, key: &str, workspace: &str) -> PathBuf {
        self.session(id)
            .and_then(|session| session.cwds.get(key).cloned())
            .unwrap_or_else(|| executor::session_cwd(workspace))
    }

    /// Reserve an execution target under the chat's admission lock.
    pub(super) fn reserve_turn(
        &mut self,
        id: &str,
        key: Option<String>,
    ) -> Option<TurnReservation> {
        // One active request and one waiting request per target.
        const MAX_PENDING_PER_TARGET: usize = 2;
        let live = self.live_session(id);
        let mut pending = live
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let count = match &key {
            Some(key) => pending.instances.entry(key.clone()).or_default(),
            None => &mut pending.main,
        };
        if *count >= MAX_PENDING_PER_TARGET {
            return None;
        }
        *count += 1;
        pending.count += 1;
        Some(TurnReservation {
            pending: Arc::clone(&live.pending),
            key,
            stop: Arc::clone(&live.stop),
        })
    }

    /// A user-facing refusal when any of `keys` is in the middle of a turn.
    fn refuse_if_busy(&self, keys: &[String], command: &str) -> Option<String> {
        let live = self.active_id().and_then(|id| self.live.get(id))?;
        let pending = live
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let busy: Vec<&String> = keys
            .iter()
            .filter(|key| pending.instances.contains_key(key.as_str()))
            .collect();
        if busy.is_empty() {
            return None;
        }
        let names = busy
            .iter()
            .map(|key| format!("`{key}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let (verb, pronoun) = if busy.len() == 1 {
            ("is", "its")
        } else {
            ("are", "their")
        };
        Some(format!(
            "{names} {verb} running a turn or waiting to start one, so {command} was not applied: closing \
             {pronoun} session would cancel that work. Wait for the turn to finish, or send \
             `/stop` first, then repeat the command."
        ))
    }

    /// Ensure the open session has a live ACP instance for `key`, opening or
    /// resuming it only when needed. Returns what a turn needs; the live
    /// session stays owned here so destructive commands can close it.
    pub(super) fn open_acp(
        &mut self,
        id: &str,
        agent: &str,
        key: &str,
        cwd: &Path,
    ) -> Result<(SessionHandle, Vec<AgentSessionMode>, Vec<AgentConfigOption>), String> {
        if !self.roster_for(Some(id)).iter().any(|name| name == agent) {
            return Err(format!(
                "`{agent}` is no longer selected in session `{id}`."
            ));
        }
        let resume = self.binding(id, key);
        let live = self.live_session(id);
        if let Some(session) = live.acp.get(key)
            && session.is_usable(cwd)
        {
            return Ok((
                session.handle(),
                session.modes.clone(),
                session.config_options.clone(),
            ));
        }
        if let Some(stale) = live.acp.remove(key) {
            stale.shutdown();
        }
        let session = AcpSession::open(agent, resume, cwd)?;
        let handle = session.handle();
        let modes = session.modes.clone();
        let options = session.config_options.clone();
        live.acp.insert(key.to_string(), session);
        Ok((handle, modes, options))
    }

    /// Fold a finished ACP turn into its original session.
    pub(super) fn absorb_acp_turn(&mut self, id: &str, key: &str, result: &AcpTurnResult) {
        let live = self.live_session(id);
        if let Some(session) = live.acp.get_mut(key) {
            session.absorb(result);
            live.observations
                .entry(key.to_string())
                .or_default()
                .merge_from(result.observation.clone());
        }
        if result.failed {
            if let Some(session) = live.acp.remove(key) {
                session.shutdown();
            }
        } else if let Some(binding) = &result.session_id {
            self.record_session(id, key, binding.clone());
        }
    }

    /// A late result may only update a binding still selected in its session.
    fn record_session(&mut self, id: &str, key: &str, binding: String) {
        let agent = key.split('#').next().unwrap_or_default();
        if let Some(session) = self.session_mut(id)
            && session.roster.iter().any(|name| name == agent)
        {
            session.acp_sessions.insert(key.to_string(), binding);
        }
    }

    pub(super) async fn save_turn(
        &mut self,
        id: &str,
        context: Option<ContextManagerState>,
    ) -> Result<(), String> {
        if let Some(context) = context
            && let Some(session) = self.session_mut(id)
        {
            session.context = Some(context);
        }
        self.persist().await
    }

    /// `/stop` affects only the addressed session, or the active one by default.
    fn stop_running(&mut self, target: Option<&str>) -> String {
        let id = match target {
            Some(target) => match self.resolve_session(target) {
                Some(id) => id,
                None => return Self::no_session(target),
            },
            None => match self.active_id() {
                Some(id) => id,
                None => return "Nothing is running.".to_string(),
            },
        };
        let id = id.to_string();
        let Some(live) = self
            .live
            .get_mut(&id)
            .filter(|live| live.has_pending_turns())
        else {
            return "Nothing is running.".to_string();
        };
        let old = std::mem::take(&mut live.stop);
        old.store(true, Ordering::SeqCst);
        if target.is_some() {
            format!("Stop requested for session `{id}`.")
        } else {
            "Stop requested.".to_string()
        }
    }

    /// Answer one slash command. Never runs a turn.
    pub async fn handle_command(&mut self, command: IncomingCommand) -> String {
        match command.action() {
            Action::Help => self.help_text(),
            Action::SkillsList => self.skills_card(),
            Action::Skill(name) => match self.resolve_skill_prompt(&name) {
                Ok(prompt) => prompt,
                Err(message) => message,
            },
            Action::SetMode(mode) => self.set_mode(mode),
            Action::Agent(command) => self.agent_command(command).await,
            Action::Session(command) => self.session_command(command).await,
            Action::Confidence(command) => self.confidence_command(command).await,
            Action::Humanize(enabled) => self.human_command(enabled).await,
            Action::Stop(target) => self.stop_running(target.as_deref()),
            Action::Cwd(command) => self.cwd_command(command).await,
            Action::Usage(message) => message,
        }
    }

    /// The `/help` body, merged with the commands advertised by the selected
    /// external agents. Local commands come first; each selected instance
    /// keeps the agent's exact published spellings under its own label.
    #[must_use]
    pub fn help_text(&self) -> String {
        let mut text = commands::help_text();
        let mut sections = Vec::new();
        for entry in selection::entries(self.roster()) {
            let key = selection::instance_key(&entry.agent, entry.index);
            let Some(advertised) = self
                .observation(self.active_id(), &key)
                .and_then(|observed| observed.commands.as_ref())
            else {
                continue;
            };
            let commands: Vec<String> = advertised
                .iter()
                .filter(|name| !crate::coordinator::agent_commands::is_blocked(&entry.agent, name))
                .map(|name| format!("/{}", name.trim_start_matches('/')))
                .collect();
            if commands.is_empty() {
                continue;
            }
            sections.push(format!(
                "• *{}*: {}",
                selection::instance_label(&entry.agent, entry.index, entry.total),
                commands.join(", ")
            ));
        }
        if !sections.is_empty() {
            text.push_str("\n\nExternal agent commands:\n");
            text.push_str(&sections.join("\n"));
            text.push_str(
                "\nAddress an agent explicitly: `@claude /command` (commands without a matching \
                 local command can also be sent unaddressed).",
            );
        }
        text
    }

    fn observation(&self, id: Option<&str>, key: &str) -> Option<&AgentObservation> {
        self.live.get(id?)?.observations.get(key)
    }

    fn observed_commands(
        &self,
        id: Option<&str>,
        agent: &str,
        index: usize,
    ) -> Vec<morpheus_agents::events::AgentCommand> {
        let key = selection::instance_key(agent, index);
        self.observation(id, &key)
            .and_then(|observed| observed.commands.as_ref())
            .map(|commands| {
                commands
                    .iter()
                    .map(|name| morpheus_agents::events::AgentCommand {
                        name: name.trim_start_matches('/').to_owned(),
                        description: String::new(),
                        input_hint: None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn map_external_command(
        &self,
        id: Option<&str>,
        agent: &str,
        index: usize,
        name: &str,
        args: &str,
    ) -> Option<String> {
        use crate::coordinator::agent_commands::{is_blocked, published_command};

        if is_blocked(agent, name) {
            return None;
        }
        let advertised = self.observed_commands(id, agent, index);
        let name = &published_command(&advertised, name)?.name;
        if is_blocked(agent, name) {
            return None;
        }
        Some(if args.is_empty() {
            format!("/{name}")
        } else {
            format!("/{name} {args}")
        })
    }

    /// Map an addressed external-agent route's body to the exact command
    /// spelling that agent advertised (e.g. `@claude /models` -> `/model`).
    #[must_use]
    pub(super) fn map_external_route(
        &self,
        id: Option<&str>,
        route: selection::Route,
    ) -> selection::Route {
        match route {
            selection::Route::Agent {
                agent,
                index,
                total,
                body,
            } => selection::Route::Agent {
                body: commands::split_slash(&body)
                    .and_then(|(name, args)| {
                        self.map_external_command(id, &agent, index, &name, &args)
                    })
                    .unwrap_or(body),
                agent,
                index,
                total,
            },
            selection::Route::AgentFanout { targets, body } => {
                let mapped = commands::split_slash(&body).and_then(|(name, args)| {
                    let mut bodies = targets.iter().map(|entry| {
                        self.map_external_command(id, &entry.agent, entry.index, &name, &args)
                    });
                    let first = bodies.next()??;
                    bodies
                        .all(|body| body.as_ref() == Some(&first))
                        .then_some(first)
                });
                selection::Route::AgentFanout {
                    targets,
                    body: mapped.unwrap_or(body),
                }
            }
            other => other,
        }
    }

    /// Route an unaddressed slash command to the selected external agent(s)
    /// that advertise it (or an equivalent mapped spelling). Returns `None`
    /// when no selected agent knows the command.
    #[must_use]
    pub(super) fn external_slash_route(
        &self,
        id: Option<&str>,
        name: &str,
        args: &str,
    ) -> Option<selection::Route> {
        let mut matches = Vec::new();
        for entry in selection::entries(self.roster_for(id)) {
            if let Some(body) = self.map_external_command(id, &entry.agent, entry.index, name, args)
            {
                matches.push((entry, body));
            }
        }
        match matches.len() {
            0 => None,
            1 => {
                let (entry, body) = matches.pop()?;
                Some(selection::Route::Agent {
                    agent: entry.agent,
                    index: entry.index,
                    total: entry.total,
                    body,
                })
            }
            _ => {
                let first = matches.first()?.1.clone();
                if matches.iter().all(|(_, body)| *body == first) {
                    Some(selection::Route::AgentFanout {
                        targets: matches.into_iter().map(|(entry, _)| entry).collect(),
                        body: first,
                    })
                } else {
                    Some(selection::Route::Hint(format!(
                        "Several external agents advertise `/{name}` with different spellings. Address one explicitly, e.g. `@{} /{name}`.",
                        matches[0].0.agent
                    )))
                }
            }
        }
    }

    /// Resolve a skill name into the prompt that runs on the agent.
    ///
    /// # Errors
    /// Returns the user-facing reason when the skill does not exist.
    pub fn resolve_skill_prompt(&self, name: &str) -> Result<String, String> {
        crate::skill_command::resolve_prompt(&self.skills_config, &self.skills_cwd, name)
    }

    /// The `/skill` / `/skills` information card.
    fn skills_card(&self) -> String {
        let entries = crate::skill_command::entries(&self.skills_config, &self.skills_cwd);
        crate::skill_command::info_card(&entries)
    }

    /// The `/mode` behavior, unchanged from the single-agent surface: the
    /// selection is a global preference, restored on the next start.
    fn set_mode(&mut self, mode: Mode) -> String {
        self.mode = mode;
        if let Some(id) = self.active.clone() {
            self.live_session(&id).mode = mode;
        }
        let mut setup = Setup::load();
        setup.set_mode_selection(mode);
        if mode == Mode::Command {
            "Mode set to *command*. Send a shell command as your next message; \
             no LLM call is made. Use `/mode build` to return to the agent."
                .to_string()
        } else {
            format!(
                "Mode set to *{}*.\n{}",
                mode::name(mode),
                mode::description(mode)
            )
        }
    }

    /// `/human`: report or persist the simulated-typing choice.
    async fn human_command(&mut self, enabled: Option<bool>) -> String {
        let current = self.humanize();
        let Some(enabled) = enabled else {
            return format!(
                "Simulated typing is *{}*. Send `/human on` or `/human off` to change it.",
                if current { "on" } else { "off" }
            );
        };
        if enabled == current {
            return format!(
                "Simulated typing is already *{}*.",
                if enabled { "on" } else { "off" }
            );
        }

        let previous = self.humanize_choice;
        self.humanize_choice = Some(enabled);
        match self.persist().await {
            Ok(()) => {
                if enabled {
                    "Simulated typing is *on* for this chat. Replies will show a “typing…” \
                     state while the agent is working. Replies are sent as soon as they are ready."
                        .to_string()
                } else {
                    "The typing indicator is *off* for this chat.".to_string()
                }
            }
            Err(error) => {
                self.humanize_choice = previous;
                format!("Could not save the typing setting: {error}")
            }
        }
    }

    /// The selected instances, with the model and session state `/agent ls`
    /// shows. Resolved here because rendering must not touch the disk.
    fn summaries(&self) -> Vec<selection::AgentSummary> {
        selection::entries(self.roster())
            .into_iter()
            .map(|entry| selection::AgentSummary {
                model: self.model_pick(&entry.agent),
                session: self
                    .session_id(&selection::instance_key(&entry.agent, entry.index))
                    .is_some(),
                agent: entry.agent,
                index: entry.index,
                total: entry.total,
            })
            .collect()
    }

    /// The success message for `/agent <names>`: the roster plus the exact
    /// way to talk to the selected agents.
    fn selection_message(&self) -> String {
        format!(
            "External agents selected: {}.\n{}\nAdd more: `/agent <name>` (keeps the current \
             ones)\nList: `/agent ls` - remove one: `/agent remove <name>` - stop all: \
             `/agent off`",
            selection::render_roster(self.roster()),
            self.talk_example()
        )
    }

    /// A copy-pasteable addressing example for the first selected instance.
    fn talk_example(&self) -> String {
        match selection::entries(self.roster()).first() {
            Some(entry) if entry.total > 1 => format!(
                "Talk to one: `@{}#{} your message`\nSend to all selected: `@all your \
                 message`\nNo prefix goes to the main agent (morpheus).",
                entry.agent, entry.index
            ),
            Some(entry) => format!(
                "Talk to it: `@{} your message`\nSend to all selected: `@all your \
                 message`\nNo prefix goes to the main agent (morpheus).",
                entry.agent
            ),
            None => "No prefix goes to the main agent (morpheus).".to_string(),
        }
    }

    /// The persisted model pick for `agent`, without creating the store.
    fn model_pick(&self, agent: &str) -> Option<String> {
        if !self.model_dir.exists() {
            return None;
        }
        ModelPicks::new(&self.model_dir)
            .get(agent)
            .map(str::to_string)
    }

    pub(super) fn agent_profiles(
        &self,
        id: Option<&str>,
        cwd: &std::path::Path,
    ) -> Vec<AgentProfile> {
        let picks = ModelPicks::new(&self.model_dir);
        selection::entries(self.roster_for(id))
            .into_iter()
            .map(|entry| {
                let key = selection::instance_key(&entry.agent, entry.index);
                let specified = picks.get(&entry.agent);
                let observed = self.observation(id, &key).filter(|observed| {
                    specified.is_none_or(|model| observed.model.as_deref() == Some(model))
                });
                let mut profile = AgentProfile {
                    id: if entry.total > 1 {
                        key.clone()
                    } else {
                        entry.agent.clone()
                    },
                    agent: entry.agent,
                    model: observed
                        .and_then(|info| info.model.clone())
                        .or_else(|| specified.map(str::to_owned)),
                    provider: observed.and_then(|info| info.provider.clone()),
                    reasoning: observed.and_then(|info| info.reasoning.clone()),
                    mode: format!("{:?}", self.mode_for(id)),
                    cwd: id
                        .and_then(|id| self.session(id))
                        .and_then(|session| session.cwds.get(&key).cloned())
                        .unwrap_or_else(|| cwd.to_path_buf()),
                    bound: id.and_then(|id| self.binding(id, &key)).is_some(),
                    commands: observed
                        .and_then(|info| info.commands.clone())
                        .unwrap_or_default(),
                    observed: observed.map(|info| info.tools.clone()).unwrap_or_default(),
                    ..Default::default()
                };
                profile.confidence = self.confidence.get(&profile);
                profile
            })
            .collect()
    }

    async fn confidence_command(&mut self, command: ConfidenceCommand) -> String {
        let profiles = self.agent_profiles(self.active_id(), std::path::Path::new("."));
        if profiles.is_empty() {
            return "Select an external agent with `/agent` first.".into();
        }
        let find = |name: &str| {
            profiles.iter().find(|profile| {
                profile.id == name
                    || (!profile.id.contains('#')
                        && name.strip_suffix("#1") == Some(profile.id.as_str()))
            })
        };
        match command {
            ConfidenceCommand::Show(None) => profiles
                .iter()
                .map(AgentProfile::summary)
                .collect::<Vec<_>>()
                .join("\n"),
            ConfidenceCommand::Show(Some(name)) => {
                find(&name).map(AgentProfile::summary).unwrap_or_else(|| {
                    "Choose a selected external agent by its ID. `/confidence` lists the targets."
                        .into()
                })
            }
            ConfidenceCommand::Set { agent, level } => {
                let Some(profile) = find(&agent) else {
                    return "Choose a selected external agent by its ID. `/confidence` lists the targets.".into();
                };
                let previous = self.confidence.clone();
                self.confidence.set(profile, level);
                if let Err(error) = self.persist().await {
                    self.confidence = previous;
                    return format!("Could not save confidence: {error}");
                }
                format!(
                    "{} confidence for {}: {}.",
                    profile.id,
                    profile.model.as_deref().unwrap_or("the unconfirmed model"),
                    level.map_or("unrated", Confidence::label)
                )
            }
        }
    }

    /// Commit the roster and its bindings together before closing live handles.
    async fn apply_roster(&mut self, roster: Vec<String>) -> Result<(), String> {
        let mut saved = self.snapshot();
        let index = match saved
            .sessions
            .iter()
            .position(|session| Some(&session.id) == self.active.as_ref())
        {
            Some(index) => index,
            None => {
                let session = new_session(&saved.sessions);
                saved.sessions.push(session);
                saved.sessions.len() - 1
            }
        };
        let session = &mut saved.sessions[index];
        session.roster = roster;
        let keys = prune_bindings(session);

        self.store.save(&self.chat_key, &saved).await?;
        let id = saved.sessions[index].id.clone();
        self.active = Some(id.clone());
        self.history = saved.sessions;
        let live = self.live_session(&id);
        live.acp.retain(|key, session| {
            let selected = keys.contains(key);
            if !selected {
                session.shutdown();
            }
            selected
        });
        live.observations.retain(|key, _| keys.contains(key));
        Ok(())
    }

    async fn agent_command(&mut self, command: AgentCommand) -> String {
        match command {
            AgentCommand::List => selection::render_list(&self.summaries(), &self.installed),
            AgentCommand::ListAll => {
                selection::render_all(&self.summaries(), &self.installed, &self.registered)
            }
            AgentCommand::Off => {
                let keys: Vec<String> = selection::entries(self.roster())
                    .into_iter()
                    .map(|entry| selection::instance_key(&entry.agent, entry.index))
                    .collect();
                if let Some(message) = self.refuse_if_busy(&keys, "`/agent off`") {
                    return message;
                }
                if self.active_session().is_some()
                    && let Err(error) = self.apply_roster(Vec::new()).await
                {
                    return format!("Could not turn external agents off: {error}");
                }
                "External agents are off. The main agent is still available without \
                 a prefix.\n  try: `/agent <name>` to add an external agent \
                 again; send a message with no prefix to talk to the main \
                 agent."
                    .to_string()
            }
            AgentCommand::Remove(expression) => {
                let current = self.roster().to_vec();
                match selection::remove_from_roster(&current, &expression) {
                    Ok(roster) => {
                        let removed: Vec<String> = selection::entries(&current)
                            .into_iter()
                            .filter(|entry| !roster.iter().any(|name| name == &entry.agent))
                            .map(|entry| selection::instance_key(&entry.agent, entry.index))
                            .collect();
                        if let Some(message) = self.refuse_if_busy(&removed, "`/agent remove`") {
                            return message;
                        }
                        match self.apply_roster(roster).await {
                            Ok(()) if self.roster().is_empty() => {
                                "External agents are off. The main \
                                 agent is still available without a prefix.\n  try: `/agent \
                                 <name>` to add an external agent again (e.g. `/agent \
                                 claude`)."
                                    .to_string()
                            }
                            Ok(()) => format!(
                                "External agents removed. Selected: {}.\n{}\nSend `/agent ls` to see \
                                 them or `/agent off` to stop all.",
                                selection::render_roster(self.roster()),
                                self.talk_example()
                            ),
                            Err(error) => format!("Could not save the agent selection: {error}"),
                        }
                    }
                    Err(message) => message,
                }
            }
            AgentCommand::Reset(target) => self.reset_session(&target).await,
            AgentCommand::Model { name, model } => self.set_model(&name, &model),
            AgentCommand::ModelStatus(name) => self.model_status(&name),
            AgentCommand::Set(expression) => {
                let current = self.roster().to_vec();
                match selection::extend_roster(&current, &expression, &self.installed) {
                    Ok(roster) => match self.apply_roster(roster).await {
                        Ok(()) => self.selection_message(),
                        Err(error) => format!("Could not save the agent selection: {error}"),
                    },
                    Err(message) => message,
                }
            }
            AgentCommand::Usage(message) => message,
        }
    }

    async fn session_command(&mut self, command: SessionCommand) -> String {
        match command {
            SessionCommand::List => {
                let mut entries: Vec<selection::SessionListEntry> = self
                    .history
                    .iter()
                    .map(|session| selection::SessionListEntry {
                        id: session.id.clone(),
                        name: session.name.clone(),
                        title: session.title.clone(),
                        updated_at: session.updated_at,
                        agents: session.roster.clone(),
                        current: self.active_id() == Some(&session.id),
                        busy: self.has_pending_turns(&session.id),
                    })
                    .collect();
                entries.sort_by(|left, right| {
                    right
                        .updated_at
                        .cmp(&left.updated_at)
                        .then_with(|| right.id.cmp(&left.id))
                });
                selection::render_sessions(&entries)
            }
            SessionCommand::New => {
                if let Some(current) = self.active_id().filter(|id| self.has_pending_turns(id)) {
                    return format!(
                        "⚠️ Session `{current}` still has work running or waiting. Send `/stop` and \
                         retry `/session new` when it has stopped."
                    );
                }
                self.shutdown_active();
                self.active = None;
                "New session ready. Send a message to start it, or link external agents first \
                 with `/agent <name>`.\nSaved sessions: `/sessions`."
                    .to_string()
            }
            SessionCommand::Continue { id, name } => {
                let Some(session) = self.session(&id) else {
                    return Self::no_session(&id);
                };
                let title = display_title(&session.title).to_owned();
                if name.is_none()
                    && let Some(current) = self.active_id().filter(|id| self.has_pending_turns(id))
                {
                    return format!(
                        "⚠️ Session `{current}` still has work running or waiting. Send `/stop` and retry \
                         when it has stopped, or use `/session -c {id} --map <name>` (or `-m`) \
                         to open the other session while this work continues."
                    );
                }
                if let Some(name) = name.as_deref()
                    && let Err(message) = self.map_session(&id, name).await
                {
                    return message;
                }
                if self.active_id() == Some(id.as_str()) && name.is_none() {
                    return format!("Session *{title}* (`{id}`) is already open.");
                }
                if name.is_none() {
                    self.shutdown_active();
                }
                self.active = Some(id.clone());
                self.live_session(&id);
                let agents = if self.roster().is_empty() {
                    "No external agents are linked to this session. Add one with `/agent <name>`."
                        .into()
                } else {
                    format!(
                        "Linked agents: {}.\n{}",
                        selection::render_roster(self.roster()),
                        self.talk_example()
                    )
                };
                let address = self
                    .session(&id)
                    .and_then(|session| session.name.as_deref())
                    .map(|name| format!(" Direct address: `@{name}`."))
                    .unwrap_or_default();
                format!(
                    "Session *{title}* (`{id}`) is open.{address}\n{agents}\nSend a message to continue."
                )
            }
            SessionCommand::Map { id, name } => match self.map_session(&id, &name).await {
                Ok(()) => format!("Session `{id}` is mapped to `@{name}`."),
                Err(message) => message,
            },
            SessionCommand::Usage(message) => message,
        }
    }

    async fn map_session(&mut self, id: &str, name: &str) -> Result<(), String> {
        let session = self.session(id).ok_or_else(|| Self::no_session(id))?;
        if session.name.as_deref() == Some(name) {
            return Ok(());
        }
        if !valid_session_name(name) {
            return Err(
                "Use up to 32 letters, numbers, hyphens or underscores, starting with a letter."
                    .into(),
            );
        }
        let folded = name.to_lowercase();
        let reserved = matches!(folded.as_str(), "all" | "morpheus")
            || self
                .registered
                .iter()
                .chain(&self.installed)
                .any(|agent| agent.to_lowercase() == folded);
        let taken = self.history.iter().any(|session| {
            session.id.to_lowercase() == folded
                || (session.id != id
                    && session
                        .name
                        .as_ref()
                        .is_some_and(|name| name.to_lowercase() == folded))
        });
        if reserved || taken {
            return Err(format!(
                "`@{name}` is already used by an agent or a session in this chat."
            ));
        }

        let mut saved = self.snapshot();
        let session = saved
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .expect("the mapping target was validated");
        session.name = Some(name.to_string());
        self.store
            .save(&self.chat_key, &saved)
            .await
            .map_err(|error| format!("Could not save the session mapping: {error}"))?;
        self.history = saved.sessions;
        if let Some(live) = self.live.get(id) {
            *live
                .label
                .name
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(name.to_string());
        }
        Ok(())
    }

    /// `/cwd`: the per-instance working-directory control. Only SELECTED
    /// external agents are addressable - the main agent has no pane and no
    /// override, which is why `/cwd morpheus` is refused at parse time.
    async fn cwd_command(&mut self, command: CwdCommand) -> String {
        use crate::agent_cwd::{display, resolve};

        let entries = selection::entries(self.roster());
        if entries.is_empty() {
            return "No external agents are selected. Send `/agent <name>` first (e.g. \
                    `/agent claude`), then `/cwd <agent> <path>`. Talk to the agent with \
                    `@<name> your message`."
                .to_string();
        }
        if let CwdCommand::Usage(message) = command {
            return message;
        }
        if let CwdCommand::List = command {
            let mut text = String::from("*Working directories*\n");
            for entry in &entries {
                let key = selection::instance_key(&entry.agent, entry.index);
                let cwd = self
                    .active_session()
                    .and_then(|session| session.cwds.get(&key))
                    .map_or_else(|| "workspace".to_string(), |path| display(path));
                text.push_str(&format!(
                    "• *{}* - {cwd}\n",
                    selection::instance_label(&entry.agent, entry.index, entry.total)
                ));
            }
            text.push_str("\nMove one: `/cwd <agent> <path>`; return it: `/cwd <agent> reset`.");
            return text.trim_end().to_string();
        }

        // Every remaining arm names a target: one instance, or `all`.
        let target = match &command {
            CwdCommand::Status(target)
            | CwdCommand::Reset(target)
            | CwdCommand::Set { target, .. } => target.clone(),
            CwdCommand::List | CwdCommand::Usage(_) => unreachable!("handled above"),
        };
        let keys = match self.resolve_cwd_targets(&target, &entries) {
            Ok(keys) => keys,
            Err(message) => return message,
        };
        if matches!(&command, CwdCommand::Reset(_) | CwdCommand::Set { .. })
            && let Some(message) = self.refuse_if_busy(&keys, "`/cwd`")
        {
            return message;
        }

        match command {
            CwdCommand::Status(_) => {
                let key = &keys[0];
                let cwd = self
                    .active_session()
                    .and_then(|session| session.cwds.get(key))
                    .map_or_else(
                        || "the workspace".to_string(),
                        |path| format!("`{}`", display(path)),
                    );
                format!("*{key}* works in {cwd}.")
            }
            CwdCommand::Reset(_) => {
                let removed: Vec<(String, PathBuf)> = {
                    let session = self.ensure_active();
                    keys.iter()
                        .filter_map(|key| session.cwds.remove(key).map(|path| (key.clone(), path)))
                        .collect()
                };
                if removed.is_empty() {
                    return format!("{target} is already in the workspace - nothing to reset.");
                }
                for (key, _) in &removed {
                    self.close_active_agent(key);
                }
                match self.persist().await {
                    Ok(()) => format!(
                        "{} returned to the workspace. The next message starts a session there.",
                        if removed.len() == 1 {
                            format!("`{}`", removed[0].0)
                        } else {
                            format!("{} agents", removed.len())
                        }
                    ),
                    Err(error) => {
                        // Keep the in-memory state consistent with the file:
                        // a failed write must not look applied.
                        let session = self.ensure_active();
                        for (key, path) in removed {
                            session.cwds.insert(key, path);
                        }
                        format!("Could not save the working directory: {error}")
                    }
                }
            }
            CwdCommand::Set { path, .. } => {
                let first = &keys[0];
                let base = self
                    .active_session()
                    .and_then(|session| session.cwds.get(first).cloned())
                    .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| ".".into()));
                let resolved = match resolve(&path, &base) {
                    Ok(path) => path,
                    Err(message) => return message,
                };
                let previous: Vec<(String, Option<PathBuf>)> = {
                    let session = self.ensure_active();
                    keys.iter()
                        .map(|key| {
                            (
                                key.clone(),
                                session.cwds.insert(key.clone(), resolved.clone()),
                            )
                        })
                        .collect()
                };
                for key in &keys {
                    self.close_active_agent(key);
                }
                match self.persist().await {
                    Ok(()) => format!(
                        "{} now works in `{}`. The next message starts a session there.",
                        if keys.len() == 1 {
                            format!("`{}`", keys[0])
                        } else {
                            format!("{} agents", keys.len())
                        },
                        display(&resolved)
                    ),
                    Err(error) => {
                        let session = self.ensure_active();
                        for (key, old) in previous {
                            match old {
                                Some(path) => session.cwds.insert(key, path),
                                None => session.cwds.remove(&key),
                            };
                        }
                        format!("Could not save the working directory: {error}")
                    }
                }
            }
            CwdCommand::List | CwdCommand::Usage(_) => unreachable!("handled above"),
        }
    }

    /// Resolve `/cwd`'s target into instance keys: `all` expands to every
    /// selected instance, a name to its (only) instance, `name#n` to that
    /// one. Unknown or unselected names are refused with the roster.
    fn resolve_cwd_targets(
        &self,
        target: &str,
        entries: &[selection::RosterEntry],
    ) -> Result<Vec<String>, String> {
        if target.eq_ignore_ascii_case("all") {
            return Ok(entries
                .iter()
                .map(|entry| selection::instance_key(&entry.agent, entry.index))
                .collect());
        }
        let (agent, requested) = match target.split_once('#') {
            Some((agent, index)) => match index.parse::<usize>() {
                Ok(index) if index > 0 => (agent, Some(index)),
                _ => {
                    return Err(format!(
                        "`{target}` is not a valid instance (use `claude` or `claude#2`)."
                    ));
                }
            },
            None => (target, None),
        };
        let matching: Vec<&selection::RosterEntry> = entries
            .iter()
            .filter(|entry| entry.agent.eq_ignore_ascii_case(agent))
            .collect();
        if matching.is_empty() {
            return Err(format!(
                "`{agent}` is not selected, so there is no working directory to change. \
                 Selected: {}. Select it with `/agent {agent}` first. Send `/cwd` to see \
                 them.",
                selection::render_roster(self.roster())
            ));
        }
        match requested {
            Some(index) if matching.iter().any(|entry| entry.index == index) => {
                Ok(vec![selection::instance_key(agent, index)])
            }
            Some(index) => Err(format!("`{agent}` has no instance {index}.")),
            None if matching.len() > 1 => Err(format!(
                "`{agent}` has {} instances. Address one: `{agent}#1` … `{agent}#{}`.",
                matching.len(),
                matching.len()
            )),
            None => Ok(vec![selection::instance_key(agent, matching[0].index)]),
        }
    }

    fn close_active_agent(&mut self, key: &str) {
        if let Some(id) = self.active.as_ref()
            && let Some(live) = self.live.get_mut(id)
        {
            if let Some(session) = live.acp.remove(key) {
                session.shutdown();
            }
            live.observations.remove(key);
        }
    }

    /// Drop one instance's session (or every instance of an agent) while
    /// keeping the roster entry.
    async fn reset_session(&mut self, target: &str) -> String {
        let (agent, index) = match target.trim().to_ascii_lowercase().split_once('#') {
            Some((agent, index)) => match index.parse::<usize>() {
                Ok(index) if index > 0 => (agent.to_string(), Some(index)),
                _ => {
                    return format!(
                        "`{target}` is not a valid instance (use `claude` or `claude#2`)."
                    );
                }
            },
            None => (target.trim().to_ascii_lowercase(), None),
        };
        let roster = self.roster().to_vec();
        if !roster.iter().any(|name| name == &agent) {
            return format!(
                "`{agent}` is not selected. Select it first with `/agent {agent}`, then talk to \
                 it: `@{agent} your message`. Send `/agent ls` to see the roster."
            );
        }

        let keys: Vec<String> = match index {
            Some(index) => vec![selection::instance_key(&agent, index)],
            None => selection::entries(&roster)
                .into_iter()
                .filter(|entry| entry.agent == agent)
                .map(|entry| selection::instance_key(&entry.agent, entry.index))
                .collect(),
        };
        if let Some(index) = index {
            let total = roster.iter().filter(|name| *name == &agent).count();
            if index > total {
                return format!("`{agent}` has no instance {index}.");
            }
        }
        if let Some(message) = self.refuse_if_busy(&keys, &format!("`/agent reset {target}`")) {
            return message;
        }

        for key in &keys {
            self.close_active_agent(key);
            if let Some(session) = self.active_session_mut() {
                session.acp_sessions.remove(key);
            }
        }
        match self.persist().await {
            Ok(()) => format!(
                "Session reset for {}. The next message starts a fresh ACP session. Talk to it \
                 with `@{} your message`.",
                target.trim(),
                target.trim()
            ),
            Err(error) => format!("Session reset, but saving failed: {error}"),
        }
    }

    /// `/agent model <name>`: report the current pick, or the default.
    fn model_status(&self, name: &str) -> String {
        let name = name.trim().to_ascii_lowercase();
        if !self.roster().iter().any(|agent| agent == &name) {
            return format!(
                "`{name}` is not selected. Select it first with `/agent {name}`, then talk to \
                 it: `@{name} your message`. Send `/agent ls` to see the roster."
            );
        }
        match self.model_pick(&name) {
            Some(model) => format!("Model for *{name}*: `{model}`."),
            None => format!("Model for *{name}*: uses the agent default."),
        }
    }

    /// `/agent model <name> <model>`: the same store the TUI writes.
    fn set_model(&mut self, name: &str, model: &str) -> String {
        let name = name.trim().to_ascii_lowercase();
        if !self.roster().iter().any(|agent| agent == &name) {
            return format!(
                "`{name}` is not selected. Select it first with `/agent {name}`, then talk to \
                 it: `@{name} your message`. Send `/agent ls` to see the roster."
            );
        }
        let mut picks = ModelPicks::new(&self.model_dir);
        match picks.set(&name, model) {
            Ok(()) => format!("Model for *{name}* set to `{model}`."),
            Err(error) => format!("Could not save the model for `{name}`: {error}"),
        }
    }

    fn snapshot(&self) -> StoredChat {
        StoredChat {
            version: STATE_VERSION,
            sessions: self.history.clone(),
            humanize: self.humanize_choice,
            confidence: self.confidence.clone(),
        }
    }

    async fn persist(&self) -> Result<(), String> {
        self.store.save(&self.chat_key, &self.snapshot()).await
    }
}

pub(super) fn valid_session_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(char::is_alphabetic)
        && chars.all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
        && name.chars().count() <= 32
}

fn prune_bindings(session: &mut StoredSession) -> HashSet<String> {
    let keys: HashSet<_> = selection::entries(&session.roster)
        .into_iter()
        .map(|entry| selection::instance_key(&entry.agent, entry.index))
        .collect();
    session.acp_sessions.retain(|key, _| keys.contains(key));
    session.cwds.retain(|key, _| keys.contains(key));
    keys
}

fn new_session(history: &[StoredSession]) -> StoredSession {
    let base = crate::session::store::generate_session_id();
    let mut id = base.clone();
    let mut suffix = 1;
    while history.iter().any(|session| session.id == id) {
        id = format!("{base}-{suffix}");
        suffix += 1;
    }
    let now = now_ms();
    StoredSession {
        id,
        created_at: now,
        updated_at: now,
        ..StoredSession::default()
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// A short, single-line title for a session from its first message.
fn title_from_input(input: &str) -> String {
    let line = input
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let clean: String = line
        .chars()
        .filter(|character| !character.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if clean.is_empty() {
        return "Image message".to_string();
    }
    let mut title: String = clean.chars().take(48).collect();
    if clean.chars().count() > 48 {
        title.push('…');
    }
    title
}

fn display_title(title: &str) -> &str {
    let title = title.trim();
    if title.is_empty() {
        "New session"
    } else {
        title
    }
}

#[cfg(test)]
mod tests {
    use super::super::commands::{self, AgentCommand};
    use super::*;

    fn installed(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    async fn control(dir: &std::path::Path) -> ChatControl {
        ChatControl::with_agents_at(
            ChatStore::at(dir),
            "5511912345678@s.whatsapp.net".to_string(),
            Mode::Build,
            installed(&["claude", "codex"]),
            installed(&["claude", "codex", "gemini"]),
            dir.join("agents"),
            false,
        )
        .await
    }

    fn live_active(chat: &mut ChatControl) -> &mut LiveSession {
        let id = chat.ensure_active_id().to_owned();
        chat.live_session(&id)
    }

    async fn command(control: &mut ChatControl, text: &str) -> String {
        let parsed = commands::parse(text).expect("a registered command");
        control.handle_command(parsed).await
    }

    /// Reload the chat and explicitly open its most recent saved session.
    async fn reopen(dir: &std::path::Path) -> ChatControl {
        let mut reloaded = control(dir).await;
        let id = reloaded
            .history
            .last()
            .expect("the test saved a session")
            .id
            .clone();
        let reply = command(&mut reloaded, &format!("/session -c {id}")).await;
        assert!(reply.contains("is open"), "{reply}");
        reloaded
    }

    #[tokio::test]
    async fn confidence_is_per_chat_and_follows_the_selected_model() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude,claude").await;
        command(&mut chat, "/agent model claude sonnet-4").await;
        let reply = command(&mut chat, "/confidence claude#2 high").await;
        assert!(reply.contains("sonnet-4: high"), "{reply}");
        let rejected = command(&mut chat, "/confidence morpheus max").await;
        assert!(rejected.contains("selected external agent"), "{rejected}");
        let mut reloaded = reopen(dir.path()).await;
        let list = command(&mut reloaded, "/confidence").await;
        assert_eq!(list.matches("confidence high").count(), 2, "{list}");
        command(&mut reloaded, "/agent model claude opus-4").await;
        let reply = command(&mut reloaded, "/confidence claude#2").await;
        assert!(reply.contains("opus-4 · confidence unrated"), "{reply}");
    }

    #[tokio::test]
    async fn failed_confidence_persist_restores_all_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude").await;
        command(&mut chat, "/agent model claude anthropic/sonnet").await;
        live_active(&mut chat).observations.insert(
            "claude#1".into(),
            AgentObservation {
                model: Some("anthropic/sonnet".into()),
                provider: Some("anthropic".into()),
                ..Default::default()
            },
        );
        let unresolved = AgentProfile {
            id: "claude#1".into(),
            agent: "claude".into(),
            model: Some("sonnet".into()),
            ..Default::default()
        };
        chat.confidence.set(&unresolved, Some(Confidence::High));
        let previous = chat.confidence.clone();

        // Replacing a file with a directory makes the final atomic rename fail.
        let state_path = chat.store.path(&chat.chat_key);
        std::fs::remove_file(&state_path).unwrap();
        std::fs::create_dir(&state_path).unwrap();

        let reply = command(&mut chat, "/confidence claude low").await;
        assert!(reply.contains("Could not save confidence"), "{reply}");
        assert_eq!(chat.confidence, previous);
        assert_eq!(chat.confidence.get(&unresolved), Some(Confidence::High));
    }

    #[tokio::test]
    async fn a_selection_is_persisted_and_reloaded() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;

        let reply = command(&mut chat, "/agent Claude, codex").await;
        assert!(reply.contains("*claude*"), "{reply}");
        assert!(reply.contains("*codex*"), "{reply}");
        assert_eq!(chat.roster(), ["claude", "codex"]);

        let id = chat.active.clone().expect("an open session");
        let mut reloaded = control(dir.path()).await;
        assert!(
            reloaded.roster().is_empty(),
            "a restart must not resume a session automatically"
        );
        let reply = command(&mut reloaded, &format!("/session -c {id}")).await;
        assert!(reply.contains("is open"), "{reply}");
        assert_eq!(reloaded.roster(), ["claude", "codex"]);
    }

    #[tokio::test]
    async fn adding_an_agent_keeps_the_previous_agents_and_sessions() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude").await;
        chat.ensure_active()
            .acp_sessions
            .insert("claude#1".to_string(), "session-claude".to_string());

        let reply = command(&mut chat, "/agent codex").await;
        assert_eq!(chat.roster(), ["claude", "codex"]);
        assert_eq!(
            chat.session_id("claude#1").as_deref(),
            Some("session-claude"),
            "adding an agent must not drop the other agent's session"
        );
        assert!(reply.contains("*claude*"), "{reply}");
        assert!(reply.contains("*codex*"), "{reply}");

        let removed = command(&mut chat, "/agent remove codex").await;
        assert_eq!(chat.roster(), ["claude"]);
        assert_eq!(
            chat.session_id("claude#1").as_deref(),
            Some("session-claude")
        );
        assert!(removed.contains("*claude*"), "{removed}");

        // Re-selecting the same agent alone is idempotent.
        let same = command(&mut chat, "/agent claude").await;
        assert_eq!(chat.roster(), ["claude"]);
        assert!(same.contains("@claude your message"), "{same}");

        // Adding past the cap is rejected without changing the roster.
        command(&mut chat, "/agent codex").await;
        let repeat = command(&mut chat, "/agent claude,claude,claude,claude").await;
        assert!(repeat.contains("at most 4"), "{repeat}");
        assert_eq!(chat.roster(), ["claude", "codex"]);
    }

    #[tokio::test]
    async fn removal_persists_the_roster_and_binding_in_one_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude,codex").await;
        let session = chat.ensure_active();
        session.acp_sessions.insert("claude#1".into(), "old".into());
        session.cwds.insert("claude#1".into(), dir.path().into());
        chat.persist().await.unwrap();

        chat.store.allow_only_one_save();
        let removed = command(&mut chat, "/agent remove claude").await;
        assert!(removed.contains("External agents removed"), "{removed}");
        let saved = chat.store.load(&chat.chat_key).await;
        assert_eq!(saved.sessions[0].roster, ["codex"]);
        assert!(saved.sessions[0].acp_sessions.is_empty());
        assert!(saved.sessions[0].cwds.is_empty());

        let failed = command(&mut chat, "/agent off").await;
        assert!(failed.contains("injected save failure"), "{failed}");
        assert_eq!(chat.roster(), ["codex"]);
    }

    #[tokio::test]
    async fn reopening_an_old_incomplete_removal_does_not_restore_its_binding() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent codex").await;
        let session = chat.ensure_active();
        session
            .acp_sessions
            .insert("claude#1".into(), "stale".into());
        session.cwds.insert("claude#1".into(), dir.path().into());
        chat.persist().await.unwrap();

        let mut reopened = reopen(dir.path()).await;
        command(&mut reopened, "/agent claude").await;
        assert_eq!(reopened.roster(), ["codex", "claude"]);
        assert_eq!(reopened.session_id("claude#1"), None);
        assert!(reopened.active_session().unwrap().cwds.is_empty());
    }

    #[tokio::test]
    async fn repeated_names_become_instances() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;
        let reply = command(&mut chat, "/agent claude,claude").await;
        assert!(reply.contains("*claude #1*"), "{reply}");
        assert!(reply.contains("*claude #2*"), "{reply}");
        assert_eq!(chat.roster(), ["claude", "claude"]);
    }

    #[tokio::test]
    async fn a_rejected_selection_changes_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude").await;

        for invalid in [
            "/agent maria",
            "/agent claude,,codex",
            "/agent morpheus",
            "/agent claude,codex,gemini,opencode,pi",
        ] {
            let reply = command(&mut chat, invalid).await;
            assert!(
                reply.contains("not installed")
                    || reply.contains("is empty")
                    || reply.contains("main agent")
                    || reply.contains("at most 4"),
                "{invalid}: {reply}"
            );
            assert_eq!(chat.roster(), ["claude"], "{invalid} changed the roster");
        }
    }

    #[tokio::test]
    async fn off_clears_and_persists_the_roster_and_sessions() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude,codex").await;
        chat.ensure_active()
            .acp_sessions
            .insert("claude#1".to_string(), "session-1".to_string());

        let reply = command(&mut chat, "/agent off").await;
        assert!(reply.contains("External agents are off"), "{reply}");
        assert!(chat.roster().is_empty());
        assert!(chat.session_id("claude#1").is_none());
        let reloaded = control(dir.path()).await;
        assert!(reloaded.roster().is_empty());
        assert!(
            reloaded
                .history
                .iter()
                .all(|session| session.acp_sessions.is_empty())
        );
    }

    #[tokio::test]
    async fn reset_drops_one_instances_session_but_keeps_the_roster() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude,claude").await;
        chat.ensure_active()
            .acp_sessions
            .insert("claude#1".into(), "one".into());
        chat.ensure_active()
            .acp_sessions
            .insert("claude#2".into(), "two".into());

        let reply = command(&mut chat, "/agent reset claude#2").await;
        assert!(reply.contains("Session reset"), "{reply}");
        assert_eq!(chat.roster(), ["claude", "claude"]);
        assert_eq!(chat.session_id("claude#1").as_deref(), Some("one"));
        assert_eq!(chat.session_id("claude#2"), None);
    }

    #[tokio::test]
    async fn ls_reports_the_surface_without_running_a_turn() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;

        let reply = command(&mut chat, "/agent ls").await;
        assert!(reply.contains("morpheus"), "{reply}");
        assert!(reply.contains("Selected: none"), "{reply}");
        assert!(reply.contains("Installed: claude, codex"), "{reply}");

        let all = command(&mut chat, "/agent ls all").await;
        assert!(all.contains("• gemini - not installed"), "{all}");
    }

    #[tokio::test]
    async fn stop_reports_idle_and_trips_a_running_signal() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;

        assert_eq!(command(&mut chat, "/stop").await, "Nothing is running.");
        let id = chat.ensure_active_id().to_owned();
        let turn = chat.reserve_turn(&id, None).unwrap();
        assert_eq!(command(&mut chat, "/stop").await, "Stop requested.");
        assert!(
            turn.stop.load(Ordering::SeqCst),
            "the running turn is cancelled"
        );
        assert!(
            !chat.live_session(&id).stop.load(Ordering::SeqCst),
            "next turn is fresh"
        );
        drop(turn);
    }

    #[tokio::test]
    async fn a_finished_turn_cannot_resurrect_a_deselected_session() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;

        let id = chat.ensure_active_id().to_string();
        chat.record_session(&id, "claude#1", "late".into());
        assert_eq!(chat.session_id("claude#1"), None, "no roster entry yet");

        command(&mut chat, "/agent claude").await;
        chat.record_session(&id, "claude#1", "kept".into());
        assert_eq!(chat.session_id("claude#1").as_deref(), Some("kept"));

        command(&mut chat, "/agent off").await;
        chat.record_session(&id, "claude#1", "stale".into());
        assert_eq!(chat.session_id("claude#1"), None);
    }

    #[tokio::test]
    async fn simulated_typing_is_off_by_default_and_persists_per_chat() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;

        let status = command(&mut chat, "/human").await;
        assert!(status.contains("*off*"), "{status}");
        assert!(!chat.humanize());

        let on = command(&mut chat, "/human on").await;
        assert!(on.contains("*on*"), "{on}");
        assert!(chat.humanize());
        assert!(control(dir.path()).await.humanize(), "survives a reload");

        // Another chat keeps the default.
        let other = ChatControl::with_agents_at(
            ChatStore::at(dir.path()),
            "120363012345678901@g.us".to_string(),
            Mode::Build,
            installed(&["claude"]),
            installed(&["claude"]),
            dir.path().join("agents"),
            false,
        )
        .await;
        assert!(!other.humanize(), "the setting is per chat");

        let off = command(&mut chat, "/human off").await;
        assert!(off.contains("*off*"), "{off}");
        assert!(!control(dir.path()).await.humanize());
    }

    #[tokio::test]
    async fn the_settings_default_applies_until_the_chat_chooses() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = ChatControl::with_agents_at(
            ChatStore::at(dir.path()),
            "5511912345678@s.whatsapp.net".to_string(),
            Mode::Build,
            installed(&["claude"]),
            installed(&["claude"]),
            dir.path().join("agents"),
            true,
        )
        .await;

        // Settings → WhatsApp → Humanized replies, for a chat that has not
        // chosen for itself yet.
        assert!(chat.humanize());
        let status = command(&mut chat, "/human").await;
        assert!(status.contains("*on*"), "{status}");

        // The chat's own choice wins over the default, and survives a
        // reload while the default is still on.
        command(&mut chat, "/human off").await;
        assert!(!chat.humanize());
        let reloaded = ChatControl::with_agents_at(
            ChatStore::at(dir.path()),
            "5511912345678@s.whatsapp.net".to_string(),
            Mode::Build,
            installed(&["claude"]),
            installed(&["claude"]),
            dir.path().join("agents"),
            true,
        )
        .await;
        assert!(
            !reloaded.humanize(),
            "the chat's explicit choice outranks the settings default"
        );
    }

    #[tokio::test]
    async fn a_failed_human_write_keeps_the_old_value() {
        let dir = tempfile::tempdir().expect("temp dir");
        // A file where the store expects a directory: every write fails.
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, b"not a directory").expect("write blocker");
        let mut chat = ChatControl::with_agents_at(
            ChatStore::at(&blocked),
            "5511912345678@s.whatsapp.net".to_string(),
            Mode::Build,
            installed(&["claude"]),
            installed(&["claude"]),
            dir.path().join("agents"),
            false,
        )
        .await;

        let reply = command(&mut chat, "/human on").await;
        assert!(reply.contains("Could not save"), "{reply}");
        assert!(!chat.humanize(), "a failed write must not flip the setting");
    }

    #[tokio::test]
    async fn model_status_reports_the_pick_without_writing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;

        let unselected = command(&mut chat, "/agent model claude").await;
        assert!(unselected.contains("not selected"), "{unselected}");

        command(&mut chat, "/agent claude").await;
        let default = command(&mut chat, "/agent model claude").await;
        assert!(default.contains("uses the agent default"), "{default}");
        assert!(
            !dir.path().join("agents").exists(),
            "reading the pick must not create the store"
        );

        command(&mut chat, "/agent model claude sonnet-4").await;
        let picked = command(&mut chat, "/agent model claude").await;
        assert!(picked.contains("`sonnet-4`"), "{picked}");
    }

    #[tokio::test]
    async fn ls_shows_the_model_and_session_suffixes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude,claude").await;
        chat.ensure_active()
            .acp_sessions
            .insert("claude#1".into(), "session-1".into());
        command(&mut chat, "/agent model claude sonnet-4").await;

        let reply = command(&mut chat, "/agent ls").await;
        assert!(
            reply.contains("• *claude #1* - model `sonnet-4`, session saved"),
            "{reply}"
        );
        assert!(
            reply.contains("• *claude #2* - model `sonnet-4`, new session"),
            "{reply}"
        );
    }

    #[tokio::test]
    async fn a_model_pick_is_saved_only_for_a_selected_agent() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;

        let rejected = command(&mut chat, "/agent model claude sonnet-4").await;
        assert!(rejected.contains("not selected"), "{rejected}");
        assert_eq!(
            ModelPicks::new(&dir.path().join("agents")).get("claude"),
            None,
            "a rejected pick must not be written"
        );

        command(&mut chat, "/agent claude").await;
        let saved = command(&mut chat, "/agent model claude sonnet-4").await;
        assert!(saved.contains("sonnet-4"), "{saved}");
        assert_eq!(
            ModelPicks::new(&dir.path().join("agents")).get("claude"),
            Some("sonnet-4")
        );
    }

    #[tokio::test]
    async fn usage_errors_are_answered_verbatim() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;
        let reply = command(&mut chat, "/agent ls extra").await;
        assert!(reply.contains("`/agent ls all`"), "{reply}");
        assert!(chat.roster().is_empty());
    }

    #[tokio::test]
    async fn destructive_commands_refuse_a_busy_instance_but_leave_others_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude,codex").await;
        let id = chat.ensure_active_id().to_owned();
        let turn = chat.reserve_turn(&id, Some("claude#1".into())).unwrap();

        for text in [
            "/cwd claude /tmp",
            "/agent reset claude",
            "/agent remove claude",
            "/agent off",
        ] {
            let reply = command(&mut chat, text).await;
            assert!(reply.contains("running a turn"), "{text}: {reply}");
            assert!(reply.contains("/stop"), "{text}: {reply}");
        }
        assert_eq!(chat.roster(), ["claude", "codex"]);

        // Another agent keeps working while claude is busy.
        let allowed = command(&mut chat, "/agent reset codex").await;
        assert!(allowed.contains("Session reset"), "{allowed}");

        drop(turn);
        let off = command(&mut chat, "/agent off").await;
        assert!(off.contains("External agents are off"), "{off}");
        assert!(chat.roster().is_empty());
    }

    #[tokio::test]
    async fn cwd_moves_one_instance_and_survives_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude,claude").await;
        let other = dir.path().join("other-project");
        std::fs::create_dir(&other).unwrap();
        let other = std::fs::canonicalize(&other).unwrap();

        let reply = command(&mut chat, &format!("/cwd claude#2 {}", other.display())).await;
        assert!(reply.contains("now works in"), "{reply}");
        assert!(reply.contains("claude#2"), "{reply}");

        // Only the addressed instance moved; the workspace is the fallback.
        let workspace = "/tmp/morpheus-workspace";
        let mut reloaded = reopen(dir.path()).await;
        assert_eq!(
            reloaded.pane_cwd_or(reloaded.active_id().unwrap(), "claude#2", workspace),
            other
        );
        assert_eq!(
            reloaded.pane_cwd_or(reloaded.active_id().unwrap(), "claude#1", workspace),
            PathBuf::from(workspace)
        );

        let list = command(&mut reloaded, "/cwd").await;
        assert!(list.contains("claude #2"), "{list}");
        assert!(list.contains(&other.display().to_string()), "{list}");
    }

    #[tokio::test]
    async fn cwd_reset_and_refusals() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude").await;
        let other = dir.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let workspace = "/tmp/morpheus-workspace";

        command(&mut chat, &format!("/cwd claude {}", other.display())).await;
        let reset = command(&mut chat, "/cwd claude reset").await;
        assert!(reset.contains("returned to the workspace"), "{reset}");
        assert_eq!(
            chat.pane_cwd_or(chat.active_id().unwrap(), "claude#1", workspace),
            PathBuf::from(workspace)
        );

        // The main agent is never addressable; an unselected agent is not
        // either, and a bad path changes nothing.
        assert!(
            command(&mut chat, "/cwd morpheus /tmp")
                .await
                .contains("main agent")
        );
        assert!(
            command(&mut chat, "/cwd codex /tmp")
                .await
                .contains("not selected")
        );
        assert!(
            command(&mut chat, "/cwd claude /definitely/not/here")
                .await
                .contains("not reachable")
        );
        assert_eq!(
            chat.pane_cwd_or(chat.active_id().unwrap(), "claude#1", workspace),
            PathBuf::from(workspace)
        );
    }

    #[tokio::test]
    async fn external_commands_are_advertised_mapped_and_routed() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude").await;
        live_active(&mut chat).observations.insert(
            "claude#1".into(),
            AgentObservation {
                commands: Some(vec!["model".into(), "review:pr".into(), "bypass".into()]),
                ..Default::default()
            },
        );

        let help = chat.help_text();
        assert!(help.contains("• *claude*: /model, /review:pr"), "{help}");
        assert!(!help.contains("bypass"), "{help}");

        match chat.external_slash_route(chat.active_id(), "models", "fast") {
            Some(selection::Route::Agent { agent, body, .. }) => {
                assert_eq!(agent, "claude");
                assert_eq!(body, "/model fast");
            }
            other => panic!("expected mapped agent route, got {other:?}"),
        }
        assert_eq!(
            chat.map_external_route(
                chat.active_id(),
                selection::Route::Agent {
                    agent: "claude".into(),
                    index: 1,
                    total: 1,
                    body: "/models".into(),
                }
            ),
            selection::Route::Agent {
                agent: "claude".into(),
                index: 1,
                total: 1,
                body: "/model".into(),
            }
        );
        assert!(
            chat.external_slash_route(chat.active_id(), "unknown", "")
                .is_none()
        );
        let (name, args) = commands::split_slash("/review:pr 418").unwrap();
        assert_eq!(
            chat.external_slash_route(chat.active_id(), &name, &args),
            Some(selection::Route::Agent {
                agent: "claude".into(),
                index: 1,
                total: 1,
                body: "/review:pr 418".into(),
            })
        );
    }

    #[tokio::test]
    async fn external_slash_fanout_uses_only_advertising_instances() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude,claude,codex").await;
        for key in ["claude#1", "claude#2"] {
            live_active(&mut chat).observations.insert(
                key.into(),
                AgentObservation {
                    commands: Some(vec!["review".into()]),
                    ..Default::default()
                },
            );
        }
        let Some(selection::Route::AgentFanout { targets, body }) =
            chat.external_slash_route(chat.active_id(), "review", "guide")
        else {
            panic!("expected a route to the two Claude instances");
        };
        assert_eq!(body, "/review guide");
        assert_eq!(
            targets,
            selection::entries(&["claude".into(), "claude".into()])
        );
    }

    #[tokio::test]
    async fn differing_external_spellings_require_an_explicit_address() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude,codex").await;
        live_active(&mut chat).observations.insert(
            "claude#1".into(),
            AgentObservation {
                commands: Some(vec!["model".into(), "review".into()]),
                ..Default::default()
            },
        );
        live_active(&mut chat).observations.insert(
            "codex#1".into(),
            AgentObservation {
                commands: Some(vec!["llm".into()]),
                ..Default::default()
            },
        );
        match chat.external_slash_route(chat.active_id(), "models", "") {
            Some(selection::Route::Hint(text)) => {
                assert!(text.contains("different spellings"), "{text}");
                assert!(text.contains("@claude"), "{text}");
            }
            other => panic!("expected a hint route, got {other:?}"),
        }
        match chat.external_slash_route(chat.active_id(), "review", "") {
            Some(selection::Route::Agent { agent, body, .. }) => {
                assert_eq!(agent, "claude");
                assert_eq!(body, "/review");
            }
            other => panic!("expected only the advertising agent, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn sessions_are_saved_until_opened_explicitly() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude").await;
        let first_id = chat.ensure_active().id.clone();
        let context = ContextManagerState {
            next_id: 42,
            ..Default::default()
        };
        chat.ensure_active()
            .acp_sessions
            .insert("claude#1".into(), "acp-1".into());
        chat.ensure_active().context = Some(context);
        chat.persist().await.expect("save the first session");

        let fresh = command(&mut chat, "/session new").await;
        assert!(fresh.contains("New session ready"), "{fresh}");
        assert!(
            chat.roster().is_empty(),
            "a fresh session starts with no agents"
        );
        command(&mut chat, "/agent codex").await;
        let second_id = chat.ensure_active().id.clone();
        assert_ne!(first_id, second_id);

        let list = command(&mut chat, "/sessions").await;
        assert!(list.contains(&format!("/session -c {first_id}")), "{list}");
        assert!(list.contains(&format!("/session -c {second_id}")), "{list}");
        assert!(list.contains("*codex*"), "{list}");
        assert!(list.contains("*claude*"), "{list}");

        // A reload lists sessions but opens none of them automatically.
        let mut reloaded = control(dir.path()).await;
        assert!(reloaded.roster().is_empty());
        assert_eq!(reloaded.history.len(), 2);
        let missing = command(&mut reloaded, "/session -c nope").await;
        assert!(missing.contains("No saved session"), "{missing}");

        let opened = command(&mut reloaded, &format!("/session -c {first_id}")).await;
        assert!(opened.contains("is open"), "{opened}");
        assert_eq!(reloaded.roster(), ["claude"], "linked agents are reused");
        assert_eq!(
            reloaded.session_id("claude#1").as_deref(),
            Some("acp-1"),
            "the saved ACP binding is reused when opened"
        );
        assert_eq!(
            reloaded.context(&first_id).expect("context").next_id,
            42,
            "the session context is restored on open"
        );
        let again = command(&mut reloaded, &format!("/session -c {first_id}")).await;
        assert!(again.contains("already open"), "{again}");
    }

    #[tokio::test]
    async fn session_switching_is_refused_while_a_turn_runs() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude").await;
        let id = chat.ensure_active().id.clone();
        let turn = chat.reserve_turn(&id, None).unwrap();

        let new = command(&mut chat, "/session new").await;
        assert!(new.contains(&id) && new.contains("/stop"), "{new}");
        let open = command(&mut chat, &format!("/session -c {id}")).await;
        assert!(open.contains(&id) && open.contains("--map"), "{open}");
        assert_eq!(chat.roster(), ["claude"], "the session did not change");

        drop(turn);
        let new = command(&mut chat, "/session new").await;
        assert!(new.contains("New session ready"), "{new}");
    }

    #[tokio::test]
    async fn opting_in_keeps_pending_work_and_saves_results_in_its_original_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude").await;
        let first = chat.ensure_active_id().to_owned();
        command(&mut chat, "/session new").await;
        command(&mut chat, "/agent claude").await;
        let second = chat.ensure_active_id().to_owned();
        command(&mut chat, &format!("/session -c {first}")).await;

        let first_work = chat.reserve_turn(&first, Some("claude#1".into())).unwrap();
        let first_label = chat.session_label(&first);
        let switched = command(&mut chat, &format!("/session -c {second}")).await;
        assert!(switched.contains(&first), "{switched}");
        assert!(switched.contains("/stop"), "{switched}");
        assert!(
            switched.contains(&format!("/session -c {second} --map <name>")),
            "{switched}"
        );
        assert_eq!(chat.active_id(), Some(first.as_str()));

        let switched = command(&mut chat, &format!("/session -c {second} -m Checkout")).await;
        assert!(switched.contains("@Checkout"), "{switched}");
        assert_eq!(chat.active_id(), Some(second.as_str()));
        assert!(chat.has_pending_turns(&first));
        assert!(!first_work.stop.load(Ordering::SeqCst));
        let second_work = chat.reserve_turn(&second, Some("claude#1".into())).unwrap();

        command(&mut chat, &format!("/session --map {first} Revisão")).await;
        assert_eq!(chat.active_id(), Some(second.as_str()));
        assert!(
            first_label
                .reply("done".into())
                .starts_with("*Session Revisão*")
        );
        assert_eq!(chat.resolve_session("REVISÃO"), Some(first.as_str()));

        chat.live_session(&second).mode = Mode::Ask;
        assert_eq!(chat.mode_for(Some(&first)), Mode::Build);
        assert_eq!(chat.mode_for(Some(&second)), Mode::Ask);
        chat.record_session(&first, "claude#1", "first-provider-session".into());
        chat.save_turn(
            &first,
            Some(ContextManagerState {
                next_id: 42,
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(chat.context(&first).unwrap().next_id, 42);
        assert!(chat.context(&second).is_none());
        assert!(chat.binding(&second, "claude#1").is_none());

        command(&mut chat, "/stop").await;
        assert!(second_work.stop.load(Ordering::SeqCst));
        assert!(!first_work.stop.load(Ordering::SeqCst));
        command(&mut chat, "/stop revisão").await;
        assert!(first_work.stop.load(Ordering::SeqCst));
        let listed = command(&mut chat, "/sessions").await;
        assert!(
            listed.contains("@Revisão")
                && listed.contains("@Checkout")
                && listed.contains("(working)"),
            "{listed}"
        );

        let reloaded = control(dir.path()).await;
        assert!(reloaded.active_id().is_none());
        assert_eq!(reloaded.resolve_session("checkout"), Some(second.as_str()));
        assert_eq!(reloaded.resolve_session("revisão"), Some(first.as_str()));
        assert_eq!(
            reloaded.binding(&first, "claude#1").as_deref(),
            Some("first-provider-session")
        );
    }

    #[tokio::test]
    async fn aliases_are_unique_and_failed_mapping_leaves_the_active_session_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude").await;
        let first = chat.ensure_active_id().to_owned();
        command(&mut chat, "/session new").await;
        command(&mut chat, "/agent codex").await;
        let second = chat.ensure_active_id().to_owned();
        for name in ["all", "morpheus", "CLAUDE"] {
            let reply = command(&mut chat, &format!("/session --map {first} {name}")).await;
            assert!(reply.contains("already used"), "{reply}");
        }
        let invalid = command(&mut chat, &format!("/session --map {first} cut:over")).await;
        assert!(invalid.contains("starting with a letter"), "{invalid}");

        chat.store.allow_only_one_save();
        command(&mut chat, &format!("/session --map {first} Task")).await;
        let duplicate = command(&mut chat, &format!("/session -c {second} --map TASK")).await;
        assert!(duplicate.contains("already used"), "{duplicate}");
        let unchanged = command(&mut chat, &format!("/session -c {first} --map Task")).await;
        assert!(unchanged.contains("is open"), "{unchanged}");
        assert_eq!(chat.active_id(), Some(first.as_str()));
        command(&mut chat, &format!("/session -c {second}")).await;
        let result = command(&mut chat, &format!("/session -c {first} --map Renamed")).await;
        assert!(result.contains("injected save failure"), "{result}");
        assert_eq!(chat.active_id(), Some(second.as_str()));
        assert_eq!(chat.resolve_session("task"), Some(first.as_str()));
        assert!(chat.resolve_session("renamed").is_none());
    }

    #[test]
    fn the_agent_command_variants_are_all_handled() {
        // Compile-time exhaustiveness guard: adding a variant must update the
        // handler, and each spelling maps to the documented variant.
        for (text, expected) in [
            ("/agent", AgentCommand::List),
            ("/agent ls", AgentCommand::List),
            ("/agent ls all", AgentCommand::ListAll),
            ("/agent off", AgentCommand::Off),
            (
                "/agent remove claude,codex",
                AgentCommand::Remove("claude,codex".into()),
            ),
            ("/agent reset claude", AgentCommand::Reset("claude".into())),
            (
                "/agent model claude sonnet-4",
                AgentCommand::Model {
                    name: "claude".into(),
                    model: "sonnet-4".into(),
                },
            ),
        ] {
            assert_eq!(
                commands::parse(text).expect("parsed").action(),
                Action::Agent(expected)
            );
        }
    }
}
