//! The server-backed history shown in the left panel.

use std::path::PathBuf;

use morpheus::session::{
    execution::PrimaryHarness,
    native_history::{self, Catalog, Entry, RestoreTarget, Source},
    store::SessionSummary,
};
use morpheus_agents::opencode::api::FileDiff;
use tokio::sync::oneshot;

use super::App;
use crate::{
    left_panel::sessions::SessionsView,
    types::{Session, SessionStatus},
};

type HistoryResult = Result<Catalog, String>;
type OpenResult = Result<Session, String>;
type DiffResult = Result<Vec<FileDiff>, String>;
type RestoreResult = Result<Vec<crate::types::Message>, String>;

pub(super) struct RestorePending {
    target: RestoreTarget,
    receiver: oneshot::Receiver<RestoreResult>,
}

pub(super) struct NativeHistory {
    pub(super) source: Option<Source>,
    pub(super) view: SessionsView,
    pub(super) rows: Vec<SessionSummary>,
    pub(super) notice: Option<String>,
    entries: Vec<Entry>,
    workspace: PathBuf,
    listing: Option<oneshot::Receiver<HistoryResult>>,
    diff: Option<oneshot::Receiver<DiffResult>>,
    restore: Option<RestorePending>,
    opening: Option<(
        Option<String>,
        Source,
        PathBuf,
        oneshot::Receiver<OpenResult>,
    )>,
    local_return: Option<String>,
}

impl NativeHistory {
    pub(super) fn restore_pending(&self) -> bool {
        self.restore.is_some()
    }
}

impl Default for NativeHistory {
    fn default() -> Self {
        Self {
            source: None,
            view: SessionsView::native(),
            entries: Vec::new(),
            rows: Vec::new(),
            notice: None,
            workspace: PathBuf::new(),
            listing: None,
            diff: None,
            restore: None,
            opening: None,
            local_return: None,
        }
    }
}

impl App {
    pub(super) fn show_native_history(&mut self, source: Option<Source>) {
        let workspace = self.state.main_agent_cwd();
        if self.native_history.source == source && self.native_history.workspace == workspace {
            return;
        }
        self.native_history.source = source;
        self.native_history.workspace = workspace;
        self.native_history.listing = None;
        self.native_history.entries.clear();
        self.native_history.rows.clear();
        self.native_history.view = SessionsView::native();
        self.native_history.notice = None;
        self.refresh_native_history();
    }

    pub(super) fn refresh_native_history(&mut self) {
        let Some(source) = self.native_history.source else {
            return;
        };
        if self.native_history.listing.is_some() {
            return;
        }
        let (send, receive) = oneshot::channel();
        let workspace = self.native_history.workspace.clone();
        self.native_history.notice = Some("Loading sessions…".into());
        self.native_history.listing = Some(receive);
        let store = self.session_store.clone();
        self.tokio_handle.spawn(async move {
            let _ = send.send(native_history::list(&store, source, workspace).await);
        });
    }

    pub(super) fn cycle_history_source(&mut self, forward: bool) -> bool {
        let mut sources = vec![None];
        for (harness, _) in morpheus::session::external::harness_catalog() {
            if let Some(source) = Source::from_harness(&harness)
                && !sources.contains(&Some(source))
            {
                sources.push(Some(source));
            }
        }
        let current = self.native_history.source;
        if !sources.contains(&current) {
            sources.push(current);
        }
        if sources.len() < 2 {
            return false;
        }
        let index = sources
            .iter()
            .position(|source| *source == current)
            .unwrap_or_default();
        let step = if forward { 1 } else { sources.len() - 1 };
        self.show_native_history(sources[(index + step) % sources.len()]);
        if self.native_history.source.is_none() {
            self.refresh_local_catalog();
        }
        true
    }

    fn session_matches_native_entry(session: &Session, source: Source, entry: &Entry) -> bool {
        Source::from_harness(&session.execution.primary_harness) == Some(source)
            && session.execution.primary_binding(&entry.workspace) == Some(entry.id.as_str())
    }

    pub(super) fn active_native_history_row(&self) -> Option<String> {
        let source = self.native_history.source?;
        let session = self.state.current_session()?;
        self.native_history
            .entries
            .iter()
            .find(|entry| Self::session_matches_native_entry(session, source, entry))
            .map(|entry| native_history::local_id(source, entry))
    }

