//! Durable per-chat state for the WhatsApp interface.
//!
//! Each chat gets one small JSON file under
//! `{data_dir}/whatsapp/chats/<hash>.json`, keyed by the chat's canonical id.
//! The file holds the chat's saved sessions (agents, ACP session ids, working
//! directories and the main agent's model-facing context) plus chat-level
//! settings (`/human`, confidence). Opening a session is always explicit.
//!
//! Version 1 stored a single implicit session at the top level; it is read as
//! one saved session so existing chats are not lost when they are listed.
//!
//! Writes are atomic: the JSON is written to a sibling temporary file, synced,
//! then renamed over the destination, so a crash leaves either the previous
//! file or the new one intact. Reads fail safe: a missing file is the default
//! state, while a corrupt or future-version file is logged and replaced by the
//! default rather than taking the chat (or the process) down.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::harness::ContextManagerState;
use crate::setup::data_dir_override;

/// Version of the on-disk schema. Bump it when a field changes meaning or is
/// removed. The loader migrates version 1 and ignores unsupported versions.
pub const STATE_VERSION: u32 = 2;

/// One saved chat session: its locked-in agents, ACP bindings and context.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StoredSession {
    /// Stable id shown in `/sessions` and used by `/session -c <id>`.
    pub id: String,
    /// User-assigned address within this chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Short title taken from the first message; empty until one arrives.
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    /// Canonical ids of the external agents selected with `/agent`. A name
    /// may repeat to create instances (`claude,claude` → `claude#1`,
    /// `claude#2`).
    #[serde(default)]
    pub roster: Vec<String>,
    /// ACP session id per instance key (`claude#1`, `claude#2`).
    #[serde(default)]
    pub acp_sessions: BTreeMap<String, String>,
    /// Per-instance working-directory overrides (`/cwd`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cwds: BTreeMap<String, PathBuf>,
    /// The main agent's model-facing context for this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextManagerState>,
}

/// Everything persisted for one chat.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredChat {
    /// Schema version written by the producer.
    #[serde(default = "state_version")]
    pub version: u32,
    /// Saved sessions. The chat's currently open session is chosen in memory
    /// and is never restored automatically on startup.
    #[serde(default)]
    pub sessions: Vec<StoredSession>,
    /// The chat's own simulated-typing choice (`/human`), or `None` when it
    /// has never chosen - the `whatsapp.humanize` default from `setup.json`
    /// applies until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub humanize: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "crate::agent_profiles::ConfidencePreferences::is_empty"
    )]
    pub confidence: crate::agent_profiles::ConfidencePreferences,
}

impl Default for StoredChat {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            sessions: Vec::new(),
            humanize: None,
            confidence: Default::default(),
        }
    }
}

fn state_version() -> u32 {
    STATE_VERSION
}

/// Version 1 stored one implicit session at the top level.
#[derive(Deserialize)]
struct StoredChatV1 {
    #[serde(default)]
    roster: Vec<String>,
    #[serde(default)]
    sessions: BTreeMap<String, String>,
    #[serde(default)]
    cwds: BTreeMap<String, PathBuf>,
    #[serde(default)]
    context: Option<ContextManagerState>,
    #[serde(default)]
    humanize: Option<bool>,
    #[serde(default)]
    confidence: crate::agent_profiles::ConfidencePreferences,
}

impl StoredChatV1 {
    /// Convert the old single-session state into one saved session.
    fn into_state(self, id: String) -> StoredChat {
        let timestamp = id.parse::<u64>().unwrap_or(0);
        StoredChat {
            version: STATE_VERSION,
            sessions: vec![StoredSession {
                id,
                name: None,
                title: "Previous conversation".to_string(),
                created_at: timestamp,
                updated_at: timestamp,
                roster: self.roster,
                acp_sessions: self.sessions,
                cwds: self.cwds,
                context: self.context,
            }],
            humanize: self.humanize,
            confidence: self.confidence,
        }
    }
}

