//! Inbound-message routing: commands, routing and concurrent turns.
//!
//! Every chat has a shared control state and runtime. There is no FIFO turn
//! queue: each routed message starts its own task, so different agents run in
//! parallel like the TUI. Only inherently stateful targets serialize:
//!
//! - local slash commands are handled in the chat's control state;
//! - the main agent and shell commands use the chat's main lock;
//! - an ACP instance takes its own instance lock (one prompt per session);
//! - delivery takes a per-chat lock, so two replies never overlap in the chat.
//!
//! Which messages are prompts at all is not decided here: `WhatsApp::is_prompt`
//! owns that rule, so this interface and the crate's `serve` cannot drift apart
//! on self chats, echoes or noise.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::{Mutex as AsyncMutex, Semaphore, mpsc};

use morpheus_whatsapp::{ChatId, IncomingMessage, MessageContent, WhatsApp};

use super::commands;
use super::config::RuntimeConfig;
use super::control::{ChatControl, valid_session_name};
use super::delivery;
use super::queue::{QueuedLock, enqueue};
use super::selection::{self, Route};
use super::session::{ChatSession, PreparedTurn};
use super::state::ChatStore;

/// Routes inbound messages to their per-chat session.
pub struct WhatsAppAgent {
    config: Arc<RuntimeConfig>,
    store: ChatStore,
    /// Mode, saved sessions and live ACP state per chat.
    controls: Mutex<HashMap<String, Arc<AsyncMutex<ChatControl>>>>,
    /// Execution locks keyed by chat and stable session ID.
    sessions: Mutex<HashMap<(String, String), Arc<ChatSession>>>,
    admissions: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    deliveries: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    execution_slots: Arc<Semaphore>,
}

pub(super) enum MessageWork {
    Reply(String),
    Turn(Arc<ChatSession>, Box<PreparedTurn>),
}

impl MessageWork {
    pub(super) fn show_typing(&self) -> bool {
        matches!(self, Self::Turn(_, work) if work.show_typing)
    }

    pub(super) async fn execute(self, replies: mpsc::Sender<String>) {
        match self {
            Self::Reply(reply) => {
                let _ = replies.send(reply).await;
            }
            Self::Turn(session, work) => session.execute(*work, &replies).await,
        }
    }
}

impl WhatsAppAgent {
    /// Build the router over an already-resolved configuration.
    #[must_use]
    pub fn new(config: RuntimeConfig) -> Self {
        Self::with_store(config, ChatStore::new())
    }

    /// [`Self::new`] with an explicit state store (tests, custom data dirs).
    #[must_use]
    pub fn with_store(config: RuntimeConfig, store: ChatStore) -> Self {
        Self {
            config: Arc::new(config),
            store,
            controls: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            admissions: Mutex::new(HashMap::new()),
            deliveries: Mutex::new(HashMap::new()),
            execution_slots: Arc::new(Semaphore::new(super::MAX_ACTIVE_TURNS)),
        }
    }

    /// Reserve arrival order before the listener spawns the request task.
    pub(super) fn admission(&self, chat: &ChatId) -> QueuedLock {
        enqueue(chat_lock(&self.admissions, chat))
    }

