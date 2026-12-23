//! One WhatsApp chat's concurrent turn runtime: the main harness, ACP
//! instances and fan-out.
//!
//! Each chat gets one shared [`ChatSession`] (see [`super::agent`]). There is
//! no serializing queue: messages start their turns immediately. Only the main
//! agent (one ordered context) and each ACP instance (one prompt per session)
//! serialize their own turns; different agents and chats run in parallel. The
//! durable saved sessions, open session, roster, ACP handles and context live
//! in the shared [`ChatControl`], because slash commands change them while a
//! turn may still be running.
//!
//! A main-agent turn assembles a fresh harness (the ONE assembly in
//! `crate::assembly`), runs it while draining its events, and stores the
//! returned context. An external turn drives one ACP instance through
//! [`super::executor`]. `@all` runs one turn per instance concurrently and
//! labels every reply with the agent (and instance) that produced it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinSet;

use morpheus_agents::model_picks::ModelPicks;
use morpheus_tools::question::types::AnswerItem;

use crate::harness::{ContextManagerState, Harness, HarnessEvent, Mode, PermissionAction};
use crate::setup::data_dir_override;

use super::config::RuntimeConfig;
use super::control::ChatControl;
use super::delivery::ReplyBatch;
use super::executor;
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
    ) {
        match event {
            HarnessEvent::Token { text } => self.tokens.push_str(&text),
            HarnessEvent::Done { context, .. } => self.context = Some(context),
            HarnessEvent::Stopped { context } => {
                self.context = Some(context);
                self.stopped = true;
            }
            HarnessEvent::Error {
                message, context, ..
            } => {
                self.error = Some(message);
                if context.is_some() {
                    self.context = context;
                }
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
    }

    /// The user-facing reply for this turn.
    fn reply(self, harness: &Harness) -> String {
        let body = if let Some(error) = self.error {
            format!("The agent could not complete this turn: {error}")
        } else {
            harness
                .context_manager
                .final_answer()
                .filter(|answer| !answer.trim().is_empty())
                .or_else(|| {
                    let tokens = self.tokens.trim();
                    (!tokens.is_empty()).then(|| tokens.to_string())
                })
                .unwrap_or_else(|| {
                    if self.stopped {
                        "The turn was stopped before it produced a reply.".to_string()
                    } else {
                        "The agent finished without a textual reply.".to_string()
                    }
                })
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

/// The shared runtime for one WhatsApp chat. It carries no queue: routes run
/// concurrently, serialized only per target (one turn at a time for the main
/// agent and for each ACP instance) and in delivery.
pub struct ChatSession {
    config: Arc<RuntimeConfig>,
    chat_key: String,
    /// Mode, saved sessions, live ACP instances and context, shared with the
    /// router and commands.
    control: Arc<Mutex<ChatControl>>,
    /// Serializes main-agent turns, whose context is one ordered transcript.
    main_turn: Mutex<()>,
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
        control: Arc<Mutex<ChatControl>>,
    ) -> Self {
        Self {
            config,
            chat_key,
            control,
            main_turn: Mutex::new(()),
            instance_locks: StdMutex::new(HashMap::new()),
        }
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

    /// Execute one routed message and return its replies.
    pub async fn handle_route(
        self: &Arc<Self>,
        route: Route,
        humanize: bool,
        images: Vec<Vec<u8>>,
    ) -> ReplyBatch {
        // Command mode never consults routing: every message is a shell
        // command. The router sends it as Main (see `agent.rs`). A picture is
        // prompt traffic, never a shell command.
        if images.is_empty()
            && self.control.lock().await.mode() == Mode::Command
            && let Route::Main { body } | Route::Passthrough(body) = route
        {
            return ReplyBatch::new(vec![self.run_shell(&body).await], humanize);
        }
        match route {
            Route::Main { body } | Route::Passthrough(body) => {
                ReplyBatch::new(vec![self.run_turn(&body, images).await], humanize)
            }
            Route::Agent {
                agent,
                index,
                total,
                body,
            } => ReplyBatch::new(
                vec![self.agent_turn(&agent, index, total, &body, images).await],
                humanize,
            ),
            Route::Fanout { body } => {
                let targets = selection::entries(self.control.lock().await.roster());
                ReplyBatch::new(self.fanout(targets, &body, images).await, humanize)
            }
            Route::AgentFanout { targets, body } => {
                ReplyBatch::new(self.fanout(targets, &body, images).await, humanize)
            }
            // Routing hints are control-plane answers, like commands.
            Route::Hint(text) => ReplyBatch::plain(vec![text]),
        }
    }

    /// Assemble the harness for this turn and run the agent loop, answering
    /// the loop's UI requests and waiting for it to finish.
    async fn run_turn(&self, input: &str, images: Vec<Vec<u8>>) -> String {
        let _main_guard = self.main_turn.lock().await;
        let (mode, context, stop_signal, profiles) = {
            let mut control = self.control.lock().await;
            control.begin_turn();
            control.touch_session(input);
            (
                control.mode(),
                control.context(),
                control.stop_signal(),
                control.agent_profiles(&executor::session_cwd(&self.config.agent.cwd)),
            )
        };
        if !cfg!(test) {
            crate::agent_profiles::discover(&profiles, &tokio::runtime::Handle::current());
        }
        let cards = crate::agent_profiles::render_cards(&profiles).map(|mut cards| {
            cards.push_str("These are this chat's selected agents. Recommend a suitable agent if useful. The user can send @agent or @agent#number to address it.\n");
            cards
        });
        let session_id = format!("whatsapp:{}", self.chat_key);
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
                let mut control = self.control.lock().await;
                if let Err(error) = control.finish_turn(None).await {
                    log::warn!("morpheus whatsapp: could not persist the chat state: {error}");
                }
                return format!("Could not start the agent for this chat: {error}");
            }
        };

        let (answer_tx, answer_rx) = mpsc::unbounded_channel();
        let (perm_tx, perm_rx) = mpsc::unbounded_channel();
        let mut turn = Turn::default();

        {
            let mut running = std::pin::pin!(harness.run_agent_loop(
                input,
                event_tx,
                answer_rx,
                perm_rx,
                stop_signal,
            ));
            loop {
                tokio::select! {
                    _ = &mut running => break,
                    event = event_rx.recv() => match event {
                        Some(event) => turn.absorb(event, &answer_tx, &perm_tx),
                        None => break,
                    },
                }
            }
        }

        // `run_agent_loop` returns right after sending its terminal event;
        // drain what is still queued so `Done` is never missed.
        while let Ok(event) = event_rx.try_recv() {
            turn.absorb(event, &answer_tx, &perm_tx);
        }

        // A turn that never reached the context manager keeps the previous
        // snapshot instead of erasing the conversation history.
        let context = turn.context.take();
        let mut control = self.control.lock().await;
        if let Err(error) = control.finish_turn(context).await {
            log::warn!("morpheus whatsapp: could not persist the chat state: {error}");
        }
        turn.reply(&harness)
    }

    /// Run one ACP instance and format its labeled reply. Turns on the same
    /// instance are serialized; different instances run concurrently.
    async fn agent_turn(
        &self,
        agent: &str,
        index: usize,
        total: usize,
        input: &str,
        images: Vec<Vec<u8>>,
    ) -> String {
        let key = selection::instance_key(agent, index);
        let lock = self.instance_lock(&key);
        let _instance_guard = lock.lock().await;

        let start = {
            let mut control = self.control.lock().await;
            control.begin_turn();
            control.begin_instance_turn(&key);
            control.touch_session(input);
            let mode = control.mode();
            let stop = control.stop_signal();
            let yolo = mode == Mode::Yolo;
            let cwd = control.pane_cwd_or(&key, &self.config.agent.cwd);
            control
                .open_acp(agent, &key, &cwd)
                .map(|(handle, modes, options)| (mode, stop, yolo, handle, modes, options))
        };

        let reply = match start {
            Err(error) => reply::format_agent_error(agent, index, total, &error),
            Ok((mode, stop, yolo, handle, modes, options)) => {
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
                    yolo,
                    stop,
                )
                .await;
                log::debug!(
                    "morpheus whatsapp: {} turn ended ({})",
                    key,
                    result.stop_reason
                );
                let note = reply::denial_note(&result.denied_tools);
                {
                    let mut control = self.control.lock().await;
                    control.absorb_acp_turn(&key, &result);
                }
                if result.failed {
                    reply::format_agent_error(agent, index, total, &result.output)
                } else {
                    let mut body = result.output;
                    if let Some(note) = note {
                        body.push_str(&note);
                    }
                    reply::format_agent_reply(agent, index, total, body)
                }
            }
        };

        let mut control = self.control.lock().await;
        control.end_instance_turn(&key);
        if let Err(error) = control.finish_turn(None).await {
            log::warn!("morpheus whatsapp: could not persist the chat state: {error}");
        }
        reply
    }

    /// One concurrent turn per selected instance; replies in completion order.
    async fn fanout(
        self: &Arc<Self>,
        targets: Vec<selection::RosterEntry>,
        input: &str,
        images: Vec<Vec<u8>>,
    ) -> Vec<String> {
        if targets.is_empty() {
            return vec![
                "No external agents are selected. Send `/agent <name>` first.".to_string(),
            ];
        }
        let input = input.to_string();
        let images = Arc::new(images);
        let mut turns = JoinSet::new();
        for entry in targets {
            let session = Arc::clone(self);
            let turn_input = input.clone();
            let turn_images = Arc::clone(&images);
            turns.spawn(async move {
                let reply = session
                    .agent_turn(
                        &entry.agent,
                        entry.index,
                        entry.total,
                        &turn_input,
                        (*turn_images).clone(),
                    )
                    .await;
                (entry, reply)
            });
        }
        let mut replies = Vec::new();
        while let Some(joined) = turns.join_next().await {
            match joined {
                Ok((_entry, reply)) => replies.push(reply),
                Err(error) => {
                    log::error!("morpheus whatsapp: an @all turn panicked: {error}");
                }
            }
        }
        replies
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