/// The per-chat state directory.
#[derive(Clone, Debug)]
pub struct ChatStore {
    dir: PathBuf,
    #[cfg(test)]
    save_allowed: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl ChatStore {
    /// The real store: `{data_dir}/whatsapp/chats`.
    #[must_use]
    pub fn new() -> Self {
        Self::at(data_dir_override().join("whatsapp").join("chats"))
    }

    /// A store rooted at `dir` (tests, or an explicit data directory).
    #[must_use]
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            #[cfg(test)]
            save_allowed: None,
        }
    }

    #[cfg(test)]
    pub(super) fn allow_only_one_save(&mut self) {
        self.save_allowed = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            true,
        )));
    }

    /// The file backing `chat_key`.
    ///
    /// The chat id is hashed so a JID (`…@s.whatsapp.net`, `…@g.us`) never
    /// maps to a path separator, a device suffix or a case-insensitive
    /// collision; the hash is a stable 64-bit FNV-1a value.
    #[must_use]
    pub fn path(&self, chat_key: &str) -> PathBuf {
        self.dir.join(format!("{:016x}.json", fnv1a(chat_key)))
    }

    /// Load one chat, falling back to the default on any problem.
    pub async fn load(&self, chat_key: &str) -> StoredChat {
        let path = self.path(chat_key);
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return StoredChat::default();
            }
            Err(error) => {
                log::warn!(
                    "morpheus whatsapp: could not read state at {}: {error}; using defaults",
                    path.display()
                );
                return StoredChat::default();
            }
        };
        let value = match serde_json::from_slice::<serde_json::Value>(&bytes) {
            Ok(value) => value,
            Err(error) => {
                log::warn!(
                    "morpheus whatsapp: state at {} is corrupt ({error}); using defaults",
                    path.display()
                );
                return StoredChat::default();
            }
        };
        let version = match value.get("version") {
            None if value.is_object() => Some(1),
            field => field.and_then(serde_json::Value::as_u64),
        };
        match version {
            Some(version) if version == u64::from(STATE_VERSION) => {
                match serde_json::from_value::<StoredChat>(value) {
                    Ok(state) => state,
                    Err(error) => {
                        log::warn!(
                            "morpheus whatsapp: state at {} is corrupt ({error}); using defaults",
                            path.display()
                        );
                        StoredChat::default()
                    }
                }
            }
            Some(1) => match serde_json::from_value::<StoredChatV1>(value) {
                Ok(legacy) => {
                    let id = tokio::fs::metadata(&path)
                        .await
                        .ok()
                        .and_then(|meta| meta.modified().ok())
                        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or_else(
                            || "previous".to_string(),
                            |elapsed| elapsed.as_millis().to_string(),
                        );
                    legacy.into_state(id)
                }
                Err(error) => {
                    log::warn!(
                        "morpheus whatsapp: state at {} is corrupt ({error}); using defaults",
                        path.display()
                    );
                    StoredChat::default()
                }
            },
            other => {
                log::warn!(
                    "morpheus whatsapp: state at {} has version {:?} (expected {STATE_VERSION}); using defaults",
                    path.display(),
                    other
                );
                StoredChat::default()
            }
        }
    }

    /// Persist one chat atomically.
    ///
    /// # Errors
    ///
    /// Returns the I/O or serialization error so the caller can keep the
    /// in-memory state unchanged when the write does not land.
    pub async fn save(&self, chat_key: &str, state: &StoredChat) -> Result<(), String> {
        #[cfg(test)]
        if let Some(allowed) = &self.save_allowed
            && !allowed.swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            return Err("injected save failure".to_string());
        }
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(|error| format!("could not create {}: {error}", self.dir.display()))?;
        let path = self.path(chat_key);
        let temp = path.with_extension("json.tmp");
        let json = serde_json::to_vec_pretty(state)
            .map_err(|error| format!("could not encode chat state: {error}"))?;

        {
            use tokio::io::AsyncWriteExt as _;
            let mut file = tokio::fs::File::create(&temp)
                .await
                .map_err(|error| format!("could not create {}: {error}", temp.display()))?;
            file.write_all(&json)
                .await
                .map_err(|error| format!("could not write {}: {error}", temp.display()))?;
            file.sync_all()
                .await
                .map_err(|error| format!("could not sync {}: {error}", temp.display()))?;
        }
        tokio::fs::rename(&temp, &path).await.map_err(|error| {
            format!(
                "could not replace {} with {}: {error}",
                path.display(),
                temp.display()
            )
        })?;
        // The rename is durable once the directory entry is synced. Not every
        // platform allows opening a directory as a file; failing here is not
        // worth failing the request, since the data file itself is synced.
        if let Ok(dir) = tokio::fs::File::open(&self.dir).await {
            let _ = dir.sync_all().await;
        }
        Ok(())
    }

    /// The directory backing this store (tests assert on it).
    #[cfg(test)]
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }
}

