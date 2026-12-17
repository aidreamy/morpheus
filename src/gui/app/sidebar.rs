use std::{path::PathBuf, sync::Arc};

use gpui::{Context, Pixels, Task, Window, prelude::*};
use morpheus::{
    project::{explorer_status::GitWatcher, file_tree::read_tree},
    session::store::SessionStore,
    usage::UsagePeriod,
};

use super::Desktop;
use crate::{
    component::toast::{Toast, ToastVariant},
    left_panel::{Mode, dashboard, file_explorer, sessions},
    routes::session::Chat,
    ui::command_dialog::CommandDialog,
};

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
        let task = match self.sidebar.mode {
            Mode::History => self.refresh_history(force, cx),
            Mode::Explorer => self.refresh_explorer(cx),
            Mode::Dashboard => self.refresh_usage(force, cx),
        };
        self.sidebar.refresh = Some(task);
    }

    fn refresh_history(&self, force: bool, cx: &mut Context<Self>) -> Task<()> {
        let previous = self.sidebar.history.snapshot.clone().filter(|_| !force);
        let store = self.session_store.clone();
        let worker = cx.background_spawn(async move {
            sessions::Snapshot::load(store.sessions_dir(), previous.as_deref())
        });
        cx.spawn(async move |desktop, cx| {
            let snapshot = worker.await;
            let _ = desktop.update(cx, |desktop, cx| {
                desktop.sidebar.refresh = None;
                if let Some(snapshot) = snapshot {
                    desktop.sidebar.history.snapshot = Some(snapshot);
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

        self.sidebar.history.pending = true;
        self.sidebar.history.notice = Some("Opening session…".into());
        cx.notify();
        let worker = cx.background_spawn(async move {
            let store = SessionStore::new();
            if !store.try_lock_session(&id) {
                return Err("This session is open elsewhere.");
            }
            let (session, context) = store
                .load_session_with_context(&id)
                .ok_or("This session is no longer available.")?;
            Ok((store, session, context))
        });
        cx.spawn_in(window, async move |desktop, cx| {
            let result = worker.await;
            let _ = cx.update(|window, cx| {
                let _ = desktop.update(cx, |desktop, cx| {
                    desktop.sidebar.history.pending = false;
                    desktop.sidebar.history.notice = None;
                    match result {
                        Ok((store, session, context)) => {
                            let config = desktop.config.clone();
                            let chat =
                                cx.new(|cx| Chat::resume(config, store, session, context, cx));
                            desktop.add_chat(chat, cx);
                            desktop.activate(desktop.chats.len() - 1, window, cx);
                        }
                        Err(error) => desktop.toast_active(
                            Toast::new(error, ToastVariant::Warning)
                                .title("Switch session")
                                .duration(std::time::Duration::from_secs(4)),
                            cx,
                        ),
                    }
                    cx.notify();
                });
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
        if self.sidebar.history.pending {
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
        let worker = cx.background_spawn(async move { delete_sessions(ids) });
        cx.spawn(async move |desktop, cx| {
            let skipped = worker.await;
            let _ = desktop.update(cx, |desktop, cx| {
                desktop.sidebar.history.pending = false;
                desktop.sidebar.history.notice = None;
                if skipped > 0 {
                    desktop.toast_active(
                        Toast::new(
                            format!(
                                "Kept {skipped} sessions that are in use, linked to an agent \
                                 pane, or could not be deleted."
                            ),
                            ToastVariant::Warning,
                        )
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

fn delete_sessions(mut ids: Vec<String>) -> usize {
    let store = SessionStore::new();
    let mut failed = 0;
    loop {
        let linked = store.linked_agents_pane_sessions();
        let total = ids.len();
        ids.retain(|id| {
            if linked.contains(id) {
                // A parent deleted during this pass may release this pane.
                return true;
            }
            if !store.try_lock_session(id) {
                failed += 1;
            } else {
                if !store.delete_session(id) {
                    failed += 1;
                }
                store.release_session_lock(id);
            }
            false
        });
        if ids.is_empty() || ids.len() == total {
            return failed + ids.len();
        }
    }
}
