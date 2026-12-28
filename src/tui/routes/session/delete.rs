//! Session deletion lifecycle.
//!
//! Deleting a session used to leave its agent loop running: the harness
//! thread kept streaming events for a session that no longer existed, the
//! Working status and spinner never cleared, and the loop's resources
//! (queue channels, per-turn MCP connections) were never torn down.
//!
//! The fix lives here: [`App::delete_session`] is the single deletion
//! entry point shared by every Confirm-dialog resolution path (keyboard,
//! mouse, and the dialog module). When the deleted session owns the
//! running loop, it raises the shared stop signal - the SAME mechanism the
//! ESC stop uses (`stop_signal.store(true)`), which the harness checks at
//! every checkpoint of `run_agent_loop`. The harness then winds the loop
//! down, emits its terminal `Stopped` event (resetting status/spinner and
//! running the normal loop-end cleanup), and shuts down the per-turn MCP
//! connections via `drain_mcp`. The loop-owned queue plumbing is dropped
//! here so nothing can be injected into a loop that is on its way out.
//!
//! Deletions never touch loops belonging to other sessions: the stop
//! decision ([`deletion_stops_running_loop`]) requires BOTH that the
//! deleted session is the recorded loop owner AND that a loop is actually
//! running (`Working`/`Retry` status). Without a running loop the deletion
//! is a pure state + store removal, exactly as before.

use std::sync::atomic::Ordering;

use crate::app::App;
use crate::types::SessionStatus;
use crate::ui::toast::{ToastOptions, ToastVariant};

/// Decide whether deleting `session_id` must stop a running agent loop.
///
/// The stop fires only when the deleted session owns the live loop: it is
/// the recorded loop owner (`active_loop_session_id`) and the app is
/// actually inside a run (`loop_running`). Only `Working` counts as
/// running - `Retry` is terminal (the `Error` handler already ran
/// `handle_loop_end` and the harness thread exited), so raising the stop
/// signal for it would stop a dead loop. Any other combination - no running
/// loop, or a loop owned by a different session - deletes without touching
/// the shared stop signal.
pub fn deletion_stops_running_loop(
    active_loop_session_id: Option<&str>,
    session_id: &str,
    loop_running: bool,
) -> bool {
    loop_running && active_loop_session_id == Some(session_id)
}

/// Save target for a terminated loop event (`Stopped`/`Done`).
///
/// Returns the owning session id when it still exists in `session_cache`,
/// otherwise `None` (owner deleted while the harness wound down - the
/// caller must skip the save AND the toast, never fall back to the
/// currently viewed session).
pub fn terminated_loop_save_target(
    active_loop_session_id: Option<&str>,
    session_cache_contains: impl Fn(&str) -> bool,
) -> Option<String> {
    let owner = active_loop_session_id?;
    if session_cache_contains(owner) {
        Some(owner.to_string())
    } else {
        None
    }
}