    /// Interpret local commands and reserve a turn against the same open session.
    pub(super) async fn prepare(&self, message: &IncomingMessage) -> MessageWork {
        let (text, images, is_text) = match &message.content {
            MessageContent::Text(text) => (text.as_str(), Vec::new(), true),
            MessageContent::Image { caption, .. } => {
                let Some(bytes) = &message.media else {
                    return MessageWork::Reply(
                        "I couldn't download the image. Please send it again.".into(),
                    );
                };
                (
                    caption.as_deref().unwrap_or_default(),
                    vec![bytes.clone()],
                    false,
                )
            }
            _ => {
                return MessageWork::Reply(
                    "I can only handle text and image messages on WhatsApp right now.".into(),
                );
            }
        };
        let text = text.trim();
        let has_attachment = !images.is_empty();
        if text.is_empty() && !has_attachment {
            return MessageWork::Reply("Send a message or `/help` to see the commands.".into());
        }

        let key = message.chat.storage_key();
        let own_chat = message.from_me;
        let control = self.control_for(&key).await;
        let mut state = control.lock().await;
        let mut skill_prompt = None;
        if let Some(command) = message.text().and_then(commands::parse) {
            match command.action() {
                commands::Action::Skill(name) => match state.resolve_skill_prompt(&name) {
                    Ok(prompt) => skill_prompt = Some(prompt),
                    Err(message) => return MessageWork::Reply(message),
                },
                commands::Action::Humanize(_) if own_chat => {
                    return MessageWork::Reply(
                        "Simulated typing only applies to other chats.".to_string(),
                    );
                }
                _ => return MessageWork::Reply(state.handle_command(command).await),
            }
        }

        let normalized = normalize_address(text);
        let text = normalized.as_ref();
        let explicit = if skill_prompt.is_none() {
            match addressed_session(&state, text, has_attachment) {
                Ok(address) => address,
                Err(message) => return MessageWork::Reply(message),
            }
        } else {
            None
        };
        let (id, route) = if let Some((id, route)) = explicit {
            (id.to_owned(), route)
        } else {
            let id = state.active_id();
            let route = if let Some(prompt) = skill_prompt {
                Route::Main { body: prompt }
            } else if is_text
                && state.mode() == crate::harness::Mode::Command
                && !text.starts_with('@')
                && !text.starts_with("/@")
            {
                Route::Shell(text.to_string())
            } else if is_text
                && let Some((name, args)) = commands::split_slash(text)
                && let Some(route) = state.external_slash_route(id, &name, &args)
            {
                route
            } else {
                let route = selection::route(
                    text,
                    state.roster_for(id),
                    state.installed(),
                    has_attachment,
                );
                if let Route::Passthrough(_) = route
                    && let Some(address) = text.split_whitespace().next()
                    && let Some(name) = address.strip_prefix('@')
                    && (valid_session_name(name) || selection::parse_agent_token(name).is_some())
                {
                    return MessageWork::Reply(format!(
                        "Unknown agent or session: {address}. To send this mention as plain text, start your message with:\n/{address}"
                    ));
                }
                state.map_external_route(id, route)
            };
            if let Route::Hint(message) = route {
                return MessageWork::Reply(message);
            }
            (state.ensure_active_id().to_owned(), route)
        };
        let session = self.session_for(key, id, Arc::clone(&control));
        let work = session.prepare(&mut state, route, own_chat, images);
        match work {
            Ok(work) => MessageWork::Turn(session, Box::new(work)),
            Err(reply) => MessageWork::Reply(reply),
        }
    }

    /// Serialize individual sends per chat. Presence and agent execution do
    /// not take the delivery lock.
    pub(super) async fn deliver(
        &self,
        link: &WhatsApp,
        chat: &ChatId,
        original: Option<&IncomingMessage>,
        reply: String,
    ) {
        let lock = chat_lock(&self.deliveries, chat);
        let _guard = lock.lock().await;
        delivery::send(link, chat, original, reply).await;
    }

    pub(super) async fn deliver_replies(
        &self,
        link: &WhatsApp,
        original: &IncomingMessage,
        replies: mpsc::Receiver<String>,
        show_typing: bool,
    ) {
        let chat = &original.chat;
        relay_replies(
            replies,
            |reply| self.deliver(link, chat, Some(original), reply),
            show_typing.then(|| delivery::show_typing(link, chat)),
        )
        .await;
    }

