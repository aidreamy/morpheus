//! One WhatsApp chat's concurrent turn runtime: the main harness, ACP
//! instances and fan-out.
//!
//! Each chat gets one shared [`ChatSession`] (see [`super::agent`]). There is
//! per-chat FIFO for all traffic. Main-agent turns and shell commands share an
//! execution lock. Each ACP instance has its own lock, so different agents can
//! run in parallel. The shared [`ChatControl`] owns the saved sessions, open
//! session, roster, live ACP handles and context.
//!
//! A main-agent turn assembles a fresh harness (the ONE assembly in
//! `crate::assembly`), runs it while draining its events, and stores the
//! returned context. An external turn drives one ACP instance through
//! [`super::executor`]. `@all` runs one turn per instance concurrently and
//! labels every reply with the agent (and instance) that produced it.

use std::collections::HashMap;
use std::sync::{
    Arc, Mutex as StdMutex,
    atomic::{AtomicBool, Ordering},
};

use tokio::sync::{Mutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinSet;

use morpheus_agents::model_picks::ModelPicks;
use morpheus_tools::question::types::AnswerItem;

use crate::harness::context::ContextItem;
use crate::harness::core::wait_for_stop_signal;
use crate::harness::{ContextManagerState, HarnessEvent, Mode, PermissionAction};
use crate::setup::data_dir_override;

use super::config::RuntimeConfig;
use super::control::{ChatControl, SessionLabel, TurnReservation};
use super::executor;
use super::queue::{QueuedLock, enqueue};
use super::reply::{self, truncate};
use super::selection::{self, Route};

/// How the agent loop of one turn ended.
#[derive(Default)]
struct Turn {
    /// Streamed assistant text, kept as a fallback when the context manager
    /// has no sealed final answer (e.g. a stopped turn).
    tokens: String,
    /// The context snapshot returned by `Done`/`Stopped`/`Error`.
    context: Option<ContextManagerState>,
    /// The fatal error message, when the turn failed.
    error: Option<String>,
    /// Whether the turn was interrupted.
    stopped: bool,
    /// Tools the loop asked approval for. There is no approval dialog on
    /// WhatsApp, so they were denied; the reply tells the user why.
    denied_tools: Vec<String>,
}

impl Turn {
    /// Collect one harness event, answering the loop where it would
    /// otherwise block forever waiting for a UI.
    fn absorb(
        &mut self,
        event: HarnessEvent,
        answer_tx: &mpsc::UnboundedSender<Result<Vec<AnswerItem>, String>>,
        perm_tx: &mpsc::UnboundedSender<PermissionAction>,
    ) -> bool {
        match event {
            HarnessEvent::Token { text } => self.tokens.push_str(&text),
            HarnessEvent::ClearAssistant => self.tokens.clear(),
            HarnessEvent::Done { context, .. } => {
                self.context = Some(context);
                return true;
            }
            HarnessEvent::Stopped { context } => {
                self.context = Some(context);
                self.stopped = true;
                return true;
            }
            HarnessEvent::Error {
                message, context, ..
            } => {
                self.error = Some(message);
                if context.is_some() {
                    self.context = context;
                }
                return true;
            }
            HarnessEvent::PermissionRequest { tool, .. } => {
                // Deny rather than hang: the loop waits for an answer, and
                // there is no interactive surface here. Denying is the safe
                // choice; `/mode yolo` is the explicit opt-in to run tools
                // without approval.
                if !self.denied_tools.contains(&tool) {
                    self.denied_tools.push(tool);
                }
                let _ = perm_tx.send(PermissionAction::Deny);
            }
            HarnessEvent::QuestionRequest { .. } => {
                // `ask_questions` is hidden from the model on this surface,
                // but a stale registration must not wedge the loop.
                let _ =
                    answer_tx.send(Err("Interactive questions are not available on WhatsApp. \
                     Ask the user directly in your reply instead."
                        .to_string()));
            }
            HarnessEvent::Toast { message, .. } => {
                // Toasts are TUI chrome; keep them observable without
                // spamming the chat.
                log::warn!("morpheus whatsapp: {message}");
            }
            _ => {}
        }
        false
    }

    fn reply(&self, first_item_id: u64) -> String {
        let final_answer = self
            .context
            .as_ref()
            .and_then(|state| match state.items.back() {
                Some(ContextItem::Closure { id, content, .. }) if *id >= first_item_id => {
                    Some(content.as_str())
                }
                _ => None,
            });
        let body = if let Some(error) = &self.error {
            format!("The agent could not complete this turn: {error}")
        } else if let Some(answer) = final_answer.filter(|answer| !answer.trim().is_empty()) {
            answer.to_string()
        } else if !self.tokens.trim().is_empty() {
            self.tokens.trim().to_string()
        } else if self.stopped {
            CANCELLED.to_string()
        } else {
            "The agent finished without a textual reply.".to_string()
        };

        let mut reply = truncate(body);
        if !self.denied_tools.is_empty() {
            reply.push_str(&format!(
                "\n\n_Tools requiring approval were denied (no approval dialog on WhatsApp): {}. \
                 Use `/mode yolo` if you want them to run._",
                self.denied_tools.join(", ")
            ));
        }
        reply
    }
}

struct TargetTurn {
    lock: QueuedLock,
    reservation: TurnReservation,
}

struct Execution {
    // Keep the target held until its context or ACP binding is committed.
    _target: OwnedMutexGuard<()>,
    reservation: TurnReservation,
    permit: OwnedSemaphorePermit,
}

enum Targets {
    Main { shell: bool, turn: TargetTurn },
    Agents(Vec<(selection::RosterEntry, TargetTurn)>),
}

pub(super) struct PreparedTurn {
    body: String,
    images: Vec<Vec<u8>>,
    targets: Targets,
    refused: Vec<String>,
    label: SessionLabel,
    pub(super) show_typing: bool,
}

/// The execution locks for one saved session. Independent targets can work
/// concurrently, even when the session is no longer active in the chat.
pub struct ChatSession {
    config: Arc<RuntimeConfig>,
    chat_key: String,
    id: String,
    /// Mode, saved sessions, live ACP instances and context, shared with the
    /// router and commands.
    control: Arc<Mutex<ChatControl>>,
    /// Serializes main-agent turns, whose context is one ordered transcript.
    main_turn: Arc<Mutex<()>>,
    execution_slots: Arc<Semaphore>,
    /// Serializes turns per ACP instance (`claude#1`, ...): one ACP session
    /// cannot run two prompts at once. Different instances still run together.
    instance_locks: StdMutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl ChatSession {
    /// Start the runtime for one chat. No session is opened automatically.
    #[must_use]
    pub fn new(
        config: Arc<RuntimeConfig>,
        chat_key: String,
        id: String,
        control: Arc<Mutex<ChatControl>>,
        execution_slots: Arc<Semaphore>,
    ) -> Self {
        Self {
            config,
            chat_key,
            id,
            control,
            main_turn: Arc::default(),
            execution_slots,
            instance_locks: StdMutex::new(HashMap::new()),
        }
    }

    fn background_session_id(&self) -> String {
        format!("whatsapp:{}:{}", self.chat_key, self.id)
    }

    fn instance_lock(&self, key: &str) -> Arc<Mutex<()>> {
        Arc::clone(
            self.instance_locks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry(key.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    /// Resolve the route and reserve each execution target before the next
    /// message for this chat can be admitted.
    pub(super) fn prepare(
        &self,
        control: &mut ChatControl,
        route: Route,
        own_chat: bool,
        images: Vec<Vec<u8>>,
    ) -> Result<PreparedTurn, String> {
        let label = control.session_label(&self.id);
        let shell = matches!(&route, Route::Shell(_));
        let mut refused = Vec::new();
        let (body, targets) = match route {
            Route::Main { body } | Route::Passthrough(body) | Route::Shell(body) => {
                let reservation = control
                    .reserve_turn(&self.id, None)
                    .ok_or_else(|| label.reply(TARGET_BUSY.to_string()))?;
                let turn = TargetTurn {
                    lock: enqueue(Arc::clone(&self.main_turn)),
                    reservation,
                };
                (body, Targets::Main { shell, turn })
            }
            Route::Agent {
                agent,
                index,
                total,
                body,
            } => {
                let target = selection::RosterEntry {
                    agent,
                    index,
                    total,
                };
                let turn = self
                    .reserve_agent(control, &target)
                    .ok_or_else(|| label.reply(target_busy(&target)))?;
                (body, Targets::Agents(vec![(target, turn)]))
            }
            Route::AgentFanout { targets, body } => {
                let mut accepted = Vec::new();
                for target in targets {
                    if let Some(turn) = self.reserve_agent(control, &target) {
                        accepted.push((target, turn));
                    } else {
                        refused.push(target_busy(&target));
                    }
                }
                if accepted.is_empty() {
                    return Err(label.reply(refused.join("\n\n")));
                }
                (body, Targets::Agents(accepted))
            }
            Route::Hint(message) => return Err(label.reply(message)),
        };
        Ok(PreparedTurn {
            body,
            images,
            targets,
            refused,
            label,
            show_typing: control.humanize() && !own_chat,
        })
    }

    fn reserve_agent(
        &self,
        control: &mut ChatControl,
        target: &selection::RosterEntry,
    ) -> Option<TargetTurn> {
        let key = selection::instance_key(&target.agent, target.index);
        let reservation = control.reserve_turn(&self.id, Some(key.clone()))?;
        Some(TargetTurn {
            lock: enqueue(self.instance_lock(&key)),
            reservation,
        })
    }

    async fn start_turn(&self, turn: TargetTurn) -> Option<Execution> {
        let TargetTurn { lock, reservation } = turn;
        let stop = Arc::clone(&reservation.stop);
        tokio::select! {
            biased;
            () = wait_for_stop_signal(Some(stop)) => None,
            execution = async {
                let target = lock.await;
                let permit = Arc::clone(&self.execution_slots).acquire_owned().await.ok()?;
                Some(Execution { _target: target, reservation, permit })
            } => execution,
        }
    }

    pub(super) async fn execute(
        self: &Arc<Self>,
        work: PreparedTurn,
        replies: &mpsc::Sender<String>,
    ) {
        let PreparedTurn {
            body,
            images,
            targets,
            refused,
            label,
            ..
        } = work;
        let replies = &TurnReplies {
            sender: replies,
            label,
        };
        for reply in refused {
            emit(replies, reply);
        }
        match targets {
            Targets::Main { shell, turn } => {
                let Some(execution) = self.start_turn(turn).await else {
                    emit(replies, CANCELLED.to_string());
                    return;
                };
                if shell {
                    self.shell_turn(&body, &execution.reservation.stop, replies)
                        .await;
                } else {
                    self.run_turn(&body, images, execution, replies).await;
                }
            }
            Targets::Agents(mut targets) if targets.len() == 1 => {
                let (target, turn) = targets.pop().expect("one target");
                self.agent_turn(&target, &body, images, turn, replies).await;
            }
            Targets::Agents(targets) => self.fanout(targets, &body, images, replies).await,
        }
    }

    /// Assemble the harness for this turn and publish its terminal event
    /// before waiting for MCP cleanup.
    async fn run_turn(
        &self,
        input: &str,
        images: Vec<Vec<u8>>,
        execution: Execution,
        replies: &TurnReplies<'_>,
    ) {
        let stop_signal = Arc::clone(&execution.reservation.stop);
        let (mode, context, profiles) = {
            let mut control = self.control.lock().await;
            if stop_signal.load(Ordering::Relaxed) {
                emit(replies, CANCELLED.to_string());
                return;
            }
            control.touch_session(&self.id, input);
            (
                agent_mode(control.mode_for(Some(&self.id))),
                control.context(&self.id),
                control.agent_profiles(
                    Some(&self.id),
                    &executor::session_cwd(&self.config.agent.cwd),
                ),
            )
        };
        let session_id = self.background_session_id();
        if !cfg!(test) {
            crate::agent_profiles::discover(&profiles, &tokio::runtime::Handle::current());
        }
        let cards = crate::agent_profiles::render_cards(&profiles).map(|mut cards| {
            cards.push_str("These are this chat's selected agents. Recommend a suitable agent if useful. The user can send @agent or @agent#number to address it.\n");
            cards
        });
        let first_item_id = context.as_ref().map_or(0, |state| state.next_id);
        let mut assembly = self.config.assembly(
            mode,
            context,
            Some(crate::assembly::session_affinity_id(&session_id)),
        );
        // Attached pictures ride the user turn, exactly like the TUI and GUI
        // main loop: the harness moves them onto the context at loop start.
        assembly.user_images = images
            .iter()
            .map(|png| aiface::connector::ImageBlock::png(png))
            .collect();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let mut harness = match crate::assembly::assemble(assembly, &event_tx).await {
            Ok(harness) => harness
                .with_background_session(session_id)
                .with_external_agent_cards(cards),
            Err(error) => {
                emit(
                    replies,
                    format!("Could not start the agent for this chat: {error}"),
                );
                drop(execution.permit);
                self.save_turn(None).await;
                return;
            }
        };

        let (answer_tx, answer_rx) = mpsc::unbounded_channel();
        let (perm_tx, perm_rx) = mpsc::unbounded_channel();
        let mut turn = Turn::default();
        let mut execution = Some(execution);
        let mut running = std::pin::pin!(harness.run_agent_loop(
            input,
            event_tx,
            answer_rx,
            perm_rx,
            stop_signal,
        ));
        loop {
            tokio::select! {
                biased;
                Some(event) = event_rx.recv() => {
                    if turn.absorb(event, &answer_tx, &perm_tx)
                        && let Some(execution) = execution.take()
                    {
                        emit(replies, turn.reply(first_item_id));
                        drop(execution.permit);
                        self.save_turn(turn.context.take()).await;
                    }
                }
                _ = &mut running => break,
            }
        }

        if let Some(execution) = execution {
            while let Ok(event) = event_rx.try_recv() {
                turn.absorb(event, &answer_tx, &perm_tx);
            }
            emit(replies, turn.reply(first_item_id));
            drop(execution.permit);
            self.save_turn(turn.context.take()).await;
        }
    }

    async fn save_turn(&self, context: Option<ContextManagerState>) {
        let mut control = self.control.lock().await;
        if let Err(error) = control.save_turn(&self.id, context).await {
            log::warn!("morpheus whatsapp: could not persist the chat state: {error}");
        }
    }

    /// Run one ACP instance and format its labeled reply. Turns on the same
    /// instance are serialized; different instances run concurrently.
    async fn agent_turn(
        &self,
        target: &selection::RosterEntry,
        input: &str,
        images: Vec<Vec<u8>>,
        turn: TargetTurn,
        replies: &TurnReplies<'_>,
    ) {
        let selection::RosterEntry {
            agent,
            index,
            total,
        } = target;
        let (index, total) = (*index, *total);
        let Some(execution) = self.start_turn(turn).await else {
            emit(
                replies,
                reply::format_agent_reply(agent, index, total, CANCELLED),
            );
            return;
        };
        let stop = &execution.reservation.stop;
        let key = selection::instance_key(agent, index);
        let (mode, start) = {
            let mut control = self.control.lock().await;
            if stop.load(Ordering::Relaxed) {
                emit(
                    replies,
                    reply::format_agent_reply(agent, index, total, CANCELLED),
                );
                return;
            }
            control.touch_session(&self.id, input);
            let cwd = control.pane_cwd_or(&self.id, &key, &self.config.agent.cwd);
            (
                agent_mode(control.mode_for(Some(&self.id))),
                control.open_acp(&self.id, agent, &key, &cwd),
            )
        };

        let (handle, modes, options) = match start {
            Ok(start) => start,
            Err(error) => {
                emit(
                    replies,
                    reply::format_agent_error(agent, index, total, &error),
                );
                drop(execution.permit);
                self.save_turn(None).await;
                return;
            }
        };
        let model = ModelPicks::new(&data_dir_override().join("agents"))
            .get(agent)
            .map(str::to_string);
        let result = executor::run(
            handle,
            input.to_string(),
            images,
            modes,
            options,
            mode,
            model,
            mode == Mode::Yolo,
            Arc::clone(stop),
        )
        .await;
        log::debug!(
            "morpheus whatsapp: {} turn ended ({})",
            key,
            result.stop_reason
        );
        let reply = if result.failed {
            reply::format_agent_error(agent, index, total, &result.output)
        } else {
            let mut body = result.output.clone();
            if let Some(note) = reply::denial_note(&result.denied_tools) {
                body.push_str(&note);
            }
            reply::format_agent_reply(agent, index, total, body)
        };
        emit(replies, reply);
        drop(execution.permit);
        let mut control = self.control.lock().await;
        control.absorb_acp_turn(&self.id, &key, &result);
        if let Err(error) = control.save_turn(&self.id, None).await {
            log::warn!("morpheus whatsapp: could not persist the chat state: {error}");
        }
    }

    /// Each child publishes its own result. Joining only supervises cleanup.
    async fn fanout(
        self: &Arc<Self>,
        targets: Vec<(selection::RosterEntry, TargetTurn)>,
        input: &str,
        images: Vec<Vec<u8>>,
        replies: &TurnReplies<'_>,
    ) {
        let input = Arc::<str>::from(input);
        let images = Arc::new(images);
        let mut turns = JoinSet::new();
        for (target, turn) in targets {
            let session = Arc::clone(self);
            let input = Arc::clone(&input);
            let images = Arc::clone(&images);
            let sender = replies.sender.clone();
            let label = replies.label.clone();
            turns.spawn(async move {
                session
                    .agent_turn(
                        &target,
                        &input,
                        (*images).clone(),
                        turn,
                        &TurnReplies {
                            sender: &sender,
                            label,
                        },
                    )
                    .await;
            });
        }
        while let Some(joined) = turns.join_next().await {
            if let Err(error) = joined {
                log::error!("morpheus whatsapp: an @all turn panicked: {error}");
            }
        }
    }

    async fn shell_turn(&self, body: &str, stop: &AtomicBool, replies: &TurnReplies<'_>) {
        let control = self.control.lock().await;
        let reply = if stop.load(Ordering::Relaxed) {
            CANCELLED.to_string()
        } else if control.mode_for(Some(&self.id)) != Mode::Command {
            "Shell command cancelled because command mode ended.".to_string()
        } else {
            drop(control);
            // Dropping the Bash output stream can leave its process running.
            self.run_shell(body).await
        };
        emit(replies, reply);
    }

    /// Command mode: the message IS a shell command. No LLM call, no
    /// context mutation - the conversation history is preserved untouched.
    async fn run_shell(&self, command: &str) -> String {
        use crate::harness::Tools;

        if command.trim().is_empty() {
            return "Send a shell command, or `/mode build` to return to the agent.".to_string();
        }

        if self.config.agent.disabled_tools.contains("bash_run") {
            return "Shell commands are disabled in your tool settings (`bash_run` is off). \
                    Re-enable it in `.morpheus-tools.json` or `setup.json` to use command mode."
                .to_string();
        }

        let tools = crate::harness::MorpheusTools::new(&self.config.agent.cwd);
        match tools
            .dispatch("bash_run", serde_json::json!({ "command": command }))
            .await
        {
            Ok(output) if output.trim().is_empty() => {
                "Command finished with no output.".to_string()
            }
            Ok(output) => truncate(output),
            Err(error) => format!("Command failed: {error}"),
        }
    }
}

fn agent_mode(mode: Mode) -> Mode {
    // A prompt routed to an agent uses the current permission policy.
    // Command mode's shell permissions only apply to explicit shell work.
    match mode {
        Mode::Command => Mode::Build,
        mode => mode,
    }
}

const CANCELLED: &str = "Turn cancelled.";

const TARGET_BUSY: &str = "This agent already has a message waiting. Try again after a reply.";

fn target_busy(target: &selection::RosterEntry) -> String {
    reply::format_agent_reply(&target.agent, target.index, target.total, TARGET_BUSY)
}

struct TurnReplies<'a> {
    sender: &'a mpsc::Sender<String>,
    label: SessionLabel,
}

/// Each admitted message yields at most one reply per selected target. Its
/// bounded reply channel has a slot for every target, even on a slow link.
fn emit(replies: &TurnReplies<'_>, reply: String) {
    if let Err(error) = replies.sender.try_send(replies.label.reply(reply))
        && matches!(error, mpsc::error::TrySendError::Full(_))
    {
        log::error!("morpheus whatsapp: reply channel exceeded the target limit");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::Setup;
    use crate::whatsapp::{commands, state::ChatStore};
    use std::task::Poll;

    async fn runtime(dir: &std::path::Path, mode: Mode) -> Arc<ChatSession> {
        let cwd = dir.to_str().unwrap();
        let mut control = ChatControl::load(
            ChatStore::at(dir),
            "test-chat".into(),
            mode,
            false,
            Default::default(),
            cwd.into(),
        )
        .await;
        let id = control.ensure_active_id().to_owned();
        Arc::new(ChatSession::new(
            Arc::new(RuntimeConfig::from_setup(&Setup::default(), cwd)),
            "test-chat".into(),
            id,
            Arc::new(Mutex::new(control)),
            Arc::new(Semaphore::new(crate::whatsapp::MAX_ACTIVE_TURNS)),
        ))
    }

    async fn command(session: &ChatSession, text: &str) -> String {
        session
            .control
            .lock()
            .await
            .handle_command(commands::parse(text).unwrap())
            .await
    }

    async fn prepare(session: &ChatSession, route: Route) -> Result<PreparedTurn, String> {
        let mut control = session.control.lock().await;
        session.prepare(&mut control, route, false, Vec::new())
    }

    #[tokio::test]
    async fn waiting_turn_blocks_session_switch_and_is_cancelled_by_stop() {
        let dir = tempfile::tempdir().unwrap();
        let session = runtime(dir.path(), Mode::Build).await;
        let lock = session.main_turn.lock().await;
        let work = prepare(
            &session,
            Route::Main {
                body: "queued prompt".into(),
            },
        )
        .await
        .unwrap();
        let (tx, mut rx) = mpsc::channel(1);
        let mut turn = std::pin::pin!(session.execute(work, &tx));
        assert!(
            std::future::poll_fn(|cx| Poll::Ready(turn.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        let switched = command(&session, "/session new").await;
        assert!(
            switched.contains(&session.id) && switched.contains("/stop"),
            "{switched}"
        );
        assert_eq!(command(&session, "/stop").await, "Stop requested.");
        tokio::time::timeout(std::time::Duration::from_secs(1), turn)
            .await
            .expect("a stopped turn should exit while the target is still locked");
        assert!(rx.try_recv().unwrap().ends_with(CANCELLED));
        assert!(
            command(&session, "/session new")
                .await
                .contains("New session ready")
        );
        drop(lock);
    }

    #[tokio::test]
    async fn shell_waits_for_the_main_lock() {
        let dir = tempfile::tempdir().unwrap();
        let session = runtime(dir.path(), Mode::Command).await;
        let lock = session.main_turn.lock().await;
        let work = prepare(&session, Route::Shell(String::new()))
            .await
            .unwrap();
        let (tx, mut rx) = mpsc::channel(1);
        let mut turn = std::pin::pin!(session.execute(work, &tx));
        assert!(
            std::future::poll_fn(|cx| Poll::Ready(turn.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        drop(lock);
        turn.await;
        assert!(rx.try_recv().unwrap().contains("Send a shell command"));
    }

    #[tokio::test]
    async fn fanout_emits_a_finished_reply_while_another_target_is_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let names = vec!["testfast".to_string(), "testslow".to_string()];
        let mut control = ChatControl::with_agents_at(
            ChatStore::at(dir.path()),
            "test-chat".into(),
            Mode::Build,
            names.clone(),
            names,
            dir.path().join("models"),
            false,
        )
        .await;
        let id = control.ensure_active_id().to_owned();
        let session = Arc::new(ChatSession::new(
            Arc::new(RuntimeConfig::from_setup(&Setup::default(), cwd)),
            "test-chat".into(),
            id,
            Arc::new(Mutex::new(control)),
            Arc::new(Semaphore::new(2)),
        ));
        command(&session, "/agent testfast,testslow").await;
        let lock = session.instance_lock("testslow#1").lock_owned().await;
        let route = {
            let control = session.control.lock().await;
            selection::route("@all hello", control.roster(), control.installed(), false)
        };
        let work = prepare(&session, route).await.unwrap();
        let (tx, mut rx) = mpsc::channel(selection::MAX_ROSTER);
        let running = tokio::spawn(async move { session.execute(work, &tx).await });

        let first = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(first.contains("testfast"), "{first}");
        assert!(!running.is_finished());
        drop(lock);
        assert!(rx.recv().await.unwrap().contains("testslow"));
        running.await.unwrap();
    }

    #[tokio::test]
    async fn a_full_target_still_leaves_other_targets_available() {
        let dir = tempfile::tempdir().unwrap();
        let session = runtime(dir.path(), Mode::Build).await;
        let main = || Route::Main {
            body: "hello".into(),
        };
        let first = prepare(&session, main()).await.unwrap();
        let second = prepare(&session, main()).await.unwrap();
        let third = prepare(&session, main()).await;
        assert!(third.err().unwrap().ends_with(TARGET_BUSY));

        let other = prepare(
            &session,
            Route::Agent {
                agent: "testagent".into(),
                index: 1,
                total: 1,
                body: "hello".into(),
            },
        )
        .await;
        assert!(other.is_ok());
        drop((first, second));
        assert!(prepare(&session, main()).await.is_ok());
    }

    #[tokio::test]
    async fn a_mapped_switch_keeps_the_old_runtime_and_labels_both_replies() {
        let dir = tempfile::tempdir().unwrap();
        let first = runtime(dir.path(), Mode::Command).await;
        assert!(
            command(&first, &format!("/session --map {} first-job", first.id))
                .await
                .contains("@first-job")
        );
        assert!(
            command(&first, "/session new")
                .await
                .contains("New session ready")
        );
        let second_id = first.control.lock().await.ensure_active_id().to_string();
        let second = Arc::new(ChatSession::new(
            Arc::clone(&first.config),
            first.chat_key.clone(),
            second_id.clone(),
            Arc::clone(&first.control),
            Arc::clone(&first.execution_slots),
        ));
        assert!(
            command(&first, &format!("/session -c {}", first.id))
                .await
                .contains("is open")
        );

        let lock = first.main_turn.lock().await;
        let work = prepare(&first, Route::Shell(String::new())).await.unwrap();
        let (tx, mut rx) = mpsc::channel(1);
        let first_work = tokio::spawn({
            let first = Arc::clone(&first);
            async move { first.execute(work, &tx).await }
        });
        let switched = command(&first, &format!("/session -c {second_id} --map second-job")).await;
        assert!(switched.contains("@second-job"), "{switched}");
        assert!(!first_work.is_finished());

        let work = prepare(&second, Route::Shell(String::new())).await.unwrap();
        let (tx, mut second_rx) = mpsc::channel(1);
        tokio::time::timeout(std::time::Duration::from_secs(1), second.execute(work, &tx))
            .await
            .expect("the second session uses a different lock");
        assert!(
            second_rx
                .try_recv()
                .unwrap()
                .starts_with("*Session second-job*")
        );
        assert!(rx.try_recv().is_err());

        drop(lock);
        let answer = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(answer.starts_with("*Session first-job*"), "{answer}");
        assert!(answer.contains("Send a shell command"), "{answer}");
        first_work.await.unwrap();
        assert_eq!(
            first.control.lock().await.active_id(),
            Some(second_id.as_str())
        );
    }

    #[test]
    fn a_cancelled_turn_cannot_reuse_the_previous_answer() {
        let mut context = crate::harness::ContextManager::new(10_000);
        context.add_user("previous request");
        context.add_assistant("previous answer", true);
        context.close_loop();
        let snapshot = context.save_state();
        let first_item_id = snapshot.next_id;
        let turn = Turn {
            context: Some(snapshot),
            stopped: true,
            ..Turn::default()
        };
        assert_eq!(turn.reply(first_item_id), CANCELLED);
    }

    #[tokio::test]
    async fn background_owner_stays_bound_to_each_session_when_switching() {
        let dir = tempfile::tempdir().unwrap();
        let first = runtime(dir.path(), Mode::Build).await;
        let first_owner = first.background_session_id();
        assert!(
            command(&first, "/session new")
                .await
                .contains("New session ready")
        );
        let second_id = first.control.lock().await.ensure_active_id().to_owned();
        let second = ChatSession::new(
            Arc::clone(&first.config),
            first.chat_key.clone(),
            second_id.clone(),
            Arc::clone(&first.control),
            Arc::clone(&first.execution_slots),
        );
        assert_ne!(second.background_session_id(), first_owner);
        assert!(
            command(&first, &format!("/session -c {}", first.id))
                .await
                .contains("is open")
        );
        assert_eq!(first.background_session_id(), first_owner);
        assert_eq!(
            second.background_session_id(),
            format!("whatsapp:test-chat:{second_id}")
        );
    }
}