impl App {
    /// Delete a session, stopping and cleaning up its agent loop when one
    /// is still running for it.
    ///
    /// Shared by every Confirm-dialog resolution path (keyboard, mouse and
    /// the dialog module) so the deletion semantics cannot drift between
    /// them. The loop is stopped with the shared stop signal; the harness's
    /// terminal `Stopped` event performs the remaining cleanup (status,
    /// spinner, stream reset, queue parking, MCP shutdown), so this method
    /// raises the flag, drops the loop-owned senders, and clears the owner
    /// record plus the in-flight stream marker so late harness events can
    /// detect the owner is gone instead of touching the viewed session.
    /// Returns `false` before mutating state if the session is open in
    /// another process or linked as a `/agents` pane of a live parent. The pane's
    /// context belongs to the parent, so deleting it out from under the
    /// parent would orphan the binding (the parent would resume a session
    /// that no longer exists). The linkage lives in the parent's
    /// `agents_panes`. Tombstoning a parent releases the links it owns.
    pub fn delete_session(&mut self, session_id: &str) -> bool {
        if !self.catalog_session_verified(session_id) {
            self.warn_unverified_history();
            return false;
        }
        let (linked, complete) = self.session_store.linked_agents_pane_sessions_checked();
        if !complete {
            self.toast_state.show(ToastOptions {
                title: Some("Delete".to_string()),
                message: "Session history is incomplete; could not verify /agents pane links"
                    .to_string(),
                variant: ToastVariant::Warning,
                duration_ms: 4000,
            });
            return false;
        }
        if linked.contains(session_id) {
            self.toast_state.show(ToastOptions {
                title: Some("Delete".to_string()),
                message: "Session in use by a /agents pane".to_string(),
                variant: ToastVariant::Warning,
                duration_ms: 4000,
            });
            return false;
        }
        if let Err(error) = self.session_store.claim_session(session_id) {
            self.toast_state.show(ToastOptions {
                title: Some("Delete".into()),
                message: format!("This session {error}."),
                variant: ToastVariant::Warning,
                duration_ms: 4000,
            });
            return false;
        }
        // Only a live `Working` loop can be stopped. `Retry` is the terminal
        // state left by `HarnessEvent::Error` (thread already exited via
        // `handle_loop_end(false)`), so it must not raise the stop signal.
        let loop_running = matches!(self.state.status, SessionStatus::Working);
        if deletion_stops_running_loop(
            self.active_loop_session_id.as_deref(),
            session_id,
            loop_running,
        ) {
            // Same mechanism as the ESC stop. Raising the flag is safe even
            // if the user already pressed ESC (an idempotent store).
            self.stop_signal.store(true, Ordering::Relaxed);
            // Clear the SHARED queued-input queue NOW so nothing can be
            // injected into a loop that is on its way out, and no queued
            // auto-start can fire for the deleted session between this
            // delete and the harness's `Stopped` event.
            self.queued_input.clear();
            self.next_request_in_flight = false;
            self.hovered_queue_row = None;
            // Clear the owner record (TUI-B): a dangling id would let
            // `pump_queued_messages` and `UserMessageInjected` act for a
            // dead session, and would hide the "owner gone" signal the
            // `Stopped` handler needs (TUI-A).
            self.active_loop_session_id = None;
            // Tombstone the deleted owner: its winding-down loop still emits
            // late events, and the no-owner fallback in `reply_owner()` must
            // not reroute them into the viewed session.
            self.deleted_loop_session_id = Some(session_id.to_string());
            // Snapshot/clear the in-flight stream marker (TUI-G): late
            // `Streaming`/`Question` events keyed by the old id must not
            // append to whatever session is viewed next.
            self.replies.remove(session_id);
            self.agent_spinner = None;
            if self
                .edit_requeue_hint
                .as_ref()
                .is_some_and(|hint| hint.session_id == session_id)
            {
                // The hint points into the deleted session's queues - they
                // are removed below, so the hint would be invalid.
                self.edit_requeue_hint = None;
            }
        }
        self.state.remove_session(session_id);
        // Release any local claim after the queued saves and tombstone finish.
        let deleted = self.session_store.delete_session(session_id);
        self.session_store.release_session_lock(session_id);
        if deleted {
            self.mark_catalog_session_deleted(session_id);
        }
        true
    }

    /// Delete every session of the current working directory.
    ///
    /// The store is cwd-scoped by construction - its sessions dir is
    /// `{data_dir}/sessions/{cwd_hash}` - so "all sessions" here means all
    /// sessions of the directory the CLI is running in, never other
    /// directories'. Each session goes through the same [`App::delete_session`]
    /// path as a single deletion, so loop-owner teardown, state removal and
    /// the store tombstone cannot drift from the single-delete semantics.
    /// The ids are cloned first: `delete_session` mutates
    /// `state.session_summaries` while we iterate it.
    ///
    /// The pane gate cannot refuse anything here: "all" includes the
    /// parents, and deleting a parent frees its panes. A pane whose parent
    /// is deleted LATER in the iteration is simply retried after the first
    /// pass - by then every linkage is gone.
    pub fn delete_all_sessions(&mut self) {
        if !self.local_catalog_complete() {
            return;
        }
        let ids: Vec<String> = self
            .state
            .session_summaries
            .iter()
            .map(|s| s.session_id.clone())
            .collect();
        self.delete_catalog_sessions(ids);
    }

