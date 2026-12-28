use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{Context, Pixels, Task, Window, prelude::*};
use morpheus::{
    project::{explorer_status::GitWatcher, file_tree::read_tree},
    session::{
        execution::PrimaryHarness,
        native_history::{self, Entry, Source},
        store::SessionStore,
    },
    usage::UsagePeriod,
};
use tokio_util::task::AbortOnDropHandle;

use super::Desktop;
use crate::{
    component::toast::{Toast, ToastVariant},
    left_panel::{Mode, dashboard, file_explorer, sessions},
    routes::session::Chat,
    ui::command_dialog::CommandDialog,
};

const CATALOG_RETRY_DELAY: Duration = Duration::from_secs(5);

impl Desktop {
    pub(crate) fn resize_sidebar(&mut self, width: Pixels, cx: &mut Context<Self>) {
        self.sidebar.width = width;
        cx.notify();
    }

    pub(super) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sidebar.visible && self.route.is_none() {
            self.sidebar.visible = false;
            self.sidebar.refresh = None;
            self.sidebar.explorer.watcher = None;
            self.explorer_menu = None;
            self.focus_chat(window, cx);
            cx.notify();
        } else {
            self.show_sidebar(self.sidebar.mode, window, cx);
        }
    }

    pub(crate) fn focus_chat(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.chats[self.active]
            .read(cx)
            .prompt_focus_handle(cx)
            .focus(window, cx);
    }

    pub(crate) fn show_sidebar(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        self.explorer_menu = None;
        let closed_route = self.close_route(window, cx);
        let changed = !self.sidebar.visible || self.sidebar.mode != mode || closed_route;
        self.sidebar.mode = mode;
        self.sidebar.visible = true;
        self.sidebar.focus_mode(window, cx);
        if !changed {
            return;
        }
        if mode != Mode::Explorer {
            self.sidebar.explorer.watcher = None;
        }
        self.refresh_sidebar(true, cx);
        cx.notify();
    }

    pub(crate) fn refresh_sidebar(&mut self, force: bool, cx: &mut Context<Self>) {
        if !self.sidebar.visible || self.route.is_some() {
            self.sidebar.refresh = None;
            self.sidebar.explorer.watcher = None;
            return;
        }
        if self.sidebar.refresh.is_some() && !force {
            return;
        }
        if self.sidebar.mode == Mode::History
            && let Some(source) = self.sidebar.history.source
        {
            let workspace = PathBuf::from(self.chats[self.active].read(cx).cwd());
            if force
                || !self.sidebar.history.native.as_ref().is_some_and(|history| {
                    history.source == source && history.workspace == workspace
                })
            {
                self.sidebar.refresh = Some(self.refresh_native_history(source, workspace, cx));
            }
            return;
        }
        let task = match self.sidebar.mode {
            Mode::History
                if !force
                    && self
                        .sidebar
                        .history
                        .catalog_retry_at
                        .is_some_and(|retry| Instant::now() < retry) =>
            {
                return;
            }
            Mode::History => self.refresh_history(force, cx),
            Mode::Explorer => self.refresh_explorer(cx),
            Mode::Dashboard => self.refresh_usage(force, cx),
        };
        self.sidebar.refresh = Some(task);
    }

    pub(crate) fn cycle_history_source(&mut self, cx: &mut Context<Self>) -> bool {
        if self.sidebar.mode != Mode::History || !self.sidebar.visible {
            return false;
        }
        let mut sources = vec![None];
        for source in [Source::OpenCode, Source::Kilo] {
            if morpheus_agents::opencode::is_native(source.agent())
                || self.sidebar.history.source == Some(source)
            {
                sources.push(Some(source));
            }
        }
        if sources.len() == 1 {
            return false;
        }
        let selected = sources
            .iter()
            .position(|source| *source == self.sidebar.history.source)
            .unwrap_or(0);
        self.sidebar.history.source = sources[(selected + 1) % sources.len()];
        self.sidebar.history.notice = None;
        self.refresh_sidebar(true, cx);
        cx.notify();
        true
    }

    fn refresh_native_history(
        &mut self,
        source: Source,
        workspace: PathBuf,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        self.sidebar.history.native = Some(sessions::NativeHistory {
            source,
            workspace: workspace.clone(),
            rows: None,
            diagnostics: None,
        });
        let listing_workspace = workspace.clone();
        let store = self.session_store.clone();
        let worker = morpheus::assembly::agent_runtime()
            .spawn(async move { native_history::list(&store, source, listing_workspace).await });
        cx.notify();
        cx.spawn(async move |desktop, cx| {
            let rows = worker
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = desktop.update(cx, |desktop, cx| {
                if desktop.sidebar.history.source == Some(source)
                    && let Some(history) = desktop.sidebar.history.native.as_mut()
                    && history.source == source
                    && history.workspace == workspace
                {
                    history.rows = Some(match rows {
                        Ok(catalog) => {
                            history.diagnostics = catalog.diagnostics;
                            Ok(Arc::from(catalog.entries))
                        }
                        Err(error) => Err(error),
                    });
                    desktop.sidebar.refresh = None;
                    cx.notify();
                }
            });
        })
    }

    fn refresh_history(&mut self, force: bool, cx: &mut Context<Self>) -> Task<()> {
        let history = &mut self.sidebar.history;
        let revision = history
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.revision)
            .filter(|_| !force);
        history.catalog_loading =
            force || (history.snapshot.is_none() && history.catalog_error.is_none());
        if history.catalog_loading {
            cx.notify();
        }
        let client = self.local_catalog.clone();
        let writes = SessionStore::writer_barrier();
        let worker =
            AbortOnDropHandle::new(morpheus::assembly::agent_runtime().spawn(async move {
                let client = client?;
                writes
                    .await
                    .map_err(|_| "Session writer stopped before catalog refresh".to_string())?;
                client
                    .poll_catalog(revision)
                    .await
                    .map_err(|error| error.to_string())
            }));
        cx.spawn(async move |desktop, cx| {
            let result = worker
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = desktop.update(cx, |desktop, cx| {
                desktop.sidebar.refresh = None;
                let history = &mut desktop.sidebar.history;
                let was_loading = std::mem::take(&mut history.catalog_loading);
                let changed = match result {
                    Ok(Some(snapshot)) => {
                        history.snapshot = Some(Arc::new(snapshot));
                        history.catalog_error = None;
                        history.catalog_retry_at = None;
                        true
                    }
                    Ok(None) => {
                        history.catalog_retry_at = None;
                        history.catalog_error.take().is_some()
                    }
                    Err(error) => {
                        log::warn!("could not refresh the desktop session catalog: {error}");
                        history.catalog_error = Some(error);
                        history.catalog_retry_at = Some(Instant::now() + CATALOG_RETRY_DELAY);
                        true
                    }
                };
                if changed || was_loading {
                    cx.notify();
                }
            });
        })
    }

    fn refresh_explorer(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let root = PathBuf::from(self.chats[self.active].read(cx).cwd());
        let explorer = &mut self.sidebar.explorer;
        if root != explorer.root {
            *explorer = file_explorer::Explorer::default();
            explorer.root = root.clone();
            cx.notify();
        }
        let watcher = explorer
            .watcher
            .get_or_insert_with(|| {
                explorer.statuses = Default::default();
                GitWatcher::start(root.clone())
            })
            .clone();
        let previous = explorer.tree.clone();
        let expanded = explorer.expanded.clone();
        let mut statuses = explorer.statuses.clone();
        let worker = cx.background_spawn(async move {
            let tree: file_explorer::Tree = read_tree(&root, &expanded)
                .map(Arc::from)
                .map_err(|error| format!("Could not read this directory. {error}"));
            let tree = (previous.as_ref() != Some(&tree)).then_some(tree);
            let updated = Arc::make_mut(&mut statuses).refresh(&root, &watcher);
            (tree, updated.then_some(statuses))
        });
        cx.spawn(async move |desktop, cx| {
            let (tree, statuses) = worker.await;
            let _ = desktop.update(cx, |desktop, cx| {
                desktop.sidebar.refresh = None;
                let changed = tree.is_some() || statuses.is_some();
                if let Some(tree) = tree {
                    desktop.sidebar.explorer.tree = Some(tree);
                }
                if let Some(statuses) = statuses {
                    desktop.sidebar.explorer.statuses = statuses;
                }
                if changed {
                    cx.notify();
                }
            });
        })
    }

    fn refresh_usage(&self, force: bool, cx: &mut Context<Self>) -> Task<()> {
        let id = self.chats[self.active].read(cx).session_id().to_owned();
        let period = self.sidebar.dashboard.period;
        let previous = self
            .sidebar
            .dashboard
            .snapshot
            .as_ref()
            .filter(|_| !force)
            .map(|snapshot| snapshot.key.clone());
        let worker =
            cx.background_spawn(
                async move { dashboard::Snapshot::load(id, period, previous.as_ref()) },
            );
        cx.spawn(async move |desktop, cx| {
            let snapshot = worker.await;
            let _ = desktop.update(cx, |desktop, cx| {
                desktop.sidebar.refresh = None;
                if let Some(snapshot) = snapshot {
                    desktop.sidebar.dashboard.snapshot = Some(snapshot);
                    cx.notify();
                }
            });
        })
    }

    pub(crate) fn select_usage_period(&mut self, period: UsagePeriod, cx: &mut Context<Self>) {
        if self.sidebar.dashboard.period != period {
            self.sidebar.dashboard.period = period;
            self.refresh_sidebar(true, cx);
            cx.notify();
        }
    }

    pub(crate) fn activate_tree_entry(
        &mut self,
        path: PathBuf,
        is_dir: bool,
        cx: &mut Context<Self>,
    ) {
        let explorer = &mut self.sidebar.explorer;
        if !path.starts_with(&explorer.root) {
            return;
        }
        if is_dir {
            if !explorer.expanded.remove(&path) {
                explorer.expanded.insert(path);
            }
            self.refresh_sidebar(true, cx);
            return;
        }

        let root = explorer.root.clone();
        explorer.notice = None;
        cx.notify();
        let worker = cx.background_spawn(async move {
            if !std::fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                return Err("This entry is no longer a regular file.".to_owned());
            }
            open::that_detached(&path).map_err(|error| format!("Could not open this file. {error}"))
        });
        cx.spawn(async move |desktop, cx| {
            if let Err(error) = worker.await {
                let _ = desktop.update(cx, |desktop, cx| {
                    if desktop.sidebar.explorer.root == root {
                        desktop.toast_active(
                            Toast::new(error, ToastVariant::Error)
                                .title("Open file")
                                .duration(std::time::Duration::from_secs(6)),
                            cx,
                        );
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Changing the harness for a native history opens a separate chat.
    /// Switching the sidebar source itself leaves the current composer focused.
    pub(super) fn switch_history_harness(
        &mut self,
        harness: &PrimaryHarness,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let chat = self.chats[self.active].read(cx);
        chat.can_switch_primary_harness().map_err(str::to_owned)?;
        let current = Source::for_session_id(chat.session_id());
        let target = Source::from_harness(harness);
        if current.is_none() && target.is_none() {
            self.sidebar.history.source = None;
            self.chats[self.active]
                .update(cx, |chat, cx| {
                    chat.select_primary_harness(harness.clone(), cx)
                })
                .map_err(str::to_owned)?;
            self.refresh_sidebar(true, cx);
            return Ok(());
        }
        let workspace = PathBuf::from(chat.cwd());
        if let Some(source) = target {
            if current != target {
                if let Some(index) = self.chats.iter().rposition(|chat| {
                    let chat = chat.read(cx);
                    Source::for_session_id(chat.session_id()) == Some(source)
                        && std::path::Path::new(chat.cwd()) == workspace
                }) {
                    self.activate(index, window, cx);
                } else {
                    self.open_native_draft(source, &workspace, window, cx)?;
                }
            }
            self.close_dialog(window, cx);
            if self.sidebar.history.source != Some(source) {
                self.sidebar.history.source = Some(source);
                self.sidebar.history.native = None;
                self.sidebar.refresh = None;
            }
            self.sidebar.history.notice = None;
            self.show_sidebar(Mode::History, window, cx);
            self.refresh_sidebar(false, cx);
            cx.notify();
            return Ok(());
        }
        if let Some(index) = self.chats.iter().rposition(|chat| {
            let chat = chat.read(cx);
            Source::for_session_id(chat.session_id()).is_none() && chat.primary_harness() == harness
        }) {
            self.activate(index, window, cx);
        } else {
            self.open_chat(window, cx);
            self.chats[self.active]
                .update(cx, |chat, cx| {
                    chat.select_primary_harness(harness.clone(), cx)
                })
                .map_err(str::to_owned)?;
        }
        Ok(())
    }

    pub(super) fn open_native_draft(
        &mut self,
        source: Source,
        workspace: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let store = SessionStore::new();
        let session = native_history::draft(&store, source, workspace)?;
        let config = self.config.clone();
        let chat = cx.new(|cx| Chat::resume(config, store, session, None, cx));
        self.add_chat(chat, cx);
        self.activate(self.chats.len() - 1, window, cx);
        Ok(())
    }

    pub(crate) fn open_native_history_session(
        &mut self,
        source: Source,
        entry: Entry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opening_chat = self.chats[self.active].read(cx);
        let opening_workspace = PathBuf::from(opening_chat.cwd());
        if !self.sidebar.history.native.as_ref().is_some_and(|history| {
            history.source == source && history.workspace == opening_workspace
        }) {
            self.refresh_sidebar(true, cx);
            return;
        }
        if let Some(index) = self.chats.iter().position(|chat| {
            chat.read(cx)
                .native_history_binding(source, &entry.workspace)
                == Some(entry.id.as_str())
        }) {
            self.activate(index, window, cx);
            return;
        }
        if self.sidebar.history.pending {
            return;
        }
        let opening_from = self.chats[self.active].entity_id();
        self.sidebar.history.pending = true;
        self.sidebar.history.notice = Some("Opening session…".into());
        cx.notify();
        let worker = morpheus::assembly::agent_runtime().spawn(async move {
            let store = SessionStore::new();
            let session = native_history::open(&store, source, entry).await?;
            Ok::<_, String>((store, session))
        });
        cx.spawn_in(window, async move |desktop, cx| {
            let result = worker
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = cx.update(|window, cx| {
                let _ = desktop.update(cx, |desktop, cx| {
                    desktop.sidebar.history.pending = false;
                    desktop.sidebar.history.notice = None;
                    if desktop.chats[desktop.active].entity_id() == opening_from
                        && std::path::Path::new(desktop.chats[desktop.active].read(cx).cwd())
                            == opening_workspace
                        && desktop.sidebar.visible
                        && desktop.sidebar.mode == Mode::History
                        && desktop.sidebar.history.source == Some(source)
                    {
                        match result {
                            Ok((store, session)) => {
                                let config = desktop.config.clone();
                                let chat =
                                    cx.new(|cx| Chat::resume(config, store, session, None, cx));
                                desktop.add_chat(chat, cx);
                                desktop.activate(desktop.chats.len() - 1, window, cx);
                            }
                            Err(error) => desktop.toast_active(
                                Toast::new(error, ToastVariant::Warning).title("Open session"),
                                cx,
                            ),
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(crate) fn open_history_session(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self
            .chats
            .iter()
            .position(|chat| chat.read(cx).session_id() == id)
        {
            self.activate(index, window, cx);
            return;
        }
        if self.sidebar.history.pending {
            return;
        }

        let opening_chat = &self.chats[self.active];
        let opening_from = opening_chat.entity_id();
        let opening_workspace = PathBuf::from(opening_chat.read(cx).cwd());
        let opening_source = self.sidebar.history.source;
        let opening_route = self.route.as_ref().map(|route| route.view.entity_id());
        let opening_dialog = self.dialog.as_ref().map(|dialog| dialog.view.entity_id());
        self.sidebar.history.pending = true;
        self.sidebar.history.notice = Some("Opening session…".into());
        cx.notify();
        let worker = cx.background_spawn(async move {
            let store = SessionStore::new();
            let (session, context) = store.load_session_for_open(&id)?;
            Ok::<_, morpheus::session::store::SessionOpenError>((store, session, context))
        });
        cx.spawn_in(window, async move |desktop, cx| {
            let result = worker.await;
            let _ = cx.update(|window, cx| {
                let _ = desktop.update(cx, |desktop, cx| {
                    desktop.sidebar.history.pending = false;
                    desktop.sidebar.history.notice = None;
                    let chat = &desktop.chats[desktop.active];
                    if chat.entity_id() == opening_from
                        && std::path::Path::new(chat.read(cx).cwd()) == opening_workspace
                        && desktop.sidebar.visible
                        && desktop.sidebar.mode == Mode::History
                        && desktop.sidebar.history.source == opening_source
                        && desktop.route.as_ref().map(|route| route.view.entity_id())
                            == opening_route
                        && desktop
                            .dialog
                            .as_ref()
                            .map(|dialog| dialog.view.entity_id())
                            == opening_dialog
                    {
                        match result {
                            Ok((store, session, context)) => {
                                let config = desktop.config.clone();
                                let chat =
                                    cx.new(|cx| Chat::resume(config, store, session, context, cx));
                                desktop.add_chat(chat, cx);
                                desktop.activate(desktop.chats.len() - 1, window, cx);
                            }
                            Err(error) => desktop.toast_active(
                                Toast::new(format!("This session {error}."), ToastVariant::Warning)
                                    .title("Switch session")
                                    .duration(std::time::Duration::from_secs(4)),
                                cx,
                            ),
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn closed_history_row(
        &self,
        id: &str,
        cx: &gpui::App,
    ) -> Option<&morpheus::session::store::SessionSummary> {
        if self.sidebar.history.pending
            || self
                .chats
                .iter()
                .any(|chat| chat.read(cx).session_id() == id)
        {
            return None;
        }
        self.sidebar
            .history
            .snapshot
            .as_ref()?
            .rows
            .iter()
            .find(|row| row.session_id == id)
    }

    pub(crate) fn confirm_history_rename(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.closed_history_row(&id, cx) else {
            return;
        };
        let title = row.title.clone();
        self.show_dialog(window, cx, |cx| {
            CommandDialog::rename_history(id, title, cx)
        });
    }

    pub(super) fn rename_history_session(
        &mut self,
        id: String,
        title: String,
        cx: &mut Context<Self>,
    ) {
        if self.closed_history_row(&id, cx).is_none() {
            self.toast_active(
                Toast::new(
                    "This closed session is no longer available in history.",
                    ToastVariant::Warning,
                )
                .title("Rename"),
                cx,
            );
            return;
        }
        self.sidebar.history.pending = true;
        self.sidebar.history.notice = Some("Renaming session…".into());
        cx.notify();
        let writes = SessionStore::writer_barrier();
        let worker = morpheus::assembly::agent_runtime().spawn(async move {
            use morpheus::server::LocalEditor;
            writes
                .await
                .map_err(|_| "Session writer stopped".to_owned())?;
            let workspace = std::env::current_dir().map_err(|error| error.to_string())?;
            let executable = std::env::current_exe().map_err(|error| error.to_string())?;
            let mut command = tokio::process::Command::new(executable);
            command.current_dir(workspace);
            let mut editor = LocalEditor::connect(command)
                .await
                .map_err(|error| error.to_string())?;
            let result = async {
                editor.open(&id).await?;
                editor.rename(&id, &title).await
            }
            .await;
            if let Err(error) = editor.shutdown().await {
                log::warn!("could not reap the session editor: {error}");
            }
            result.map_err(|error| error.to_string())
        });
        cx.spawn(async move |desktop, cx| {
            let result = worker
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = desktop.update(cx, |desktop, cx| {
                desktop.sidebar.history.pending = false;
                desktop.sidebar.history.notice = None;
                if let Err(error) = result {
                    desktop.toast_active(
                        Toast::new(
                            format!("Could not confirm the rename. {error}"),
                            ToastVariant::Warning,
                        )
                        .title("Rename"),
                        cx,
                    );
                }
                desktop.refresh_sidebar(true, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn confirm_history_delete(
        &mut self,
        id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sidebar.history.pending
            || (id.is_none() && !self.sidebar.history.catalog_complete())
        {
            return;
        }
        let Some(snapshot) = &self.sidebar.history.snapshot else {
            return;
        };
        let ids: Vec<_> = snapshot
            .rows
            .iter()
            .filter(|row| id.as_ref().is_none_or(|id| *id == row.session_id))
            .filter(|row| {
                !self
                    .chats
                    .iter()
                    .any(|chat| chat.read(cx).session_id() == row.session_id)
            })
            .map(|row| row.session_id.clone())
            .collect();
        if ids.is_empty() {
            self.toast_active(
                Toast::new(
                    "Close the session tabs before deleting them.",
                    ToastVariant::Warning,
                )
                .title("Delete")
                .duration(std::time::Duration::from_secs(4)),
                cx,
            );
            return;
        }

        self.show_dialog(window, cx, |cx| CommandDialog::delete_sessions(ids, cx));
    }

    pub(super) fn delete_history_sessions(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        self.sidebar.history.pending = true;
        self.sidebar.history.notice = Some("Deleting sessions…".into());
        cx.notify();
        let client = self.local_catalog.clone();
        let writes = SessionStore::writer_barrier();
        let worker = morpheus::assembly::agent_runtime().spawn(async move {
            let client = client?;
            writes
                .await
                .map_err(|_| "Session writer stopped".to_owned())?;
            client
                .delete_catalog_sessions(ids)
                .await
                .map_err(|error| error.to_string())
        });
        cx.spawn(async move |desktop, cx| {
            let result = worker.await.map_err(|error| error.to_string()).and_then(|result| result);
            let _ = desktop.update(cx, |desktop, cx| {
                desktop.sidebar.history.pending = false;
                desktop.sidebar.history.notice = None;
                let notice = match result {
                    Ok(summary) if summary.kept == 0 && summary.indeterminate == 0 => None,
                    Ok(summary) => {
                        let mut parts = Vec::new();
                        if summary.kept > 0 {
                            parts.push(format!(
                                "Kept {} sessions that are in use, linked to an agent pane, or could not be deleted.",
                                summary.kept
                            ));
                        }
                        if summary.indeterminate > 0 {
                            parts.push(format!(
                                "Could not confirm the outcome for {} sessions.",
                                summary.indeterminate
                            ));
                        }
                        Some(parts.join(" "))
                    }
                    Err(error) => {
                        log::warn!("could not confirm catalog deletion: {error}");
                        Some("Could not confirm all deletions. The session list is being refreshed.".into())
                    }
                };
                if let Some(notice) = notice {
                    desktop.toast_active(
                        Toast::new(notice, ToastVariant::Warning)
                            .title("Delete")
                            .duration(std::time::Duration::from_secs(8)),
                        cx,
                    );
                }
                desktop.refresh_sidebar(true, cx);
                cx.notify();
            });
        })
        .detach();
    }
}
