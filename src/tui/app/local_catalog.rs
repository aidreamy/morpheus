//! The saved-session catalog of the local app server. Edits still belong to
//! the running TUI until the editable session flow moves to the server.

use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::Arc;

use morpheus::server::{CatalogSnapshot, LocalClient};
use morpheus::session::store::{SessionStore, SessionSummary};
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::component::spinner::SpinnerState;

use super::App;

struct Refresh {
    before: Vec<SessionSummary>,
    deleted: HashSet<String>,
    result: oneshot::Receiver<Result<CatalogSnapshot, String>>,
    task: JoinHandle<()>,
}

pub(super) struct LocalCatalog {
    client: Result<Arc<LocalClient>, String>,
    refresh: Option<Refresh>,
    refresh_again: bool,
    complete: bool,
    unverified: HashSet<String>,
    notice: Option<String>,
    spinner: SpinnerState,
}

impl LocalCatalog {
    pub(super) fn new() -> Self {
        let client = (|| -> std::io::Result<_> {
            let mut command = Command::new(std::env::current_exe()?);
            command
                .current_dir(std::env::current_dir()?)
                .stderr(Stdio::null());
            Ok(Arc::new(LocalClient::new(command)))
        })()
        .map_err(|error| error.to_string());
        Self {
            client,
            refresh: None,
            refresh_again: false,
            complete: false,
            unverified: HashSet::new(),
            notice: None,
            spinner: SpinnerState::new(),
        }
    }

    pub(super) fn loading(&self) -> bool {
        self.refresh.is_some()
    }

    pub(super) fn header(&mut self) -> Option<String> {
        if self.loading() {
            self.spinner.advance();
            Some(format!("{} Loading sessions", self.spinner.current_char()))
        } else {
            self.notice.clone()
        }
    }

    pub(super) fn complete(&self) -> bool {
        self.complete && !self.loading()
    }

    fn unavailable(&mut self, error: impl std::fmt::Display) {
        log::warn!("could not refresh the local session catalog: {error}");
        self.complete = false;
        self.notice = Some("History unavailable".into());
    }

    pub(super) async fn shutdown(mut self) {
        if let Some(refresh) = self.refresh.take() {
            refresh.task.abort();
            let _ = refresh.task.await;
        }
        if let Ok(client) = self.client
            && let Err(error) = client.shutdown().await
        {
            log::warn!("could not shut down the local session catalog: {error}");
        }
    }
}

impl App {
    pub(super) fn refresh_local_catalog(&mut self) {
        let Some(catalog) = &mut self.local_catalog else {
            return;
        };
        if catalog.loading() {
            return;
        }
        let client = match &catalog.client {
            Ok(client) => Arc::clone(client),
            Err(error) => {
                let error = error.clone();
                catalog.unavailable(error);
                return;
            }
        };
        let (send, result) = oneshot::channel();
        let writes = SessionStore::writer_barrier();
        let task = self.tokio_handle.spawn(async move {
            let snapshot = match writes.await {
                Ok(()) => load_snapshot(&client).await,
                Err(_) => Err("Session writer stopped before catalog refresh".into()),
            };
            let _ = send.send(snapshot);
        });
        catalog.spinner = SpinnerState::new();
        catalog.refresh = Some(Refresh {
            before: self.state.session_summaries.clone(),
            deleted: HashSet::new(),
            result,
            task,
        });
    }

    pub(super) fn refresh_session_summaries_after_mutation(&mut self) {
        if let Some(catalog) = &mut self.local_catalog {
            if catalog.loading() {
                catalog.refresh_again = true;
            } else {
                self.refresh_local_catalog();
            }
        } else {
            self.state.session_summaries = self.session_store.list_sessions();
        }
    }

