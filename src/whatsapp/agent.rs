//! Inbound-message routing: one conversation → one worker.
//!
//! WhatsApp delivers messages from every chat on one event stream. A chat's
//! harness is stateful (its context, its mode), so messages from the same
//! chat must run one at a time, while different chats may run in parallel.
//! The routing layer is therefore a map of chat → worker:
//!
//! - slash commands are answered immediately from the chat's control state
//!   and never enter the queue;
//! - every other message is routed (`@name`, `@all`, no prefix → main) and
//!   sent to the chat's FIFO queue;
//! - the worker owns the harness and the live ACP instances, and processes
//!   requests in order.
//!
//! This mirrors the `serve` loop of `morpheus-whatsapp` (which also isolates
//! conversations) while keeping the session state that `serve` deliberately
//! does not own. Which messages are prompts at all is not decided here:
//! `WhatsApp::is_prompt` owns that rule, so this interface and the crate's
//! `serve` cannot drift apart on self chats, echoes or noise.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

use morpheus_whatsapp::{IncomingMessage, MessageContent};

use super::commands;
use super::config::RuntimeConfig;
use super::control::ChatControl;
use super::delivery::ReplyBatch;
use super::selection::{self, Route};
use super::session::ChatSession;
use super::state::ChatStore;

/// One routed message waiting for the chat's worker.
struct TurnRequest {
    route: Route,
    /// Pictures attached to the message, decrypted PNG/JPEG bytes. Empty for
    /// a text-only message.
    images: Vec<Vec<u8>>,
    /// `/human` at the moment the message was admitted, so a queued message
    /// keeps the setting it arrived with.
    humanize: bool,
    reply: oneshot::Sender<ReplyBatch>,
}

/// Routes inbound messages to their per-chat session.
pub struct WhatsAppAgent {
    config: Arc<RuntimeConfig>,
    store: ChatStore,
    /// Mode, roster and state per chat, shared with that chat's worker.
    controls: Mutex<HashMap<String, Arc<AsyncMutex<ChatControl>>>>,
    sessions: Mutex<HashMap<String, mpsc::UnboundedSender<TurnRequest>>>,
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
        }
    }

    /// Handle one inbound message and return every reply to send, in order.
    pub async fn handle(&self, message: &IncomingMessage) -> ReplyBatch {
        // A picture counts as a message on its own: the caption is optional.
        let images: Vec<Vec<u8>> = match (&message.content, &message.media) {
            (MessageContent::Image { .. }, Some(bytes)) => vec![bytes.clone()],
            _ => Vec::new(),
        };
        let Some(text) = reply_text(message).or((!images.is_empty()).then_some("")) else {
            return ReplyBatch::plain(vec![
                "I can only handle text and image messages on WhatsApp right now. \
                 Send the request as text or a picture."
                    .to_string(),
            ]);
        };
        let text = text.trim();
        if text.is_empty() && images.is_empty() {
            return ReplyBatch::plain(vec![
                "Send a message or `/help` to see the commands.".to_string(),
            ]);
        }

        let key = message.chat.storage_key();
        // Only the self-chat produces allowed `from_me` messages, and there is
        // nobody on the other side to show a typing state to.
        let own_chat = message.from_me;

        // Commands are control-plane traffic: they are answered from the
        // chat's control state and never enter the turn queue. That is what
        // keeps `/help` and `/agent ls` responsive during a long turn.
        // `/skill:<name>` is the exception: it resolves a skill into the
        // prompt and runs it as a normal main-agent turn.
        let mut skill_prompt = None;
        if let Some(command) = commands::parse(text) {
            match command.action() {
                commands::Action::Skill(name) => {
                    let control = self.control_for(&key).await;
                    match control.lock().await.resolve_skill_prompt(&name) {
                        Ok(prompt) => skill_prompt = Some(prompt),
                        Err(message) => return ReplyBatch::plain(vec![message]),
                    }
                }
                commands::Action::Humanize(_) if own_chat => {
                    return ReplyBatch::plain(vec![
                        "Simulated typing only applies to replies in other chats; your own chat \
                         is never paced."
                            .to_string(),
                    ]);
                }
                _ => {
                    let control = self.control_for(&key).await;
                    // Commands are control-plane traffic: they are answered
                    // without a typing window, so `/help` and `/human` never
                    // wait.
                    return ReplyBatch::plain(vec![
                        control.lock().await.handle_command(command).await
                    ]);
                }
            }
        }

        let control = self.control_for(&key).await;
        let (route, humanize) = {
            let control = control.lock().await;
            let route = if let Some(prompt) = skill_prompt {
                Route::Main { body: prompt }
            } else if control.mode() == crate::harness::Mode::Command {
                // Every message is a shell command in Command mode; routing
                // would strip an address the shell should see verbatim.
                Route::Main {
                    body: text.to_string(),
                }
            } else if let Some((name, args)) = commands::split_slash(text)
                && let Some(route) = control.external_slash_route(&name, &args)
            {
                route
            } else {
                let route = selection::route(text, control.roster(), control.installed());
                control.map_external_route(route)
            };
            (route, control.humanize() && !own_chat)
        };

        match self.enqueue(key, route, humanize, images).await {
            Some(batch) => batch,
            None => ReplyBatch::plain(vec![
                "The agent session for this chat ended; send the message again.".into(),
            ]),
        }
    }

    /// Send one route to the chat's worker; retry once against a fresh worker
    /// if the previous one died (most likely a panic).
    async fn enqueue(
        &self,
        key: String,
        route: Route,
        humanize: bool,
        images: Vec<Vec<u8>>,
    ) -> Option<ReplyBatch> {
        let tx = self.channel_for(key.clone()).await;
        let (reply_tx, reply_rx) = oneshot::channel();
        if tx
            .send(TurnRequest {
                route: route.clone(),
                images: images.clone(),
                humanize,
                reply: reply_tx,
            })
            .is_err()
        {
            if let Ok(mut sessions) = self.sessions.lock() {
                sessions.remove(&key);
            }
            let tx = self.channel_for(key).await;
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .send(TurnRequest {
                    route,
                    images,
                    humanize,
                    reply: reply_tx,
                })
                .is_err()
            {
                return None;
            }
            return reply_rx.await.ok();
        }
        reply_rx.await.ok()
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

    /// The worker queue for `chat_key`, spawning the worker on first use.
    async fn channel_for(&self, chat_key: String) -> mpsc::UnboundedSender<TurnRequest> {
        if let Some(tx) = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&chat_key)
        {
            return tx.clone();
        }

        let control = self.control_for(&chat_key).await;
        let config = Arc::clone(&self.config);

        // Spawn and insert under the same lock, so a concurrent first message
        // cannot start a second worker for the same chat.
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(tx) = sessions.get(&chat_key) {
            return tx.clone();
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let key = chat_key.clone();
        tokio::spawn(async move {
            let mut session = ChatSession::new(config, key, control);
            run_worker(&mut session, rx).await;
        });
        sessions.insert(chat_key, tx.clone());
        tx
    }
}