/// Stable 64-bit FNV-1a: deterministic across runs and platforms, unlike
/// `DefaultHasher`, whose output is not a stable contract.
fn fnv1a(text: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_missing_chat_is_the_default_state() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ChatStore::at(dir.path());
        let state = store.load("5511912345678@s.whatsapp.net").await;
        assert_eq!(state.version, STATE_VERSION);
        assert!(state.sessions.is_empty());
    }

    #[tokio::test]
    async fn sessions_round_trip_per_chat() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ChatStore::at(dir.path());
        let state = StoredChat {
            sessions: vec![StoredSession {
                id: "100".into(),
                title: "fix the build".into(),
                roster: vec!["claude".into(), "codex".into()],
                acp_sessions: BTreeMap::from([("claude#1".to_string(), "session-1".to_string())]),
                ..StoredSession::default()
            }],
            ..StoredChat::default()
        };
        store
            .save("5511912345678@s.whatsapp.net", &state)
            .await
            .expect("save");

        let loaded = store.load("5511912345678@s.whatsapp.net").await;
        assert_eq!(loaded.sessions.len(), 1);
        assert_eq!(loaded.sessions[0].roster, state.sessions[0].roster);
        assert_eq!(loaded.sessions[0].acp_sessions["claude#1"], "session-1");

        // A different chat never sees it.
        assert!(
            store
                .load("120363012345678901@g.us")
                .await
                .sessions
                .is_empty()
        );
    }

    #[tokio::test]
    async fn humanize_choice_round_trips_and_absent_means_no_choice() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ChatStore::at(dir.path());
        let key = "5511912345678@s.whatsapp.net";

        assert_eq!(
            store.load(key).await.humanize,
            None,
            "a fresh chat has no choice"
        );

        store
            .save(
                key,
                &StoredChat {
                    humanize: Some(true),
                    ..StoredChat::default()
                },
            )
            .await
            .expect("save");
        assert_eq!(store.load(key).await.humanize, Some(true));

        // A version-2 file written without the optional chat-level field is
        // the old behavior, not an error.
        let legacy = serde_json::json!({
            "version": 2,
            "sessions": [],
        });
        tokio::fs::write(
            store.path("legacy"),
            serde_json::to_vec(&legacy).expect("json"),
        )
        .await
        .expect("write legacy state");
        assert_eq!(store.load("legacy").await.humanize, None);
    }

    #[tokio::test]
    async fn version_one_state_becomes_one_saved_session() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ChatStore::at(dir.path());
        let v1 = serde_json::json!({
            "version": 1,
            "roster": ["claude"],
            "sessions": { "claude#1": "acp-1" },
            "humanize": true,
        });
        tokio::fs::write(store.path("chat"), serde_json::to_vec(&v1).expect("json"))
            .await
            .expect("write v1 state");

        let loaded = store.load("chat").await;
        assert_eq!(loaded.version, STATE_VERSION);
        assert_eq!(loaded.sessions.len(), 1);
        assert_eq!(loaded.sessions[0].roster, ["claude"]);
        assert_eq!(loaded.sessions[0].acp_sessions["claude#1"], "acp-1");
        assert_eq!(loaded.humanize, Some(true));
    }

    #[tokio::test]
    async fn implicit_version_one_preserves_the_acp_binding() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::at(dir.path());
        tokio::fs::write(
            store.path("chat"),
            br#"{"roster":["claude"],"sessions":{"claude#1":"acp-1"}}"#,
        )
        .await
        .unwrap();
        let loaded = store.load("chat").await;
        assert_eq!(loaded.sessions.len(), 1);
        assert_eq!(loaded.sessions[0].acp_sessions["claude#1"], "acp-1");
    }

    #[tokio::test]
    async fn a_corrupt_file_degrades_to_defaults() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ChatStore::at(dir.path());
        let key = "5511912345678@s.whatsapp.net";
        tokio::fs::create_dir_all(store.dir())
            .await
            .expect("create store dir");
        tokio::fs::write(store.path(key), b"{not json")
            .await
            .expect("write corrupt state");

        let state = store.load(key).await;
        assert!(state.sessions.is_empty());
        assert_eq!(state.version, STATE_VERSION);
    }

    #[tokio::test]
    async fn an_unknown_schema_version_is_ignored() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ChatStore::at(dir.path());
        let key = "chat";
        tokio::fs::create_dir_all(store.dir())
            .await
            .expect("create store dir");
        tokio::fs::write(store.path(key), br#"{"version": 99, "roster": ["claude"]}"#)
            .await
            .expect("write future state");

        assert!(store.load(key).await.sessions.is_empty());
    }

    #[tokio::test]
    async fn the_main_context_round_trips() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ChatStore::at(dir.path());
        let context = crate::harness::ContextManagerState {
            next_id: 7,
            max_tokens: 123_456,
            ..Default::default()
        };
        let state = StoredChat {
            sessions: vec![StoredSession {
                id: "100".into(),
                context: Some(context),
                ..StoredSession::default()
            }],
            ..StoredChat::default()
        };
        store
            .save("5511912345678@s.whatsapp.net", &state)
            .await
            .expect("save");

        let loaded = store.load("5511912345678@s.whatsapp.net").await;
        let context = loaded.sessions[0]
            .context
            .clone()
            .expect("the context was persisted");
        assert_eq!(context.next_id, 7);
        assert_eq!(context.max_tokens, 123_456);
    }

    #[tokio::test]
    async fn saves_leave_no_temporary_file_behind() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ChatStore::at(dir.path());
        store
            .save("chat", &StoredChat::default())
            .await
            .expect("save");

        let mut entries = tokio::fs::read_dir(store.dir()).await.expect("read dir");
        let mut names = Vec::new();
        while let Some(entry) = entries.next_entry().await.expect("entry") {
            names.push(entry.file_name().to_string_lossy().to_string());
        }
        assert_eq!(names.len(), 1, "only the state file remains: {names:?}");
        assert!(names[0].ends_with(".json"));
    }

    #[test]
    fn chat_filenames_are_stable_and_distinct() {
        let store = ChatStore::at("/tmp/whatsapp");
        assert_eq!(
            store.path("5511912345678@s.whatsapp.net"),
            store.path("5511912345678@s.whatsapp.net")
        );
        assert_ne!(
            store.path("5511912345678@s.whatsapp.net"),
            store.path("5511912345679@s.whatsapp.net")
        );
        let name = store
            .path("120363012345678901@g.us")
            .file_name()
            .expect("file name")
            .to_string_lossy()
            .to_string();
        let stem = name.strip_suffix(".json").expect("json extension");
        assert_eq!(stem.len(), 16, "16 hex digits: {stem}");
        assert!(stem.chars().all(|c| c.is_ascii_hexdigit()), "{stem}");
    }

    #[test]
    fn fnv1a_is_the_documented_constant() {
        // FNV-1a's published offset basis and prime produce this value for an
        // empty input; a refactor of the loop must not silently change the
        // filenames of every existing chat.
        assert_eq!(fnv1a(""), 0xcbf2_9ce4_8422_2325);
    }
}
