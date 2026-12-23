//! Inbound-message routing: commands, routing and concurrent turns.
//!
//! Every chat has a shared control state and runtime. There is no FIFO turn
//! queue: each routed message starts its own task, so different agents run in
//! parallel like the TUI. Only inherently stateful targets serialize:
//!
//! - slash commands are answered immediately from the chat's control state;
//! - a main-agent turn takes the chat's main lock (one ordered context);
//! - an ACP instance takes its own instance lock (one prompt per session);
//! - delivery takes a per-chat lock, so two replies never overlap in the chat.
//!
//! Which messages are prompts at all is not decided here: `WhatsApp::is_prompt`
//! owns that rule, so this interface and the crate's `serve` cannot drift apart
//! on self chats, echoes or noise.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::Mutex as AsyncMutex;

use morpheus_whatsapp::{ChatId, IncomingMessage, MessageContent, WhatsApp};

use super::commands;
use super::config::RuntimeConfig;
use super::control::ChatControl;
use super::delivery::{self, ReplyBatch};
use super::selection::{self, Route};
use super::session::ChatSession;
use super::state::ChatStore;

/// Routes inbound messages to their per-chat session.
pub struct WhatsAppAgent {
    config: Arc<RuntimeConfig>,
    store: ChatStore,
    /// Mode, saved sessions and live ACP state per chat.
    controls: Mutex<HashMap<String, Arc<AsyncMutex<ChatControl>>>>,
    /// Per-chat runtime (turn locks); created on the first routed message.
    sessions: Mutex<HashMap<String, Arc<ChatSession>>>,
    /// Serializes outbound batches per chat so replies never interleave.
    deliveries: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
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
            deliveries: Mutex::new(HashMap::new()),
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

        // Commands are answered from the chat's control state and never start
        // a turn, so `/help` and `/agent ls` stay responsive during a long
        // turn. `/skill:<name>` is the exception: it resolves a skill into the
        // prompt and runs it as a normal main-agent turn.
        let mut skill_prompt = None;
        if let Some(command) = commands::parse(text) {
            match command.action() {
                commands::Action::Skill(name) => {
                    let control = self.control_for(&key).await;
                    let control = control.lock().await;
                    if control
                        .station_target(self.config.station.as_deref())
                        .is_some()
                    {
                        return ReplyBatch::plain(vec![
                            "Local skill shortcuts are unavailable on remote Stations.".into(),
                        ]);
                    }
                    match control.resolve_skill_prompt(&name) {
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
                    // Answered without a typing window, so `/help` and
                    // `/human` never wait.
                    let mut control = control.lock().await;
                    if control
                        .station_target(self.config.station.as_deref())
                        .is_some()
                        && match command.action() {
                            commands::Action::Agent(_)
                            | commands::Action::Cwd(_)
                            | commands::Action::Confidence(_) => true,
                            commands::Action::SetMode(mode) => !mode.is_agent(),
                            _ => false,
                        }
                    {
                        return ReplyBatch::plain(vec![
                            "This command is unavailable on remote Stations.".into(),
                        ]);
                    }
                    return ReplyBatch::plain(vec![control.handle_command(command).await]);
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

        if let Route::Hint(text) = route {
            return ReplyBatch::plain(vec![text]);
        }

        let session = self.session_for(key).await;
        session.handle_route(route, humanize, images).await
    }

    /// Send one reply batch after every other batch for the same chat has
    /// finished. Turns still run concurrently; only delivery is ordered.
    pub async fn deliver(&self, link: &WhatsApp, chat: &ChatId, batch: ReplyBatch) {
        let key = chat.storage_key();
        let lock = {
            let mut deliveries = self
                .deliveries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Arc::clone(
                deliveries
                    .entry(key)
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        let _guard = lock.lock().await;
        delivery::send(link, chat, batch).await;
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

    /// Clear in-flight turn counters after the link aborted its tasks.
    pub async fn reset_running(&self) {
        let controls: Vec<Arc<AsyncMutex<ChatControl>>> = self
            .controls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect();
        for control in controls {
            control.lock().await.reset_running();
        }
    }

    /// The shared runtime for `chat_key`, created on first routed message.
    async fn session_for(&self, chat_key: String) -> Arc<ChatSession> {
        if let Some(session) = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&chat_key)
        {
            return Arc::clone(session);
        }
        let control = self.control_for(&chat_key).await;
        let config = Arc::clone(&self.config);
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            sessions
                .entry(chat_key.clone())
                .or_insert_with(|| Arc::new(ChatSession::new(config, chat_key, control))),
        )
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
    async fn commands_are_answered_before_a_runtime_exists() {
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
            "a command must not create a turn runtime"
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
            "commands must never create a turn runtime"
        );
    }

    #[tokio::test]
    async fn session_commands_answer_without_creating_a_runtime() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = RuntimeConfig::from_setup(&Setup::default(), "/tmp/project");
        let agent = WhatsAppAgent::with_store(config, ChatStore::at(dir.path()));

        let list = agent
            .handle(&message(DIRECT, MessageContent::Text("/sessions".into())))
            .await;
        assert!(
            list.replies[0].contains("No saved sessions"),
            "{}",
            list.replies[0]
        );
        assert!(agent.sessions.lock().expect("sessions").is_empty());

        let new = agent
            .handle(&message(
                DIRECT,
                MessageContent::Text("/session new".into()),
            ))
            .await;
        assert!(
            new.replies[0].contains("New session ready"),
            "{}",
            new.replies[0]
        );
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