    pub(super) fn open_native_history_row(&mut self, id: &str) {
        if self.state.status != SessionStatus::Idle
            || self.manual_compaction_active
            || self
                .state
                .current_pending_queues()
                .is_some_and(|queues| !queues.is_empty())
            || self.native_history.opening.is_some()
        {
            return;
        }
        let Some(source) = self.native_history.source else {
            return;
        };
        let Some(entry) = self
            .native_history
            .entries
            .iter()
            .find(|entry| native_history::local_id(source, entry) == id)
            .cloned()
        else {
            return;
        };
        let current_workspace = self.state.main_agent_cwd();
        if self.native_history.workspace != current_workspace {
            self.show_native_history(Some(source));
            return;
        }
        let pinned = self
            .state
            .pinned_session_id()
            .and_then(|id| self.state.session_cache.peek(id));
        if self
            .state
            .current_session()
            .into_iter()
            .chain(pinned)
            .any(|session| Self::session_matches_native_entry(session, source, &entry))
        {
            return;
        }
        let store = self.session_store.clone();
        let (send, receive) = oneshot::channel();
        self.native_history.opening = Some((
            self.state.current_session_id.clone(),
            source,
            self.native_history.workspace.clone(),
            receive,
        ));
        self.native_history.notice = Some("Opening session…".into());
        self.tokio_handle.spawn(async move {
            let result = native_history::open(&store, source, entry).await;
            if let Err(Ok(session)) = send.send(result) {
                store.release_session_lock(&session.id);
            }
        });
    }

    /// Fetch the provider file diff for one message and open it in a dialog.
    pub(super) fn request_native_diff(&mut self, message_id: &str) {
        let Some(session) = self.state.current_session().cloned() else {
            return;
        };
        let (send, receive) = oneshot::channel();
        self.native_history.diff = Some(receive);
        let message_id = message_id.to_string();
        self.tokio_handle.spawn(async move {
            let _ = send.send(native_history::message_diff(&session, &message_id).await);
        });
    }

    pub(in crate::app) fn resolve_native_snapshot_confirm(
        &mut self,
        message_id: &str,
        confirmed: bool,
    ) {
        self.dialog.pop();
        if !confirmed {
            return;
        }
        if self.state.status == SessionStatus::Working || self.native_history.restore.is_some() {
            use crate::ui::toast::{ToastOptions, ToastVariant};
            self.toast_state.show(ToastOptions {
                title: Some("Restore snapshot".into()),
                message: "Wait for the current turn or restore to finish.".into(),
                variant: ToastVariant::Warning,
                duration_ms: 4000,
            });
            return;
        }
        let Some(session) = self.state.current_session().cloned() else {
            return;
        };
        let target = RestoreTarget::new(&session);
        let (send, receive) = oneshot::channel();
        self.native_history.restore = Some(RestorePending { target, receiver: receive });
        let message_id = message_id.to_string();
        self.tokio_handle.spawn(async move {
            let _ = send.send(native_history::restore_snapshot(&session, &message_id).await);
        });
    }

    fn poll_native_restore(&mut self) {
        let result = match self.native_history.restore.as_mut() {
            Some(pending) => match pending.receiver.try_recv() {
                Ok(result) => result,
                Err(oneshot::error::TryRecvError::Closed) => {
                    Err("Could not restore the provider snapshot.".to_string())
                }
                Err(oneshot::error::TryRecvError::Empty) => return,
            },
            None => return,
        };
        let Some(RestorePending { target, .. }) = self.native_history.restore.take() else {
            return;
        };
        use crate::ui::toast::{ToastOptions, ToastVariant};
        match result {
            Ok(messages) => {
                let applied = self.state.status != SessionStatus::Working
                    && self
                        .state
                        .current_session()
                        .is_some_and(|session| target.matches(session));
                if applied {
                    if let Some(session) = self.state.current_session_mut() {
                        session.messages = messages;
                        let session = &*session;
                        self.session_store.save_session_async(session);
                    }
                    self.toast_state.show(ToastOptions {
                        title: Some("Restore snapshot".into()),
                        message: "Provider snapshot restored.".into(),
                        variant: ToastVariant::Info,
                        duration_ms: 3000,
                    });
                } else if self.state.current_session_id.as_deref() == Some(target.session_id()) {
                    self.toast_state.show(ToastOptions {
                        title: Some("Restore snapshot".into()),
                        message: "The conversation changed while restoring; the snapshot was not applied."
                            .into(),
                        variant: ToastVariant::Warning,
                        duration_ms: 4000,
                    });
                }
            }
            Err(error) => {
                self.toast_state.show(ToastOptions {
                    title: Some("Restore snapshot".into()),
                    message: error,
                    variant: ToastVariant::Warning,
                    duration_ms: 4000,
                });
            }
        }
    }

    fn poll_native_diff(&mut self) {
        let result = match self.native_history.diff.as_mut() {
            Some(receiver) => match receiver.try_recv() {
                Ok(result) => result,
                Err(oneshot::error::TryRecvError::Closed) => {
                    Err("Could not load the message diff.".to_string())
                }
                Err(oneshot::error::TryRecvError::Empty) => return,
            },
            None => return,
        };
        self.native_history.diff = None;
        match result {
            Ok(diffs) => {
                let text = format_diffs(&diffs);
                if text.is_empty() {
                    use crate::ui::toast::{ToastOptions, ToastVariant};
                    self.toast_state.show(ToastOptions {
                        title: Some("Message diff".into()),
                        message: "No file changes for this message.".into(),
                        variant: ToastVariant::Info,
                        duration_ms: 3000,
                    });
                } else {
                    self.dialog.replace(crate::ui::dialogs::DialogType::DiffView {
                        text,
                        scroll: 0,
                    });
                }
            }
            Err(error) => {
                use crate::ui::toast::{ToastOptions, ToastVariant};
                self.toast_state.show(ToastOptions {
                    title: Some("Message diff".into()),
                    message: error,
                    variant: ToastVariant::Warning,
                    duration_ms: 4000,
                });
            }
        }
    }