    pub(super) fn poll_local_catalog(&mut self) {
        let Some(catalog) = &mut self.local_catalog else {
            return;
        };
        let Some(refresh) = &mut catalog.refresh else {
            return;
        };
        let result = match refresh.result.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Empty) => return,
            Err(oneshot::error::TryRecvError::Closed) => Err("Catalog worker stopped".into()),
        };
        let refresh = catalog.refresh.take().expect("active catalog refresh");
        match result {
            Ok(snapshot) => {
                catalog.complete = snapshot.unreadable_files == 0;
                catalog.notice = (!catalog.complete)
                    .then(|| format!("{} unreadable files", snapshot.unreadable_files));
                let selection = &mut self.sidebar.selection;
                let current = &mut self.state.session_summaries;
                let selected = current
                    .get(selection.selected_index)
                    .map(|row| row.session_id.clone());
                let (rows, unverified) =
                    merge_snapshot(&refresh.before, current, snapshot, &refresh.deleted);
                *current = rows;
                catalog.unverified = unverified;
                if let Some(id) = selected
                    && let Some(index) = current.iter().position(|row| row.session_id == id)
                {
                    selection.selected_index = index;
                }
                selection.clamp(current.len());
            }
            Err(error) => catalog.unavailable(error),
        }
        if std::mem::take(&mut catalog.refresh_again) {
            self.refresh_local_catalog();
        }
    }

    pub(crate) async fn shutdown_local_catalog(&mut self) {
        if let Some(catalog) = self.local_catalog.take() {
            catalog.shutdown().await;
        }
    }

    pub(crate) fn local_catalog_complete(&self) -> bool {
        self.local_catalog
            .as_ref()
            .is_none_or(LocalCatalog::complete)
    }

    pub(crate) fn catalog_session_verified(&self, id: &str) -> bool {
        self.local_catalog
            .as_ref()
            .is_none_or(|catalog| !catalog.unverified.contains(id))
    }

    pub(crate) fn warn_unverified_history(&mut self) {
        use crate::ui::toast::{ToastOptions, ToastVariant};
        self.toast_state.show(ToastOptions {
            title: Some("Session history".into()),
            message: "Refresh history to verify this session before opening or deleting it.".into(),
            variant: ToastVariant::Warning,
            duration_ms: 4000,
        });
    }

    pub(crate) fn mark_catalog_session_deleted(&mut self, id: &str) {
        if let Some(refresh) = self
            .local_catalog
            .as_mut()
            .and_then(|catalog| catalog.refresh.as_mut())
        {
            refresh.deleted.insert(id.to_owned());
        }
    }
}

async fn load_snapshot(client: &LocalClient) -> Result<CatalogSnapshot, String> {
    client
        .poll_catalog(None)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "App server returned no initial catalog".into())
}

/// Rebase local mutations that happened while the request was in flight.
/// Incomplete snapshots never invalidate a row solely because it is absent.
fn merge_snapshot(
    before: &[SessionSummary],
    current: &[SessionSummary],
    snapshot: CatalogSnapshot,
    deleted: &HashSet<String>,
) -> (Vec<SessionSummary>, HashSet<String>) {
    let mut unverified = HashSet::new();
    let mut earlier: HashMap<_, _> = before.iter().map(|row| (&row.session_id, row)).collect();
    let mut rows: HashMap<_, _> = snapshot
        .rows
        .into_iter()
        .map(|row| (row.session_id.clone(), row))
        .collect();
    for row in current {
        let previous = earlier.remove(&row.session_id);
        let retained = snapshot.unreadable_files > 0
            && !rows.contains_key(&row.session_id)
            && previous.is_some()
            && !deleted.contains(&row.session_id);
        if retained {
            unverified.insert(row.session_id.clone());
        }
        if previous != Some(row) || retained {
            rows.insert(row.session_id.clone(), row.clone());
        }
    }
    for id in earlier.keys() {
        rows.remove(*id);
    }
    for id in deleted {
        rows.remove(id);
    }
    let mut rows: Vec<_> = rows.into_values().collect();
    rows.sort_by(|a, b| b.session_id.cmp(&a.session_id));
    (rows, unverified)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, title: &str) -> SessionSummary {
        SessionSummary {
            session_id: id.into(),
            title: title.into(),
            created_at: 0,
            message_count: 0,
            cwd: String::new(),
            model: None,
            title_generated: false,
        }
    }

    #[test]
    fn catalog_refresh_keeps_local_changes_and_adopts_external_changes() {
        let before = [
            row("4", "Before rename"),
            row("3", "Deleted locally"),
            row("2", "Before remote rename"),
            row("1", "Deleted elsewhere"),
        ];
        let current = [
            row("5", "New local"),
            row("4", "Renamed locally"),
            before[2].clone(),
            before[3].clone(),
        ];
        let snapshot = CatalogSnapshot {
            revision: 0,
            rows: vec![
                row("6", "New external"),
                before[0].clone(),
                before[1].clone(),
                row("2", "Renamed elsewhere"),
            ],
            unreadable_files: 0,
        };
        let (result, unverified) = merge_snapshot(
            &before,
            &current,
            snapshot,
            &HashSet::from(["6".to_owned()]),
        );
        assert!(unverified.is_empty());
        assert_eq!(
            result,
            [
                current[0].clone(),
                current[1].clone(),
                row("2", "Renamed elsewhere")
            ]
        );
    }

    #[test]
    fn incomplete_catalog_does_not_remove_unreadable_rows() {
        let previous = [row("1", "Last known title")];
        let snapshot = CatalogSnapshot {
            revision: 0,
            rows: vec![row("2", "New")],
            unreadable_files: 1,
        };
        let (rows, unverified) = merge_snapshot(&previous, &previous, snapshot, &HashSet::new());
        assert_eq!(rows, [row("2", "New"), previous[0].clone()]);
        assert_eq!(unverified, HashSet::from(["1".into()]));

        let recovered = CatalogSnapshot {
            revision: 1,
            rows: rows.clone(),
            unreadable_files: 0,
        };
        let (_, unverified) = merge_snapshot(&rows, &rows, recovered, &HashSet::new());
        assert!(unverified.is_empty());
    }
}
