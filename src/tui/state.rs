use std::collections::{HashMap, VecDeque};
use std::num::NonZeroUsize;

use lru::LruCache;

use crate::routes::session::right_panel::types::RightPanelState;
use crate::session::store::{SessionOpenError, SessionSummary};
use crate::types::{Session, SessionStatus};
use morpheus::harness::Mode;

const SESSION_CACHE_SIZE: usize = 10;

/// In-memory pending user messages for one session, waiting to be delivered.
///
/// - [`Self::next_request`] messages enter the NEXT REQUEST of the currently
///   running agent loop (the "next request" queue).
/// - [`Self::next_loop`] messages wait for the current loop to end and then
///   start a fresh loop (the "next agent loop" queue).
///
/// Deliberately kept out of the persisted session model - this is transient
/// UI state that lives for the app's lifetime only.
#[derive(Debug, Clone, Default)]
pub struct PendingQueues {
    /// FIFO of messages for the next request of the running loop.
    pub next_request: VecDeque<String>,
    /// FIFO of messages for the next agent loop.
    pub next_loop: VecDeque<String>,
    /// Resume waiting turns when this session is in view and the primary
    /// slot is idle. Each session keeps its own deferred start.
    pub resume_when_idle: bool,
}

impl PendingQueues {
    /// Total number of queued messages across both queues.
    pub fn queued_count(&self) -> usize {
        self.next_request.len() + self.next_loop.len()
    }

    /// Whether both queues are empty (a target with nothing waiting needs no
    /// strip and no queue service).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.next_request.is_empty() && self.next_loop.is_empty()
    }

    /// Clear all queued messages from both queues.
    pub fn clear(&mut self) {
        self.next_request.clear();
        self.next_loop.clear();
        self.resume_when_idle = false;
    }
}

pub struct AppState {
    /// Header-only session summaries (always in RAM, sidebar uses these).
    pub session_summaries: Vec<SessionSummary>,
    /// Full session cache (LRU eviction, only recently accessed sessions stored).
    pub session_cache: LruCache<String, Session>,
    /// Session pinned for the duration of its running turn. Every cache
    /// insertion promotes it so LRU eviction can never drop the loop owner
    /// mid-run (its events and the terminal save resolve by id).
    pinned_session_id: Option<String>,
    /// Pending queued messages per session id (in-memory only).
    pub pending_queues: HashMap<String, PendingQueues>,
    pub current_session_id: Option<String>,
    pub status: SessionStatus,
    pub scroll_y: i32,
    pub content_height: i32,
    /// Where morpheus itself starts: the process cwd, captured once in
    /// `App::new` and never mutated afterwards. Two things read it - the
    /// session store root (it LOCATES the session, so it must not move) and
    /// `/worktree exit` (it RESTORES this, so it must not move). Anything
    /// describing where the MAIN AGENT works reads
    /// [`Self::main_agent_cwd`] instead.
    pub working_directory: String,
    /// Current git branch (or short SHA on detached HEAD) for the session
    /// footer; `None` when the working directory is outside a repository.
    /// Refreshed by the app loop via the git branch tracker.
    pub git_branch: Option<String>,
    pub mode: Mode,
    /// Whether LSP is enabled at all (`MORPHEUS_LSP`). Distinct from how many
    /// servers are running - the footer shows "disabled" only when false.
    pub lsp_available: bool,
    /// Catalog names of the language servers currently active; rendered as
    /// colored tags in the prompt footer. Empty disables the tags.
    pub lsp_servers: Vec<String>,
    pub mcp_count: usize,
    pub mcp_errors: usize,
    pub permission_count: usize,
    /// Right panel state (TODOs, PTY sessions).
    pub right_panel: RightPanelState,
}

impl AppState {
    pub fn new() -> Self {
        Self {
            session_summaries: vec![],
            session_cache: LruCache::new(NonZeroUsize::new(SESSION_CACHE_SIZE).unwrap()),
            pinned_session_id: None,
            pending_queues: HashMap::new(),
            current_session_id: None,
            status: SessionStatus::Idle,
            scroll_y: 0,
            content_height: 0,
            working_directory: String::new(),
            git_branch: None,
            mode: Mode::Build,
            lsp_available: false,
            lsp_servers: Vec::new(),
            mcp_count: 0,
            mcp_errors: 0,
            permission_count: 0,
            right_panel: RightPanelState::new(),
        }
    }