    pub(super) fn poll_native_history(&mut self) {
        self.poll_native_diff();
        self.poll_native_restore();
        if let Some(source) = self.native_history.source
            && self.native_history.workspace != self.state.main_agent_cwd()
        {
            self.show_native_history(Some(source));
        }

        if let Some(listing) = &mut self.native_history.listing {
            match listing.try_recv() {
                Ok(result) => {
                    self.native_history.listing = None;
                    match result {
                        Ok(Catalog { entries, .. }) => {
                            if let Some(source) = self.native_history.source {
                                self.native_history.rows = entries
                                    .iter()
                                    .map(|entry| SessionSummary {
                                        session_id: native_history::local_id(source, entry),
                                        title: entry.title.clone(),
                                        created_at: entry.created_at,
                                        message_count: 0,
                                        cwd: entry.workspace.display().to_string(),
                                        model: None,
                                        title_generated: false,
                                    })
                                    .collect();
                                self.native_history.entries = entries;
                                self.native_history.notice = self
                                    .native_history
                                    .rows
                                    .is_empty()
                                    .then(|| "No sessions yet.".into());
                            }
                        }
                        Err(error) => {
                            self.primary_harness_notice(&error);
                            self.native_history.notice = Some(error);
                        }
                    }
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    self.native_history.listing = None;
                    self.native_history.notice = Some("Could not list sessions.".into());
                }
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
        }
        let current_workspace = self.state.main_agent_cwd();
        let Some((initiating_id, source, workspace, receiver)) =
            self.native_history.opening.as_mut()
        else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Closed) => Err("Could not open the session.".into()),
            Err(oneshot::error::TryRecvError::Empty) => return,
        };
        let current = *initiating_id == self.state.current_session_id
            && self.native_history.source == Some(*source)
            && self.native_history.workspace == *workspace
            && current_workspace == *workspace
            && self.state.status == SessionStatus::Idle
            && !self.manual_compaction_active
            && self
                .state
                .current_pending_queues()
                .is_none_or(|queues| queues.is_empty());
        self.native_history.opening = None;
        if !current {
            if self.native_history.notice.as_deref() == Some("Opening session…") {
                self.native_history.notice = None;
            }
            if let Ok(session) = result
                && self.state.current_session_id.as_deref() != Some(session.id.as_str())
                && self.state.pinned_session_id() != Some(session.id.as_str())
            {
                self.session_store.release_session_lock(&session.id);
            }
            return;
        }
        self.native_history.notice = None;
        match result {
            Ok(session) => self.enter_native_history_session(session),
            Err(error) => {
                self.primary_harness_notice(&error);
                self.native_history.notice = Some(error);
            }
        }
    }

    pub(super) fn start_native_history_draft(&mut self, source: Source) {
        match native_history::draft(&self.session_store, source, &self.state.main_agent_cwd()) {
            Ok(session) => {
                self.enter_native_history_session(session);
                self.sidebar_focused = false;
                self.prompt_view.focus();
            }
            Err(error) => self.primary_harness_notice(&error),
        }
    }

    fn enter_native_history_session(&mut self, session: Session) {
        if let Some(id) = &self.state.current_session_id
            && Source::for_session_id(id).is_none()
        {
            self.native_history.local_return = Some(id.clone());
        }
        let id = session.id.clone();
        self.state.add_session(session);
        if self.switch_session_locked(&id) {
            self.restore_current_session_model();
        }
    }

    pub(super) fn return_to_local_history(&mut self, harness: &PrimaryHarness) {
        let previous = self.native_history.local_return.as_ref().or_else(|| {
            self.state
                .session_summaries
                .first()
                .map(|summary| &summary.session_id)
        });
        let previous = previous
            .filter(|id| {
                self.state
                    .session_cache
                    .peek(*id)
                    .map(|session| &session.execution.primary_harness == harness)
                    .unwrap_or_else(|| {
                        self.session_store
                            .load_session(id)
                            .is_some_and(|session| &session.execution.primary_harness == harness)
                    })
            })
            .cloned();
        if let Some(id) = previous {
            if self.switch_session_locked(&id) {
                self.restore_current_session_model();
                self.sidebar_focused = false;
                self.prompt_view.focus();
            }
        } else {
            self.start_new_local_session();
            self.sidebar_focused = false;
        }
    }
}

fn format_diffs(diffs: &[FileDiff]) -> String {
    let mut out = String::new();
    for diff in diffs {
        if !out.is_empty() {
            out.push('\n');
        }
        let status = diff.status.as_deref().unwrap_or("modified");
        out.push_str(&format!(
            "{} ({status})  +{} -{}\n",
            diff.file, diff.additions, diff.deletions
        ));
        if !diff.patch.trim().is_empty() {
            out.push_str(diff.patch.trim_end());
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}