/// Serialize one chat's prompts through its session.
async fn run_worker(session: &mut ChatSession, mut rx: mpsc::UnboundedReceiver<TurnRequest>) {
    while let Some(request) = rx.recv().await {
        let batch = session
            .handle_route(request.route, request.humanize, request.images)
            .await;
        // The requester may have gone away (link closed); the turn's result
        // still belongs to the session context, which was already updated.
        let _ = request.reply.send(batch);
    }
}

/// The text an inbound message contributes, if any.
///
/// Media captions are treated as text: they are the user's words about the
/// attachment. An image's pixels ride `IncomingMessage::media` separately, so a
/// captioned picture reaches the agent as the caption followed by the picture.
fn reply_text(message: &IncomingMessage) -> Option<&str> {
    message.text().or_else(|| message.caption())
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

    #[test]
    fn direct_text_is_the_prompt() {
        let text = message(DIRECT, MessageContent::Text("hello".into()));
        assert_eq!(reply_text(&text), Some("hello"));
    }

    #[tokio::test]
    async fn commands_are_answered_before_a_worker_exists() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = RuntimeConfig::from_setup(&Setup::default(), "/tmp/project");
        let agent = WhatsAppAgent::with_store(config, ChatStore::at(dir.path()));

        let help = agent
            .handle(&message(DIRECT, MessageContent::Text("/help".into())))
            .await;
        assert_eq!(help.replies.len(), 1, "a command is one message");
        assert!(help.replies[0].contains("/agent"), "{}", help.replies[0]);
        assert!(!help.humanize, "commands are never typed");
        assert!(
            agent.sessions.lock().expect("sessions").is_empty(),
            "a command must not spawn a turn worker"
        );
        assert_eq!(agent.controls.lock().expect("controls").len(), 1);

        let list = agent
            .handle(&message(DIRECT, MessageContent::Text("/agent ls".into())))
            .await;
        assert!(
            list.replies[0].contains("Selected: none"),
            "{}",
            list.replies[0]
        );

        let stop = agent
            .handle(&message(DIRECT, MessageContent::Text("/stop".into())))
            .await;
        assert_eq!(stop.replies, ["Nothing is running."]);

        let off = agent
            .handle(&message(DIRECT, MessageContent::Text("/agent off".into())))
            .await;
        assert!(
            off.replies[0].contains("External agents are off"),
            "{}",
            off.replies[0]
        );
        assert!(
            agent.sessions.lock().expect("sessions").is_empty(),
            "commands must never spawn a turn worker"
        );
    }

    #[tokio::test]
    async fn humanize_is_snapshotted_when_the_message_is_admitted() {
        // A fake worker channel lets the test read the request `handle`
        // builds, including the `/human` snapshot, without a harness.
        let dir = tempfile::tempdir().expect("temp dir");
        let config = RuntimeConfig::from_setup(&Setup::default(), "/tmp/project");
        let agent = Arc::new(WhatsAppAgent::with_store(config, ChatStore::at(dir.path())));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let key = message(DIRECT, MessageContent::Text(String::new()))
            .chat
            .storage_key();
        agent.sessions.lock().expect("sessions").insert(key, tx);

        async fn admitted(
            agent: &Arc<WhatsAppAgent>,
            rx: &mut mpsc::UnboundedReceiver<TurnRequest>,
        ) -> bool {
            let turn = {
                let agent = Arc::clone(agent);
                tokio::spawn(async move {
                    agent
                        .handle(&message(DIRECT, MessageContent::Text("hello".into())))
                        .await
                })
            };
            let request = rx.recv().await.expect("the message reached the worker");
            let humanize = request.humanize;
            request
                .reply
                .send(ReplyBatch::plain(vec!["ok".into()]))
                .expect("reply");
            let batch = turn.await.expect("join");
            assert_eq!(batch.replies, ["ok"]);
            humanize
        }

        assert!(!admitted(&agent, &mut rx).await, "the default is off");

        agent
            .handle(&message(DIRECT, MessageContent::Text("/human on".into())))
            .await;
        assert!(
            admitted(&agent, &mut rx).await,
            "the next message sees the new setting"
        );

        agent
            .handle(&message(DIRECT, MessageContent::Text("/human off".into())))
            .await;
        assert!(
            !admitted(&agent, &mut rx).await,
            "/human off takes effect for the next message"
        );
    }

    #[tokio::test]
    async fn the_self_chat_is_never_humanized() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ChatStore::at(dir.path());
        let mut own = message(DIRECT, MessageContent::Text("hello".into()));
        own.from_me = true;
        let key = own.chat.storage_key();
        store
            .save(
                &key,
                &super::super::state::StoredChat {
                    humanize: Some(true),
                    ..Default::default()
                },
            )
            .await
            .expect("seed the chat's choice");

        let config = RuntimeConfig::from_setup(&Setup::default(), "/tmp/project");
        let agent = Arc::new(WhatsAppAgent::with_store(config, store));
        let (tx, mut rx) = mpsc::unbounded_channel();
        agent.sessions.lock().expect("sessions").insert(key, tx);

        let turn = {
            let agent = Arc::clone(&agent);
            tokio::spawn(async move { agent.handle(&own).await })
        };
        let request = rx.recv().await.expect("the message reached the worker");
        assert!(!request.humanize, "a note to self is never paced");
        request
            .reply
            .send(ReplyBatch::plain(vec!["ok".into()]))
            .expect("reply");
        assert_eq!(turn.await.expect("join").replies, ["ok"]);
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
        let batch = agent.handle(&own).await;
        assert!(
            batch.replies[0].contains("never paced"),
            "{}",
            batch.replies[0]
        );
        assert_eq!(
            store.load(&key).await.humanize,
            None,
            "a setting that cannot apply is not stored"
        );
    }

    #[tokio::test]
    async fn an_image_message_reaches_the_worker_with_its_bytes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = RuntimeConfig::from_setup(&Setup::default(), "/tmp/project");
        let agent = Arc::new(WhatsAppAgent::with_store(config, ChatStore::at(dir.path())));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let key = message(DIRECT, MessageContent::Text(String::new()))
            .chat
            .storage_key();
        agent.sessions.lock().expect("sessions").insert(key, tx);

        let mut image = message(
            DIRECT,
            MessageContent::Image {
                caption: None,
                mime_type: Some("image/png".into()),
            },
        );
        image.media = Some(vec![0x89, b'P', b'N', b'G']);
        let turn = {
            let agent = Arc::clone(&agent);
            tokio::spawn(async move { agent.handle(&image).await })
        };

        let request = rx.recv().await.expect("the message reached the worker");
        assert_eq!(request.images, [vec![0x89, b'P', b'N', b'G']]);
        assert!(
            matches!(request.route, Route::Main { .. }),
            "an uncaptioned picture is a main-agent prompt"
        );
        request
            .reply
            .send(ReplyBatch::plain(vec!["ok".into()]))
            .expect("reply");
        assert_eq!(turn.await.expect("join").replies, ["ok"]);
    }

    #[test]
    fn media_captions_are_treated_as_text() {
        let image = message(
            DIRECT,
            MessageContent::Image {
                caption: Some("/help".into()),
                mime_type: Some("image/jpeg".into()),
            },
        );
        assert_eq!(reply_text(&image), Some("/help"));

        let uncaptioned = message(
            DIRECT,
            MessageContent::Image {
                caption: None,
                mime_type: None,
            },
        );
        assert_eq!(reply_text(&uncaptioned), None);
    }
}