    /// Pending queues for the current session (if one is selected).
    pub fn current_pending_queues(&self) -> Option<&PendingQueues> {
        self.current_session_id
            .as_ref()
            .and_then(|id| self.pending_queues.get(id))
    }

    /// Mutable pending queues for the current session (creating an empty
    /// entry when missing). `None` when no session is selected.
    pub fn current_pending_queues_mut(&mut self) -> Option<&mut PendingQueues> {
        let id = self.current_session_id.clone()?;
        Some(self.pending_queues.entry(id).or_default())
    }

    /// Remove a session by ID. Clears `current_session_id` if it matches.
    pub fn remove_session(&mut self, session_id: &str) {
        self.session_summaries
            .retain(|s| s.session_id != session_id);
        self.session_cache.pop(session_id);
        if self.pinned_session_id.as_deref() == Some(session_id) {
            self.pinned_session_id = None;
        }
        self.pending_queues.remove(session_id);
        if self
            .current_session_id
            .as_deref()
            .is_some_and(|id| id == session_id)
        {
            self.current_session_id = None;
        }
    }

    /// Pin a session for the duration of its running turn: cache insertions
    /// promote it first, so LRU eviction cannot drop the loop owner mid-run.
    pub fn pin_session(&mut self, session_id: &str) {
        self.session_cache.promote(session_id);
        self.pinned_session_id = Some(session_id.to_string());
    }

    /// Release the turn's cache pin (the turn ended).
    pub fn unpin_session(&mut self) {
        self.pinned_session_id = None;
    }

    /// The session pinned for the running turn, if any.
    #[must_use]
    pub fn pinned_session_id(&self) -> Option<&str> {
        self.pinned_session_id.as_deref()
    }

    /// Insert into the LRU while keeping the pinned turn owner protected:
    /// promote the pin before the insertion so the new key becomes MRU and
    /// the pinned session cannot be the evicted (least-recently-used) one.
    fn put_cached(&mut self, id: String, session: Session) {
        if let Some(pinned) = self.pinned_session_id.as_ref()
            && pinned != &id
        {
            self.session_cache.promote(pinned);
        }
        self.session_cache.put(id, session);
    }

    /// Add a full session (with its messages) and a matching summary.
    ///
    /// Every tool part is assigned a unique `tool_call_id` first (see
    /// [`Session::ensure_tool_call_ids`]) - restored/legacy sessions must not
    /// share per-tool-type expansion keys, or expanding one box would toggle
    /// every other box of the same tool.
    pub fn add_session(&mut self, mut session: Session) {
        session.ensure_tool_call_ids();
        // Live ids must never collide with a restored transcript's ids (see
        // `seed_tool_call_seq_beyond_session`).
        crate::app::events::seed_tool_call_seq_beyond_session(&session);
        let summary = SessionSummary {
            session_id: session.id.clone(),
            title: session.title.clone(),
            created_at: session.created_at,
            message_count: session.messages.len(),
            cwd: self.working_directory.clone(),
            model: session.model.clone(),
            title_generated: session.title_generated,
        };
        if morpheus::session::native_history::Source::for_session_id(&session.id).is_none() {
            self.session_summaries.push(summary);
        }
        self.pending_queues.entry(session.id.clone()).or_default();
        self.put_cached(session.id.clone(), session);
    }

    /// Add a placeholder empty session to the cache. No summary is created yet -
    /// the session only appears in the sidebar once it has been persisted (i.e.,
    /// it has valid content and has been saved to disk).
    pub fn add_empty_session(&mut self, id: String, title: String, created_at: u64) {
        self.pending_queues.entry(id.clone()).or_default();
        self.put_cached(
            id.clone(),
            Session {
                id: id.clone(),
                title,
                created_at,
                messages: vec![],
                title_generated: false,
                provider: None,
                model: None,
                reasoning: None,
                agents_panes: None,
                agents_mode_open: false,
                agents_hidden: Vec::new(),
                input_history: Vec::new(),
                ctx_ids: Default::default(),
                main_agent_worktree: None,
                execution: Default::default(),
            },
        );
    }

