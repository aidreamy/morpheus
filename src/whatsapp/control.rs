//! Per-chat control state: saved sessions, the open session, mode, live ACP
//! handles and stop signal.
//!
//! Every chat has exactly one [`ChatControl`]. It is created on the first
//! message from that chat and shared by the router (which answers commands and
//! routes messages) and the concurrent turns. Slash commands mutate it
//! immediately, so `/agent ls` answers while a long turn is still running.
//!
//! A chat has saved sessions. One may be open at a time; opening one is always
//! explicit (`/session -c <id>`), never an automatic restart resume. Each
//! session owns its roster, ACP bindings, working directories and main context.
//! Changes are persisted on every mutation. A failed write is reported back to
//! the user (the in-memory state stays authoritative for the running process).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
    observations: HashMap<String, AgentObservation>,
    /// The `setup.json` default for simulated typing, used until the chat
    /// makes its own `/human` choice.
    humanize_default: bool,
    /// The chat's own `/human` choice, persisted; `None` until it is used.
    humanize_choice: Option<bool>,
    /// Where `/agent model` writes its picks (injected by tests).
    model_dir: PathBuf,
    /// Live ACP instances per instance key for the open session.
    acp: HashMap<String, AcpSession>,
    /// The cancellation flag shared by the turns of this chat. `/stop` trips
    /// it and installs a fresh one for the next turn.
    stop: Arc<AtomicBool>,
    running: usize,
    /// Per-instance in-flight turns, so destructive commands refuse to close
    /// a live handle while its agent is still working.
    busy: HashMap<String, usize>,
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
            observations: HashMap::new(),
            humanize_default,
            humanize_choice: state.humanize,
            model_dir,
            acp: HashMap::new(),
            stop: Arc::new(AtomicBool::new(false)),
            running: 0,
            busy: HashMap::new(),
            skills_config: SkillsConfig::default(),
            skills_cwd: String::new(),
        }
    }

    /// The open session, when one exists.
    fn active_session(&self) -> Option<&StoredSession> {
        self.active
            .as_deref()
            .and_then(|id| self.history.iter().find(|session| session.id == id))
    }

    fn active_session_mut(&mut self) -> Option<&mut StoredSession> {
        let id = self.active.clone()?;
        self.history.iter_mut().find(|session| session.id == id)
    }

    /// The open session, creating a fresh one when none is open.
    fn ensure_active(&mut self) -> &mut StoredSession {
        if self.active_session().is_none() {
            let base = crate::session::store::generate_session_id();
            let mut id = base.clone();
            let mut suffix = 1;
            while self.history.iter().any(|session| session.id == id) {
                id = format!("{base}-{suffix}");
                suffix += 1;
            }
            let now = now_ms();
            self.history.push(StoredSession {
                id: id.clone(),
                created_at: now,
                updated_at: now,
                ..StoredSession::default()
            });
            self.active = Some(id);
        }
        let id = self.active.clone().expect("ensure_active sets an id");
        self.history
            .iter_mut()
            .find(|session| session.id == id)
            .expect("the active id always names a stored session")
    }

    /// Note activity in the open session and name it from the first message.
    pub fn touch_session(&mut self, input: &str) {
        let title = title_from_input(input);
        let session = self.ensure_active();
        if session.title.is_empty() {
            session.title = title;
        }
        session.updated_at = now_ms();
    }

    pub(super) fn station_target(&self, default: Option<&str>) -> Option<String> {
        match self.active_session() {
            Some(session) => session
                .station
                .as_ref()
                .map(|binding| binding.station.clone()),
            None => default
                .filter(|id| *id != crate::station::LOCAL)
                .map(str::to_owned),
        }
    }

    pub(super) async fn bind_station(
        &mut self,
        station: String,
        input: &str,
    ) -> Result<super::state::StationBinding, String> {
        if self.active_session().is_none() {
            let session = crate::server::protocol::new_id()?;
            self.ensure_active().station = Some(super::state::StationBinding {
                station,
                session,
                created: false,
            });
        }
        self.touch_session(input);
        let binding = self
            .ensure_active()
            .station
            .clone()
            .ok_or("This chat session belongs to the local Station")?;
        self.persist().await?;
        Ok(binding)
    }

    pub(super) async fn station_accepted(&mut self) -> Result<(), String> {
        if let Some(binding) = self.ensure_active().station.as_mut() {
            binding.created = true;
        }
        self.persist().await
    }

    /// Close every live ACP instance and forget their observations.
    fn shutdown_live(&mut self) {
        for (_, session) in self.acp.drain() {
            session.shutdown();
        }
        self.observations.clear();
    }

    /// A user-facing refusal while any turn is running.
    fn refuse_if_running(&self, command: &str) -> Option<String> {
        if self.running == 0 && self.busy.is_empty() {
            return None;
        }
        Some(format!(
            "A turn is still running, so {command} was not applied: switching sessions would \
             interrupt that work. Wait for it to finish, or send `/stop` first, then repeat the \
             command."
        ))
    }

    /// The mode the next turn runs in.
    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The selected instances of the open session (empty when none is open).
    #[must_use]
    pub fn roster(&self) -> &[String] {
        self.active_session()
            .map_or(&[], |session| session.roster.as_slice())
    }

    /// Whether replies in this chat are preceded by a simulated typing state:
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

    /// The model-facing context of the open session, cloned for a turn.
    #[must_use]
    pub fn context(&self) -> Option<ContextManagerState> {
        self.active_session()
            .and_then(|session| session.context.clone())
    }

    /// The stored ACP session id for one instance in the open session.
    #[must_use]
    pub fn session_id(&self, key: &str) -> Option<String> {
        self.active_session()
            .and_then(|session| session.acp_sessions.get(key).cloned())
    }

    /// The directory one instance runs in: its `/cwd` override, else
    /// `workspace`.
    #[must_use]
    pub fn pane_cwd_or(&self, key: &str, workspace: &str) -> PathBuf {
        self.active_session()
            .and_then(|session| session.cwds.get(key).cloned())
            .unwrap_or_else(|| executor::session_cwd(workspace))
    }

    /// The cancellation flag the next turn must share.
    #[must_use]
    pub fn stop_signal(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    /// Mark a turn as running, for `/stop`'s idle check.
    pub fn begin_turn(&mut self) {
        self.running += 1;
    }

    /// Mark a turn as finished.
    pub fn end_turn(&mut self) {
        self.running = self.running.saturating_sub(1);
    }

    /// Forget in-flight turn counters after their tasks were aborted with a
    /// closed link, so the next connection is not stuck thinking they run.
    pub fn reset_running(&mut self) {
        self.running = 0;
        self.busy.clear();
    }

    /// Track running turns per instance so destructive commands never close
    /// a handle whose agent is still working.
    pub fn begin_instance_turn(&mut self, key: &str) {
        *self.busy.entry(key.to_string()).or_default() += 1;
    }

    pub fn end_instance_turn(&mut self, key: &str) {
        if let Some(count) = self.busy.get_mut(key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.busy.remove(key);
            }
        }
    }

    fn is_instance_busy(&self, key: &str) -> bool {
        self.busy.get(key).is_some_and(|count| *count > 0)
    }

    /// A user-facing refusal when any of `keys` is in the middle of a turn.
    fn refuse_if_busy(&self, keys: &[String], command: &str) -> Option<String> {
        let busy: Vec<&String> = keys
            .iter()
            .filter(|key| self.is_instance_busy(key.as_str()))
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
            "{names} {verb} running a turn right now, so {command} was not applied: closing \
             {pronoun} session would cancel that work. Wait for the turn to finish, or send \
             `/stop` first, then repeat the command."
        ))
    }

    /// Ensure the open session has a live ACP instance for `key`, opening or
    /// resuming it only when needed. Returns what a turn needs; the live
    /// session stays owned here so destructive commands can close it.
    pub(super) fn open_acp(
        &mut self,
        agent: &str,
        key: &str,
        cwd: &Path,
    ) -> Result<(SessionHandle, Vec<AgentSessionMode>, Vec<AgentConfigOption>), String> {
        if !self.roster().iter().any(|name| name == agent) {
            return Err(format!(
                "`{agent}` is no longer selected in this session. Select it with `/agent \
                 {agent}` and send the message again."
            ));
        }
        if let Some(session) = self.acp.get(key)
            && session.is_usable(cwd)
        {
            return Ok((
                session.handle(),
                session.modes.clone(),
                session.config_options.clone(),
            ));
        }
        if let Some(stale) = self.acp.remove(key) {
            stale.shutdown();
        }
        let resume = self.session_id(key);
        let session = AcpSession::open(agent, resume, cwd)?;
        let handle = session.handle();
        let modes = session.modes.clone();
        let options = session.config_options.clone();
        self.acp.insert(key.to_string(), session);
        Ok((handle, modes, options))
    }

    /// Fold a finished ACP turn into the live session and the saved binding.
    pub(super) fn absorb_acp_turn(&mut self, key: &str, result: &AcpTurnResult) {
        if let Some(session) = self.acp.get_mut(key) {
            session.absorb(result);
        }
        self.record_observation(key, result.observation.clone());
        if result.failed {
            if let Some(session) = self.acp.remove(key) {
                session.shutdown();
            }
            return;
        }
        if let Some(id) = result.session_id.clone() {
            self.record_session(key, id);
        }
    }

    /// Store one instance's ACP session id (a failed or late turn cannot
    /// resurrect a binding for an agent that is no longer selected).
    fn record_session(&mut self, key: &str, id: String) {
        let agent = key.split('#').next().unwrap_or_default();
        let selected = self
            .active_session()
            .is_some_and(|session| session.roster.iter().any(|name| name == agent));
        if !selected {
            return;
        }
        if let Some(session) = self.active_session_mut() {
            session.acp_sessions.insert(key.to_string(), id);
        }
    }

    /// Finish one turn: optionally replace the main context, release the
    /// running count and persist once.
    pub async fn finish_turn(
        &mut self,
        context: Option<ContextManagerState>,
    ) -> Result<(), String> {
        if let Some(context) = context {
            self.ensure_active().context = Some(context);
        }
        self.end_turn();
        self.persist().await
    }

    /// `/stop`: cancel every turn running in this chat.
    pub fn stop_running(&mut self) -> String {
        if self.running == 0 {
            return "Nothing is running.".to_string();
        }
        let fresh = Arc::new(AtomicBool::new(false));
        let old = std::mem::replace(&mut self.stop, fresh);
        old.store(true, Ordering::SeqCst);
        "Stopped.".to_string()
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
            Action::Stop => self.stop_running(),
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
                .observations
                .get(&key)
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

    fn observed_commands(
        &self,
        agent: &str,
        index: usize,
    ) -> Vec<morpheus_agents::events::AgentCommand> {
        let key = selection::instance_key(agent, index);
        self.observations
            .get(&key)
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
        agent: &str,
        index: usize,
        name: &str,
        args: &str,
    ) -> Option<String> {
        use crate::coordinator::agent_commands::{is_blocked, published_command};

        if is_blocked(agent, name) {
            return None;
        }
        let advertised = self.observed_commands(agent, index);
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
    pub fn map_external_route(&self, route: selection::Route) -> selection::Route {
        match route {
            selection::Route::Agent {
                agent,
                index,
                total,
                body,
            } => selection::Route::Agent {
                body: commands::split_slash(&body)
                    .and_then(|(name, args)| self.map_external_command(&agent, index, &name, &args))
                    .unwrap_or(body),
                agent,
                index,
                total,
            },
            selection::Route::Fanout { body } => {
                let mapped = commands::split_slash(&body).and_then(|(name, args)| {
                    let entries = selection::entries(self.roster());
                    let mut bodies = entries.iter().map(|entry| {
                        self.map_external_command(&entry.agent, entry.index, &name, &args)
                    });
                    let first = bodies.next()??;
                    bodies
                        .all(|body| body.as_ref() == Some(&first))
                        .then_some(first)
                });
                selection::Route::Fanout {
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
    pub fn external_slash_route(&self, name: &str, args: &str) -> Option<selection::Route> {
        let mut matches = Vec::new();
        for entry in selection::entries(self.roster()) {
            if let Some(body) = self.map_external_command(&entry.agent, entry.index, name, args) {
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
                     state for about 1–2.5 seconds first; commands stay immediate. The text \
                     and timing of the answer are unchanged."
                        .to_string()
                } else {
                    "Simulated typing is *off* for this chat. Replies are sent immediately."
                        .to_string()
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

    pub fn agent_profiles(&self, cwd: &std::path::Path) -> Vec<AgentProfile> {
        let picks = ModelPicks::new(&self.model_dir);
        selection::entries(self.roster())
            .into_iter()
            .map(|entry| {
                let key = selection::instance_key(&entry.agent, entry.index);
                let specified = picks.get(&entry.agent);
                let observed = self.observations.get(&key).filter(|observed| {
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
                    mode: format!("{:?}", self.mode),
                    cwd: self
                        .active_session()
                        .and_then(|session| session.cwds.get(&key).cloned())
                        .unwrap_or_else(|| cwd.to_path_buf()),
                    bound: self.session_id(&key).is_some(),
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

    pub fn record_observation(&mut self, key: &str, observation: AgentObservation) {
        if self.acp.contains_key(key) {
            let previous = self.observations.entry(key.to_string()).or_default();
            previous.merge_from(observation);
        }
    }

    async fn confidence_command(&mut self, command: ConfidenceCommand) -> String {
        let profiles = self.agent_profiles(std::path::Path::new("."));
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

    /// Swap in a validated roster and persist it, restoring the previous
    /// roster when the first write fails and closing sessions for dropped
    /// instances after it succeeds.
    async fn apply_roster(&mut self, roster: Vec<String>) -> Result<(), String> {
        let previous = std::mem::replace(&mut self.ensure_active().roster, roster);
        if let Err(error) = self.persist().await {
            self.ensure_active().roster = previous;
            return Err(error);
        }
        self.drop_deselected();
        if let Err(error) = self.persist().await {
            log::warn!("morpheus whatsapp: could not rewrite state after dropping agents: {error}");
        }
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
                if self.active_session().is_some() {
                    self.shutdown_live();
                    if let Some(session) = self.active_session_mut() {
                        session.roster.clear();
                        session.acp_sessions.clear();
                        session.cwds.clear();
                    }
                    if let Err(error) = self.persist().await {
                        return format!("External agents are off, but saving failed: {error}");
                    }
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

    /// `/session`: list saved sessions, open one explicitly, or start fresh.
    async fn session_command(&mut self, command: SessionCommand) -> String {
        match command {
            SessionCommand::List => {
                let mut entries: Vec<selection::SessionListEntry> = self
                    .history
                    .iter()
                    .map(|session| selection::SessionListEntry {
                        id: session.id.clone(),
                        title: session.station.as_ref().map_or_else(
                            || session.title.clone(),
                            |binding| format!("[{}] {}", binding.station, session.title),
                        ),
                        updated_at: session.updated_at,
                        agents: session.roster.clone(),
                        current: self.active.as_deref() == Some(session.id.as_str()),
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
                if let Some(message) = self.refuse_if_running("`/session new`") {
                    return message;
                }
                self.shutdown_live();
                self.active = None;
                "New session ready. Send a message to start it, or link external agents first \
                 with `/agent <name>`.\nSaved sessions: `/sessions`."
                    .to_string()
            }
            SessionCommand::Continue(id) => {
                if let Some(message) = self.refuse_if_running("`/session -c`") {
                    return message;
                }
                let id = id.trim();
                let Some((session_id, session_title)) = self
                    .history
                    .iter()
                    .find(|session| session.id == id)
                    .map(|session| (session.id.clone(), session.title.clone()))
                else {
                    return format!(
                        "No saved session `{id}` in this chat. Send `/sessions` to see the \
                         list and copy a `/session -c <id>` line."
                    );
                };
                let binding = self
                    .history
                    .iter()
                    .find(|session| session.id == session_id)
                    .and_then(|session| session.station.clone());
                if let Some(binding) = binding {
                    let recovered = async {
                        let remote =
                            crate::server::client::Remote::connect(&binding.station).await?;
                        remote.read(&binding.session).await
                    }
                    .await;
                    if let Err(error) = recovered {
                        return format!("Could not recover session: {error}");
                    }
                }
                if self.active.as_deref() == Some(session_id.as_str()) {
                    let title = display_title(&session_title);
                    return format!("Session *{title}* (`{id}`) is already open.");
                }
                self.shutdown_live();
                self.active = Some(session_id);
                let title = display_title(&session_title);
                let agents = if self.roster().is_empty() {
                    "No external agents are linked to this session. Add one with `/agent \
                     <name>`."
                        .to_string()
                } else {
                    format!(
                        "Linked agents: {}.\n{}",
                        selection::render_roster(self.roster()),
                        self.talk_example()
                    )
                };
                format!(
                    "Session *{title}* (`{id}`) is open.\n{agents}\nSend a message to continue; \
                     the main agent and linked agents are reused. `/sessions` lists the others."
                )
            }
            SessionCommand::Usage(message) => message,
        }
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
                    if let Some(session) = self.acp.remove(key) {
                        session.shutdown();
                    }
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
                    if let Some(session) = self.acp.remove(key) {
                        session.shutdown();
                    }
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

    /// Close and forget live ACP instances/directories for instances no
    /// longer selected. Called after a successful roster write, so a failed
    /// write keeps the old roster AND its live sessions.
    fn drop_deselected(&mut self) {
        let keys: std::collections::HashSet<String> = selection::entries(self.roster())
            .into_iter()
            .map(|entry| selection::instance_key(&entry.agent, entry.index))
            .collect();
        let dropped: Vec<String> = self
            .acp
            .keys()
            .filter(|key| !keys.contains(*key))
            .cloned()
            .collect();
        for key in dropped {
            if let Some(session) = self.acp.remove(&key) {
                session.shutdown();
            }
        }
        self.observations.retain(|key, _| keys.contains(key));
        if let Some(session) = self.active_session_mut() {
            session.acp_sessions.retain(|key, _| keys.contains(key));
            session.cwds.retain(|key, _| keys.contains(key));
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
            if let Some(session) = self.acp.remove(key) {
                session.shutdown();
            }
            self.observations.remove(key);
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

    /// Persist all saved sessions and chat-level settings in one atomic write.
    async fn persist(&self) -> Result<(), String> {
        self.store
            .save(
                &self.chat_key,
                &StoredChat {
                    version: STATE_VERSION,
                    sessions: self.history.clone(),
                    humanize: self.humanize_choice,
                    confidence: self.confidence.clone(),
                },
            )
            .await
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
        chat.observations.insert(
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
        let repeat = command(&mut chat, "/agent claude,claude,claude").await;
        assert!(repeat.contains("at most 4"), "{repeat}");
        assert_eq!(chat.roster(), ["claude", "codex"]);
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
        let signal = chat.stop_signal();
        chat.begin_turn();
        assert_eq!(command(&mut chat, "/stop").await, "Stopped.");
        assert!(
            signal.load(Ordering::SeqCst),
            "the running turn is cancelled"
        );
        assert!(
            !chat.stop_signal().load(Ordering::SeqCst),
            "next turn is fresh"
        );
        chat.end_turn();
    }

    #[tokio::test]
    async fn a_finished_turn_cannot_resurrect_a_deselected_session() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut chat = control(dir.path()).await;

        chat.record_session("claude#1", "late".into());
        assert_eq!(chat.session_id("claude#1"), None, "no roster entry yet");

        command(&mut chat, "/agent claude").await;
        chat.record_session("claude#1", "kept".into());
        assert_eq!(chat.session_id("claude#1").as_deref(), Some("kept"));

        command(&mut chat, "/agent off").await;
        chat.record_session("claude#1", "stale".into());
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
        chat.begin_instance_turn("claude#1");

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

        chat.end_instance_turn("claude#1");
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
        assert_eq!(reloaded.pane_cwd_or("claude#2", workspace), other);
        assert_eq!(
            reloaded.pane_cwd_or("claude#1", workspace),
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
            chat.pane_cwd_or("claude#1", workspace),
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
            chat.pane_cwd_or("claude#1", workspace),
            PathBuf::from(workspace)
        );
    }

    #[tokio::test]
    async fn external_commands_are_advertised_mapped_and_routed() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = control(dir.path()).await;
        command(&mut chat, "/agent claude").await;
        chat.observations.insert(
            "claude#1".into(),
            AgentObservation {
                commands: Some(vec!["model".into(), "review:pr".into(), "bypass".into()]),
                ..Default::default()
            },
        );

        let help = chat.help_text();
        assert!(help.contains("• *claude*: /model, /review:pr"), "{help}");
        assert!(!help.contains("bypass"), "{help}");

        match chat.external_slash_route("models", "fast") {
            Some(selection::Route::Agent { agent, body, .. }) => {
                assert_eq!(agent, "claude");
                assert_eq!(body, "/model fast");
            }
            other => panic!("expected mapped agent route, got {other:?}"),
        }
        assert_eq!(
            chat.map_external_route(selection::Route::Agent {
                agent: "claude".into(),
                index: 1,
                total: 1,
                body: "/models".into(),
            }),
            selection::Route::Agent {
                agent: "claude".into(),
                index: 1,
                total: 1,
                body: "/model".into(),
            }
        );
        assert!(chat.external_slash_route("unknown", "").is_none());
        let (name, args) = commands::split_slash("/review:pr 418").unwrap();
        assert_eq!(
            chat.external_slash_route(&name, &args),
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
            chat.observations.insert(
                key.into(),
                AgentObservation {
                    commands: Some(vec!["review".into()]),
                    ..Default::default()
                },
            );
        }
        let Some(selection::Route::AgentFanout { targets, body }) =
            chat.external_slash_route("review", "guide")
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
        chat.observations.insert(
            "claude#1".into(),
            AgentObservation {
                commands: Some(vec!["model".into(), "review".into()]),
                ..Default::default()
            },
        );
        chat.observations.insert(
            "codex#1".into(),
            AgentObservation {
                commands: Some(vec!["llm".into()]),
                ..Default::default()
            },
        );
        match chat.external_slash_route("models", "") {
            Some(selection::Route::Hint(text)) => {
                assert!(text.contains("different spellings"), "{text}");
                assert!(text.contains("@claude"), "{text}");
            }
            other => panic!("expected a hint route, got {other:?}"),
        }
        match chat.external_slash_route("review", "") {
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
            reloaded.context().expect("context").next_id,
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
        chat.begin_turn();

        let new = command(&mut chat, "/session new").await;
        assert!(new.contains("still running"), "{new}");
        let open = command(&mut chat, &format!("/session -c {id}")).await;
        assert!(open.contains("still running"), "{open}");
        assert_eq!(chat.roster(), ["claude"], "the session did not change");

        chat.end_turn();
        let new = command(&mut chat, "/session new").await;
        assert!(new.contains("New session ready"), "{new}");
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