    /// The control state for `chat_key`, loading it on first use.
    async fn control_for(&self, chat_key: &str) -> Arc<AsyncMutex<ChatControl>> {
        if let Some(control) = self
            .controls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(chat_key)
        {
            return Arc::clone(control);
        }

        // Load outside the lock: the store read is async, and holding a
        // `std::sync::Mutex` across an await blocks the whole runtime.
        let loaded = Arc::new(AsyncMutex::new(
            ChatControl::load(
                self.store.clone(),
                chat_key.to_string(),
                self.config.agent.initial_mode,
                self.config.humanize_default,
                self.config.agent.skills_config.clone(),
                self.config.agent.cwd.clone(),
            )
            .await,
        ));
        let mut controls = self
            .controls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Another message for the same chat may have loaded it first; the
        // first control wins so both paths share one roster and mode.
        Arc::clone(controls.entry(chat_key.to_string()).or_insert(loaded))
    }

    fn session_for(
        &self,
        chat_key: String,
        id: String,
        control: Arc<AsyncMutex<ChatControl>>,
    ) -> Arc<ChatSession> {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        Arc::clone(
            sessions
                .entry((chat_key, id))
                .or_insert_with_key(|(chat_key, id)| {
                    Arc::new(ChatSession::new(
                        Arc::clone(&self.config),
                        chat_key.clone(),
                        id.clone(),
                        control,
                        Arc::clone(&self.execution_slots),
                    ))
                }),
        )
    }
}

async fn relay_replies<F: Future<Output = ()>>(
    mut replies: mpsc::Receiver<String>,
    mut deliver: impl FnMut(String) -> F,
    typing: Option<impl Future<Output = ()>>,
) {
    let send = async {
        while let Some(reply) = replies.recv().await {
            deliver(reply).await;
        }
    };
    if let Some(typing) = typing {
        tokio::select! {
            biased;
            () = send => {},
            () = typing => unreachable!("typing refresh only ends when dropped"),
        }
    } else {
        send.await;
    }
}

/// Explicit session addresses use their own roster and never change the active session.
fn addressed_session<'a>(
    control: &'a ChatControl,
    text: &str,
    has_attachment: bool,
) -> Result<Option<(&'a str, Route)>, String> {
    let (token, body) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let Some(address) = strip_inline_code(token).strip_prefix('@') else {
        return Ok(None);
    };
    let (reference, agent) = match address.split_once(':') {
        Some((reference, agent)) => (reference, Some(agent)),
        None => (address, None),
    };
    let reference = strip_inline_code(reference);
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|ch| ch.is_ascii_digit());
    let looks_like_id = match reference.split_once('-') {
        Some((base, suffix)) => numeric(base) && numeric(suffix),
        None => numeric(reference),
    };
    let Some(id) = control.resolve_session(reference) else {
        // Explicit IDs must never fall back to the active session. Ordinary
        // unknown @names still go through the agent router.
        if looks_like_id || (agent.is_some() && valid_session_name(reference)) {
            return Err(ChatControl::no_session(reference));
        }
        return Ok(None);
    };
    let route = if body.trim().is_empty() && !has_attachment {
        Route::Hint(format!("Send a message after `@{address}`."))
    } else if let Some(agent) = agent {
        let route = selection::route(
            &format!("@{agent} {body}"),
            control.roster_for(Some(id)),
            control.installed(),
            has_attachment,
        );
        match route {
            Route::Passthrough(_) => Route::Hint(format!(
                "`{agent}` is not a linked agent in session {id}. Open it and use /agent ls to check its agents."
            )),
            other => control.map_external_route(Some(id), other),
        }
    } else {
        Route::Main {
            body: body.to_string(),
        }
    };
    Ok(Some((id, route)))
}

fn normalize_address(text: &str) -> Cow<'_, str> {
    let (token, rest) = text.split_at(text.find(char::is_whitespace).unwrap_or(text.len()));
    let Some(address) = strip_inline_code(token).strip_prefix('@') else {
        return Cow::Borrowed(text);
    };
    let address = strip_inline_code(address);
    if token.strip_prefix('@') == Some(address) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(format!("@{address}{rest}"))
}