    /// Ensure a summary exists in `session_summaries` for the session with the
    /// given id. If it already exists, this is a no-op.
    pub fn ensure_session_summary(&mut self, session_id: &str) {
        if morpheus::session::native_history::Source::for_session_id(session_id).is_some() {
            return;
        }
        if self
            .session_summaries
            .iter()
            .any(|s| s.session_id == session_id)
        {
            return;
        }
        // Only a session with a real dialog (at least one user message and
        // one non-error assistant response - `is_valid_session`) may enter
        // the sidebar: a freshly created (empty) or errored session is not
        // persisted and must not be listed.
        if let Some(session) = self.session_cache.peek(session_id)
            && crate::session::store::is_valid_session(session)
        {
            let summary = SessionSummary {
                session_id: session.id.clone(),
                title: session.title.clone(),
                created_at: session.created_at,
                message_count: session.messages.len(),
                cwd: self.working_directory.clone(),
                model: session.model.clone(),
                title_generated: session.title_generated,
            };
            self.session_summaries.push(summary);
        }
    }

    /// Ensure a session is in the cache. If not, attempts to load from the
    /// provided store. Returns `true` if the session is available after the call.
    pub fn ensure_session_cached(
        &mut self,
        session_id: &str,
        store: &crate::session::store::SessionStore,
    ) -> bool {
        if self.session_cache.contains(session_id) {
            return true;
        }
        if let Some(mut session) = store.load_session(session_id) {
            // Same normalization as `add_session`: restored sessions must not
            // share per-tool-type expansion keys across boxes.
            session.ensure_tool_call_ids();
            // And live ids must never collide with this restored transcript's
            // ids (see `seed_tool_call_seq_beyond_session`).
            crate::app::events::seed_tool_call_seq_beyond_session(&session);
            self.put_cached(session_id.to_string(), session);
            true
        } else {
            false
        }
    }

    /// Returns the current session if one is selected and in cache.
    /// Uses `peek` to avoid mutating LRU order on reads - the current session
    /// is kept alive by `current_session_mut()` and `switch_to_session()`.
    pub fn current_session(&self) -> Option<&Session> {
        self.current_session_id
            .as_ref()
            .and_then(|id| self.session_cache.peek(id.as_str()))
    }

    /// Where the MAIN AGENT works right now: the session's `/worktree`
    /// binding when one is pinned, else [`Self::working_directory`].
    ///
    /// This is the ONE seam every display/resolution of the agent's cwd goes
    /// through, so a new consumer cannot accidentally describe the startup
    /// tree while the agent edits a checkout. Deliberately on `AppState`
    /// rather than `App`: footer rendering and the file explorer only hold
    /// `&AppState`, and they must report the same directory the agent's
    /// turns use.
    ///
    /// Not for `working_directory`'s own two readers - the session store
    /// root and `/worktree exit` both need the STARTUP cwd and must keep
    /// reading the field directly.
    #[must_use]
    pub fn main_agent_cwd(&self) -> std::path::PathBuf {
        self.current_session()
            .and_then(|session| {
                session
                    .main_agent_worktree
                    .as_ref()
                    .map(|worktree| worktree.path.clone())
                    .or_else(|| {
                        session
                            .execution
                            .native_workspace()
                            .map(std::path::Path::to_path_buf)
                    })
            })
            .unwrap_or_else(|| std::path::PathBuf::from(&self.working_directory))
    }

    /// Returns a mutable reference to the current session if one is selected
    /// and in cache.
    pub fn current_session_mut(&mut self) -> Option<&mut Session> {
        let id = self.current_session_id.clone()?;
        self.session_cache.get_mut(&id)
    }

    /// Swap the current session: save one, load another. The old session is
    /// upserted into the cache (so subsequent switches are fast).
    ///
    /// Claims and validates the target before releasing the outgoing session.
    /// An unavailable history leaves the current session selected and locked.
    pub fn switch_to_session(
        &mut self,
        session_id: String,
        store: &crate::session::store::SessionStore,
    ) -> Result<(), SessionOpenError> {
        let mut incoming = if self.session_cache.contains(&session_id) {
            store.reopen_cached_session(&session_id)?
        } else {
            Some(store.load_session_for_open(&session_id)?.0)
        };
        if let Some(session) = incoming.as_mut() {
            session.ensure_tool_call_ids();
            crate::app::events::seed_tool_call_seq_beyond_session(session);
        }
        if let Some(oid) = self.current_session_id.clone() {
            // A freshly replayed selection takes precedence over its cached copy.
            if (oid != session_id || incoming.is_none())
                && let Some(session) = self.session_cache.get(&oid)
                && crate::session::store::is_valid_session(session)
            {
                store.save_session_async(session);
                self.ensure_session_summary(&oid);
            }
            // The selected session and any background turn retain their claims.
            if oid != session_id && self.pinned_session_id.as_deref() != Some(oid.as_str()) {
                store.release_session_lock_after_writes(&oid);
            }
        }

        if let Some(session) = incoming {
            self.put_cached(session_id.clone(), session);
        }
        self.current_session_id = Some(session_id);
        Ok(())
    }