    /// Apply the catalog selection that was visible when confirmation opened.
    pub(crate) fn delete_catalog_sessions(&mut self, ids: Vec<String>) {
        let mut deferred = Vec::new();
        for id in &ids {
            if !self.delete_session(id) {
                deferred.push(id.clone());
            }
        }
        for id in deferred {
            self.delete_session(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::{App, deletion_stops_running_loop};
    use crate::types::SessionStatus;

    fn app_with_running_loop_on(id: &str) -> (App, tempfile::TempDir) {
        let mut app = App::new("/tmp".to_string());
        let directory = tempfile::tempdir().unwrap();
        app.session_store = crate::session::store::SessionStore::with_dir(
            directory.path().to_owned(),
            "test".into(),
        );
        app.state.add_empty_session(id.to_string(), "t".into(), 0);
        app.state.current_session_id = Some(id.to_string());
        app.state.status = SessionStatus::Working;
        app.active_loop_session_id = Some(id.to_string());
        app.stop_signal.store(false, Ordering::Relaxed);
        app.queued_input.push("pending".to_string());
        app.next_request_in_flight = true;
        (app, directory)
    }

    /// Deleting a session whose agent loop is running must stop that loop:
    /// the shared stop signal is raised (the harness reacts by winding the
    /// loop down and emitting `Stopped`) and the loop-owned plumbing is
    /// dropped so nothing can be injected into the dying loop.
    #[tokio::test]
    async fn deleting_the_loop_owner_session_stops_its_running_loop() {
        let (mut app, _directory) = app_with_running_loop_on("loop-owner");
        app.delete_session("loop-owner");

        assert!(
            app.stop_signal.load(Ordering::Relaxed),
            "the running loop must be stopped when its session is deleted"
        );
        assert!(
            app.queued_input.is_empty(),
            "the loop's queued-input queue must be cleared"
        );
        assert!(
            !app.next_request_in_flight,
            "no in-flight queued message may outlive the loop"
        );
        // The session itself is fully removed.
        assert!(app.state.current_session_id.is_none());
        assert!(
            !app.state
                .session_summaries
                .iter()
                .any(|s| s.session_id == "loop-owner"),
            "the deleted session must vanish from the sidebar summaries"
        );
        assert!(
            !app.state.pending_queues.contains_key("loop-owner"),
            "the deleted session's pending queues must be removed"
        );
    }

    /// Deleting a session without a running loop is a pure state + store
    /// removal: the stop signal and the loop plumbing stay untouched (the
    /// flag is reset by `start_agent_loop`, and a `false` here may not
    /// pre-emptively stop a loop the user is about to start).
    #[tokio::test]
    async fn deleting_a_session_without_a_running_loop_keeps_working_normally() {
        let mut app = App::new("/tmp".to_string());
        app.state
            .add_empty_session("idle-one".into(), "t".into(), 0);
        app.state.current_session_id = Some("idle-one".into());
        app.state.status = SessionStatus::Idle;
        app.stop_signal.store(false, Ordering::Relaxed);

        app.delete_session("idle-one");

        assert!(
            !app.stop_signal.load(Ordering::Relaxed),
            "deleting an idle session must not raise the stop signal"
        );
        assert!(app.state.current_session_id.is_none());
    }

    /// A loop belonging to ANOTHER session must survive an unrelated
    /// deletion: neither the stop signal nor the loop-owner record may be
    /// touched.
    #[tokio::test]
    async fn deleting_an_unrelated_session_never_touches_another_sessions_loop() {
        let (mut app, _directory) = app_with_running_loop_on("loop-owner");
        app.state
            .add_empty_session("bystander".into(), "t".into(), 0);

        app.delete_session("bystander");

        assert!(
            !app.stop_signal.load(Ordering::Relaxed),
            "another session's running loop must not be stopped"
        );
        assert!(
            !app.queued_input.is_empty(),
            "an unrelated delete must not touch the running loop's queued input"
        );
        assert_eq!(app.active_loop_session_id.as_deref(), Some("loop-owner"));
        assert!(app.state.current_session_id.is_some());
    }

    /// The stop decision itself: it fires only for the loop owner while a
    /// loop is actually running. An Error event can flip the status while
    /// a loop is still winding down, so `Retry` counts as running too.
    #[test]
    fn stop_decision_requires_owner_and_running_loop() {
        assert!(deletion_stops_running_loop(Some("s"), "s", true));
        assert!(!deletion_stops_running_loop(Some("s"), "other", true));
        assert!(!deletion_stops_running_loop(Some("s"), "s", false));
        assert!(!deletion_stops_running_loop(None, "s", true));
    }

    // ── Reproducers for Major review findings (must fail before fix) ──

    /// TUI-B: deleting the loop owner must clear `active_loop_session_id`,
    /// otherwise it dangles at the deleted id until the next start.
    #[tokio::test]
    async fn repro_b_owner_cleared_when_its_loop_is_stopped() {
        let (mut app, _directory) = app_with_running_loop_on("loop-owner");
        app.delete_session("loop-owner");
        assert_eq!(
            app.active_loop_session_id, None,
            "BUG TUI-B: active_loop_session_id dangles at deleted session"
        );
    }

    /// TUI-B (background delete): deleting background owner A while viewing
    /// B must also clear the owner record so a late `Stopped` can detect
    /// the owner is gone instead of saving A's context into B.
    #[tokio::test]
    async fn repro_a_background_delete_clears_owner_so_stopped_skips_save() {
        let (mut app, _directory) = app_with_running_loop_on("owner-a");
        app.state
            .add_empty_session("viewer-b".into(), "t".into(), 0);
        app.state.current_session_id = Some("viewer-b".to_string());
        app.delete_session("owner-a");
        assert_eq!(
            app.active_loop_session_id, None,
            "BUG TUI-A/B: owner still points at deleted session; Stopped would save into viewer-b"
        );
        assert_eq!(
            app.state.current_session_id.as_deref(),
            Some("viewer-b"),
            "viewed session must survive a background delete"
        );
    }

    /// TUI-G: stopping a loop must clear the session's reply attempt so late
    /// `Streaming` events cannot append to the wrong session.
    #[tokio::test]
    async fn repro_g_stream_msg_cleared_when_loop_stopped_by_delete() {
        let (mut app, _directory) = app_with_running_loop_on("loop-owner");
        app.replies.insert(
            "loop-owner".to_string(),
            morpheus::session::reply::ReplyAttempt::for_message("msg-1"),
        );
        app.delete_session("loop-owner");
        assert!(
            !app.replies.contains_key("loop-owner"),
            "BUG TUI-G: the reply attempt survives delete; late events can hit wrong session"
        );
    }

    // ── /agents pane linkage: a pane session is not deletable on its own ──

    fn app_with_pane_linkage(parent_id: &str, pane_id: &str) -> App {
        let mut app = App::new("/tmp".to_string());
        let mut parent = crate::types::Session {
            id: parent_id.to_string(),
            title: "host".into(),
            created_at: 0,
            messages: Vec::new(),
            title_generated: false,
            provider: None,
            model: None,
            reasoning: None,
            agents_panes: Some(vec![crate::types::AgentPaneRef::Bound {
                agent: "morpheus".into(),
                session_id: pane_id.to_string(),
                worktree: None,
            }]),
            agents_mode_open: false,
            agents_hidden: Vec::new(),
            input_history: Vec::new(),
            ctx_ids: std::collections::HashMap::new(),
            main_agent_worktree: None,
            execution: Default::default(),
        };
        let pane = crate::types::Session {
            id: pane_id.to_string(),
            title: "agents manager".into(),
            ..crate::types::Session {
                id: String::new(),
                title: String::new(),
                created_at: 0,
                messages: Vec::new(),
                title_generated: false,
                provider: None,
                model: None,
                reasoning: None,
                agents_panes: None,
                agents_mode_open: false,
                agents_hidden: Vec::new(),
                input_history: Vec::new(),
                ctx_ids: std::collections::HashMap::new(),
                main_agent_worktree: None,
                execution: Default::default(),
            }
        };
        parent.messages = Vec::new();
        app.session_store = crate::session::store::SessionStore::with_dir(
            std::env::temp_dir().join(format!("morpheus-delete-test-{parent_id}")),
            "testhash".into(),
        );
        app.session_store.save_session(&parent);
        app.session_store.save_session(&pane);
        app.state
            .add_empty_session(parent_id.to_string(), "host".into(), 0);
        app.state
            .add_empty_session(pane_id.to_string(), "agents manager".into(), 0);
        // `add_empty_session` seeds only the cache; the sidebar summaries
        // are filled from it explicitly (mirrors the real switch paths).
        app.state.ensure_session_summary(parent_id);
        app.state.ensure_session_summary(pane_id);
        app
    }

    #[tokio::test]
    async fn deleting_a_foreign_claim_keeps_the_history_and_sidebar_row() {
        use crate::session::store::SessionStore;

        let directory = tempfile::tempdir().unwrap();
        let mut app = App::new("/tmp".into());
        app.session_store = SessionStore::with_dir(directory.path().to_owned(), "test".into());
        let foreign = SessionStore::with_dir(directory.path().to_owned(), "test".into());
        let id = "owned-elsewhere";
        app.state
            .add_empty_session(id.into(), "Saved session".into(), 0);
        app.state.ensure_session_summary(id);
        app.session_store
            .save_session(app.state.session_cache.peek(id).unwrap());
        assert!(foreign.try_lock_session(id));

        assert!(!app.delete_session(id));
        assert!(app.state.session_cache.contains(id));
        assert!(
            app.state
                .session_summaries
                .iter()
                .any(|row| row.session_id == id)
        );
        assert!(foreign.has_session(id));

        foreign.release_session_lock(id);
        assert!(app.delete_session(id));
        assert!(!foreign.has_session(id));
        assert!(foreign.try_lock_session(id));
    }

    /// The core rule: a session linked as a `/agents` pane of a live parent
    /// refuses deletion - the parent's binding would resume a session that
    /// no longer exists. Nothing is removed (state or store).
    #[tokio::test]
    async fn deleting_a_linked_pane_session_is_refused() {
        let mut app = app_with_pane_linkage("8000", "8000-pane");
        assert!(
            !app.delete_session("8000-pane"),
            "a pane session of a live parent must refuse deletion"
        );
        assert!(
            app.state
                .session_summaries
                .iter()
                .any(|s| s.session_id == "8000-pane"),
            "the refused pane must stay in the sidebar"
        );
        assert!(
            app.session_store.has_session("8000-pane"),
            "the refused pane must stay in the store"
        );
        // The unrelated parent session deletes normally.
        assert!(app.delete_session("8000"));
    }

    /// Deleting the parent frees the panes: the linkage lived in the
    /// parent's `agents_panes`, so after the parent is gone the pane
    /// session deletes like any other session.
    #[tokio::test]
    async fn deleting_the_parent_frees_its_pane_session() {
        let mut app = app_with_pane_linkage("8100", "8100-pane");
        assert!(app.delete_session("8100"));
        assert!(
            app.delete_session("8100-pane"),
            "with the parent deleted, the pane session must be deletable"
        );
        assert!(!app.session_store.has_session("8100-pane"));
    }

    /// Delete-all must take the panes with the parents: a pane that comes
    /// before its parent in the summary order is refused on the first pass
    /// and retried after, so nothing pane-linked survives a delete-all.
    #[tokio::test]
    async fn delete_all_removes_linked_pane_sessions_too() {
        // Sidebar order is id-descending; "9000-pane" sorts BEFORE "9000",
        // so the first pass hits the pane while its parent is still alive.
        let mut app = app_with_pane_linkage("9000", "9000-pane");
        app.delete_all_sessions();
        assert!(
            !app.session_store.has_session("9000-pane"),
            "delete-all must free the pane via its parent"
        );
        assert!(!app.session_store.has_session("9000"));
        assert!(app.state.session_summaries.is_empty());
    }

    #[tokio::test]
    async fn confirmed_catalog_delete_uses_the_original_selection() {
        let mut app = app_with_pane_linkage("9100", "9100-pane");
        let ids = vec!["9100".to_owned()];
        app.delete_catalog_sessions(ids);
        assert!(!app.session_store.has_session("9100"));
        assert!(app.session_store.has_session("9100-pane"));
    }

    #[tokio::test]
    async fn double_delete_is_safe() {
        let (mut app, _directory) = app_with_running_loop_on("loop-owner");
        app.delete_session("loop-owner");
        // Second delete of the same (now gone) id must not panic or
        // resurrect state.
        app.delete_session("loop-owner");
        assert!(app.state.current_session_id.is_none());
        assert_eq!(app.active_loop_session_id, None);
    }

    #[tokio::test]
    async fn deleting_unrelated_session_preserves_other_sessions_hint_state() {
        let (mut app, _directory) = app_with_running_loop_on("loop-owner");
        app.state
            .add_empty_session("bystander".into(), "t".into(), 0);
        app.state
            .pending_queues
            .entry("loop-owner".into())
            .or_default()
            .resume_when_idle = true;
        app.delete_session("bystander");
        // Unrelated delete must not touch the running loop's deferred start.
        assert!(app.state.pending_queues["loop-owner"].resume_when_idle);
        assert_eq!(app.active_loop_session_id.as_deref(), Some("loop-owner"));
    }

    #[test]
    fn terminated_loop_save_target_routes_by_owner() {
        use super::terminated_loop_save_target;
        // Owner present → save owner.
        assert_eq!(
            terminated_loop_save_target(Some("a"), |id| id == "a"),
            Some("a".to_string())
        );
        // Owner deleted → skip (never fall back to viewed session).
        assert_eq!(terminated_loop_save_target(Some("a"), |_| false), None);
        // No owner tracking → caller falls back to current (handled outside).
        assert_eq!(terminated_loop_save_target(None, |_| true), None);
    }

    /// TUI-D: after `Error` the harness thread has exited (`Retry` status,
    /// spinner cleared). Deleting the session then must NOT raise the stop
    /// signal for a dead loop.
    #[tokio::test]
    async fn repro_d_retry_after_error_is_not_a_running_loop() {
        let mut app = App::new("/tmp".to_string());
        app.state.add_empty_session("err-one".into(), "t".into(), 0);
        app.state.current_session_id = Some("err-one".into());
        app.state.status = SessionStatus::Retry {
            message: "boom".into(),
            action: None,
        };
        app.active_loop_session_id = Some("err-one".into());
        app.stop_signal.store(false, Ordering::Relaxed);
        app.delete_session("err-one");
        assert!(
            !app.stop_signal.load(Ordering::Relaxed),
            "BUG TUI-D: stop_signal raised for Retry after Error (loop already exited)"
        );
    }
}