fn strip_inline_code(text: &str) -> &str {
    text.strip_prefix('`')
        .and_then(|text| text.strip_suffix('`'))
        .unwrap_or(text)
}

fn chat_lock(
    locks: &Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    chat: &ChatId,
) -> Arc<AsyncMutex<()>> {
    Arc::clone(
        locks
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entry(chat.storage_key())
            .or_default(),
    )
}

/// Local commands have admission slots reserved separately from agent turns.
pub(super) fn is_control_message(message: &IncomingMessage) -> bool {
    message
        .text()
        .and_then(commands::parse)
        .is_some_and(|command| !matches!(command.action(), commands::Action::Skill(_)))
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::setup::Setup;
    use morpheus_whatsapp::{ChatId, MessageContent, Sender};

    fn message(chat: &str, content: MessageContent) -> IncomingMessage {
        let chat_id = ChatId::parse(chat).expect("chat id");
        IncomingMessage {
            id: "MSG1".to_string(),
            chat_kind: chat_id.kind(),
            chat: chat_id,
            sender: Sender {
                id: ChatId::parse(chat).expect("sender id"),
                name: None,
            },
            sender_alt: None,
            from_me: false,
            timestamp: Utc::now(),
            content,
            media: None,
        }
    }

    const DIRECT: &str = "5511912345678@s.whatsapp.net";

    async fn immediate(agent: &WhatsAppAgent, message: &IncomingMessage) -> String {
        let MessageWork::Reply(reply) = agent.prepare(message).await else {
            panic!("expected a local reply");
        };
        reply
    }

    #[tokio::test]
    async fn commands_are_answered_before_a_runtime_exists() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = RuntimeConfig::from_setup(&Setup::default(), "/tmp/project");
        let agent = WhatsAppAgent::with_store(config, ChatStore::at(dir.path()));

        let help = immediate(
            &agent,
            &message(DIRECT, MessageContent::Text("/help".into())),
        )
        .await;
        assert!(help.contains("/agent"), "{help}");
        assert!(
            agent.sessions.lock().expect("sessions").is_empty(),
            "a command must not create a turn runtime"
        );
        assert_eq!(agent.controls.lock().expect("controls").len(), 1);

        let list = immediate(
            &agent,
            &message(DIRECT, MessageContent::Text("/agent ls".into())),
        )
        .await;
        assert!(list.contains("Selected: none"), "{list}");

        let stop = immediate(
            &agent,
            &message(DIRECT, MessageContent::Text("/stop".into())),
        )
        .await;
        assert_eq!(stop, "Nothing is running.");

        let off = immediate(
            &agent,
            &message(DIRECT, MessageContent::Text("/agent off".into())),
        )
        .await;
        assert!(off.contains("External agents are off"), "{off}");
        assert!(
            agent.sessions.lock().expect("sessions").is_empty(),
            "commands must never create a turn runtime"
        );
    }

    #[tokio::test]
    async fn unknown_addresses_are_rejected_before_a_turn_starts() {
        let dir = tempfile::tempdir().unwrap();
        let config = RuntimeConfig::from_setup(&Setup::default(), "/tmp/project");
        let agent = WhatsAppAgent::with_store(config, ChatStore::at(dir.path()));

        for text in [
            "@zaluski",
            "@zaluski review this",
            "`@zaluski` review this",
            "@`zaluski` review this",
        ] {
            let reply =
                immediate(&agent, &message(DIRECT, MessageContent::Text(text.into()))).await;
            assert_eq!(
                reply,
                "Unknown agent or session: @zaluski. To send this mention as plain text, start your message with:\n/@zaluski"
            );
        }
        assert!(agent.sessions.lock().unwrap().is_empty());

        let escaped = message(DIRECT, MessageContent::Text("/@zaluski review this".into()));
        assert!(matches!(
            agent.prepare(&escaped).await,
            MessageWork::Turn(..)
        ));
    }

    #[tokio::test]
    async fn session_commands_answer_without_creating_a_runtime() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = RuntimeConfig::from_setup(&Setup::default(), "/tmp/project");
        let agent = WhatsAppAgent::with_store(config, ChatStore::at(dir.path()));

        let list = immediate(
            &agent,
            &message(DIRECT, MessageContent::Text("/sessions".into())),
        )
        .await;
        assert!(list.contains("No saved sessions"), "{list}");
        assert!(agent.sessions.lock().expect("sessions").is_empty());

        let new = immediate(
            &agent,
            &message(DIRECT, MessageContent::Text("/session new".into())),
        )
        .await;
        assert!(new.contains("New session ready"), "{new}");
        assert!(agent.sessions.lock().expect("sessions").is_empty());
    }

    #[tokio::test]
    async fn the_self_chat_cannot_turn_typing_on() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ChatStore::at(dir.path());
        let mut own = message(DIRECT, MessageContent::Text("/human on".into()));
        own.from_me = true;
        let key = own.chat.storage_key();

        let config = RuntimeConfig::from_setup(&Setup::default(), "/tmp/project");
        let agent = WhatsAppAgent::with_store(config, store.clone());
        let reply = immediate(&agent, &own).await;
        assert!(reply.contains("only applies to other chats"), "{reply}");
        assert_eq!(
            store.load(&key).await.humanize,
            None,
            "a setting that cannot apply is not stored"
        );
    }

    #[test]
    fn local_commands_and_skill_turns_use_different_slots() {
        for (text, expected) in [
            ("/stop", true),
            ("/skills", true),
            ("/skill:review", false),
            ("hello", false),
        ] {
            let incoming = message(DIRECT, MessageContent::Text(text.into()));
            assert_eq!(is_control_message(&incoming), expected, "{text}");
        }
    }

    #[tokio::test]
    async fn failed_image_download_never_runs_the_caption_as_shell() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = RuntimeConfig::from_setup(&Setup::default(), "/tmp/project");
        config.agent.initial_mode = crate::harness::Mode::Command;
        let agent = WhatsAppAgent::with_store(config, ChatStore::at(dir.path()));
        let image = message(
            DIRECT,
            MessageContent::Image {
                caption: Some("echo image".into()),
                mime_type: Some("image/jpeg".into()),
            },
        );
        let reply = immediate(&agent, &image).await;
        assert!(reply.contains("couldn't download"), "{reply}");
        assert!(agent.sessions.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn typing_continues_after_a_partial_fanout_reply() {
        let (replies, incoming) = mpsc::channel(2);
        let (delivered, mut output) = mpsc::unbounded_channel();
        let (tick, mut ticks) = mpsc::channel::<()>(1);
        let (refresh, mut refreshed) = mpsc::channel(1);
        replies.send("An agent is busy.".to_string()).await.unwrap();
        let typing = async move {
            while ticks.recv().await.is_some() {
                refresh.send(()).await.unwrap();
            }
            std::future::pending::<()>().await;
        };
        let relay = tokio::spawn(relay_replies(
            incoming,
            move |reply| {
                delivered.send(reply).unwrap();
                std::future::ready(())
            },
            Some(typing),
        ));

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            assert_eq!(output.recv().await.as_deref(), Some("An agent is busy."));
            tick.send(()).await.unwrap();
            assert_eq!(refreshed.recv().await, Some(()));

            replies
                .send("A result is ready.".to_string())
                .await
                .unwrap();
            assert_eq!(output.recv().await.as_deref(), Some("A result is ready."));
            tick.send(()).await.unwrap();
            assert_eq!(refreshed.recv().await, Some(()));

            drop(replies);
            relay.await.unwrap();
            assert_eq!(refreshed.recv().await, None);
        })
        .await
        .expect("delivery and typing should both progress until the last sender closes");
    }

    #[tokio::test]
    async fn direct_addresses_reach_an_inactive_session_by_id_and_name() {
        use crate::whatsapp::state::{StoredChat, StoredSession};

        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::at(dir.path());
        let key = ChatId::parse(DIRECT).unwrap().storage_key();
        store
            .save(
                &key,
                &StoredChat {
                    sessions: vec![
                        StoredSession {
                            id: "100".into(),
                            ..StoredSession::default()
                        },
                        StoredSession {
                            id: "200".into(),
                            name: Some("Checkout".into()),
                            roster: vec!["opencode".into()],
                            ..StoredSession::default()
                        },
                    ],
                    ..StoredChat::default()
                },
            )
            .await
            .unwrap();
        let config = RuntimeConfig::from_setup(&Setup::default(), "/tmp/project");
        let agent = WhatsAppAgent::with_store(config, store);
        let opened = immediate(
            &agent,
            &message(DIRECT, MessageContent::Text("/session -c 100".into())),
        )
        .await;
        assert!(opened.contains("is open"), "{opened}");

        {
            let control = agent.control_for(&key).await;
            let control = control.lock().await;
            for text in [
                "@200 check this",
                "@checkout check this",
                "@`200` check this",
                "`@200` check this",
            ] {
                let (id, route) = addressed_session(&control, text, false).unwrap().unwrap();
                assert_eq!(id, "200");
                assert_eq!(
                    route,
                    Route::Main {
                        body: "check this".into()
                    }
                );
            }
            let (id, route) = addressed_session(&control, "@200:OpenCode check this", false)
                .unwrap()
                .unwrap();
            assert_eq!(id, "200");
            assert!(
                matches!(route, Route::Agent { agent, body, .. } if agent == "opencode" && body == "check this")
            );
            assert!(
                addressed_session(&control, "@unknown mention", false)
                    .unwrap()
                    .is_none()
            );
            assert!(addressed_session(&control, "@missing:opencode check this", false).is_err());
            for caption in ["@checkout", "@checkout:opencode"] {
                let (_, route) = addressed_session(&control, caption, false)
                    .unwrap()
                    .unwrap();
                assert!(matches!(route, Route::Hint(_)), "{caption}: {route:?}");
            }
            let (_, route) = addressed_session(&control, "@checkout", true)
                .unwrap()
                .unwrap();
            assert_eq!(
                route,
                Route::Main {
                    body: String::new()
                }
            );
        }

        for text in [
            "@17980404442500 check this",
            "@179804044425000 check this",
            "@17980404442500-1 check this",
            "@`17980404442500` check this",
            "`@17980404442500` check this",
        ] {
            let reply =
                immediate(&agent, &message(DIRECT, MessageContent::Text(text.into()))).await;
            assert!(reply.starts_with("No saved session"), "{text}: {reply}");
            assert!(reply.contains("/sessions"), "{reply}");
        }
        assert!(agent.sessions.lock().unwrap().is_empty());

        let mut image = message(
            DIRECT,
            MessageContent::Image {
                caption: Some("@Checkout:OpenCode".into()),
                mime_type: Some("image/png".into()),
            },
        );
        image.media = Some(vec![1]);
        let work = agent.prepare(&image).await;
        assert!(matches!(work, MessageWork::Turn(..)));
        let stop = immediate(
            &agent,
            &message(DIRECT, MessageContent::Text("/stop 200".into())),
        )
        .await;
        assert!(stop.contains("Stop requested"), "{stop}");
        let (tx, mut rx) = mpsc::channel(1);
        work.execute(tx).await;
        let answer = rx.try_recv().unwrap();
        assert!(answer.starts_with("*Session Checkout* (200)"), "{answer}");
        assert!(answer.contains("Turn cancelled."), "{answer}");
        assert!(answer.contains("OpenCode"), "{answer}");
        assert_eq!(
            agent.control_for(&key).await.lock().await.active_id(),
            Some("100")
        );
    }
}