    pub fn unique_agents(&self) -> Vec<String> {
        let mut seen = Vec::new();
        if let Some(session) = self.current_session() {
            for msg in &session.messages {
                if let Some(agent) = &msg.agent
                    && !seen.contains(agent)
                {
                    seen.push(agent.clone());
                }
            }
        }
        seen
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::store::SessionStore;

    #[test]
    fn an_unavailable_history_keeps_the_previous_session_and_claim() {
        let directory = tempfile::tempdir().unwrap();
        let store = SessionStore::with_dir(directory.path().to_owned(), "test-workspace".into());
        let foreign = SessionStore::with_dir(directory.path().to_owned(), "test-workspace".into());
        let mut state = AppState::new();
        let current = open_draft(&mut state, &store, "Current draft");

        assert_eq!(
            state.switch_to_session("absent".into(), &store),
            Err(SessionOpenError::Unavailable)
        );
        assert_eq!(state.current_session_id.as_deref(), Some(current.as_str()));
        assert!(!foreign.try_lock_session(&current));
        assert!(foreign.try_lock_session("absent"));
    }

    fn open_draft(state: &mut AppState, store: &SessionStore, title: &str) -> String {
        let (id, created_at) = store.claim_fresh_session_id().unwrap();
        state.add_empty_session(id.clone(), title.into(), created_at);
        state.switch_to_session(id.clone(), store).unwrap();
        id
    }

    #[test]
    fn cached_history_is_replayed_after_handoff_and_cannot_resurrect() {
        let directory = tempfile::tempdir().unwrap();
        let store = SessionStore::with_dir(directory.path().to_owned(), "test-workspace".into());
        let foreign = SessionStore::with_dir(directory.path().to_owned(), "test-workspace".into());
        let mut state = AppState::new();
        let saved = open_draft(&mut state, &store, "Original");
        store.save_session(state.current_session().unwrap());
        let draft = open_draft(&mut state, &store, "Another draft");
        SessionStore::writer_barrier().blocking_recv().unwrap();

        assert!(foreign.try_lock_session(&saved));
        let mut changed = foreign.load_session(&saved).unwrap();
        changed.title = "Updated by the other editor".into();
        foreign.save_session(&changed);
        foreign.release_session_lock(&saved);

        state.switch_to_session(saved.clone(), &store).unwrap();
        assert_eq!(state.current_session().unwrap().title, changed.title);
        SessionStore::writer_barrier().blocking_recv().unwrap();
        std::fs::write(
            directory.path().join("session-broken.jsonl"),
            "invalid JSON",
        )
        .unwrap();
        state.switch_to_session(draft.clone(), &store).unwrap();
        assert_eq!(state.current_session().unwrap().title, "Another draft");
        SessionStore::writer_barrier().blocking_recv().unwrap();

        assert!(foreign.try_lock_session(&saved));
        std::fs::remove_file(directory.path().join(format!("session-{saved}.jsonl"))).unwrap();
        foreign.release_session_lock(&saved);

        assert_eq!(
            state.switch_to_session(saved.clone(), &store),
            Err(SessionOpenError::Unavailable)
        );
        assert_eq!(state.current_session_id.as_deref(), Some(draft.as_str()));
        assert!(!foreign.try_lock_session(&draft));
        assert!(foreign.try_lock_session(&saved));
        assert!(!foreign.has_session(&saved));
    }

    #[test]
    fn ensure_session_summary_skips_empty_sessions() {
        let directory = tempfile::tempdir().unwrap();
        let store = SessionStore::with_dir(directory.path().to_owned(), "test-workspace".into());
        let mut state = AppState::new();
        let (id, created_at) = store.claim_fresh_session_id().unwrap();
        state.add_empty_session(id.clone(), "Draft".into(), created_at);
        state.ensure_session_summary(&id);
        assert!(state.session_summaries.is_empty());
    }
}
