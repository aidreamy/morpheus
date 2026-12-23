use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use gpui::{Div, FontWeight, SharedString, div, prelude::*, px, uniform_list};
use morpheus::session::{
    native_history::{self, Entry, Source},
    store::{SessionStore, SessionSummary, format_session_timestamp},
};

use super::{control, empty, tooltip};
use crate::{app::Desktop, theme::Theme};

#[derive(Default)]
pub(crate) struct History {
    pub(crate) snapshot: Option<Arc<Snapshot>>,
    pub(crate) source: Option<Source>,
    pub(crate) native: Option<NativeHistory>,
    pub(crate) pending: bool,
    pub(crate) notice: Option<String>,
}

pub(crate) struct NativeHistory {
    pub(crate) source: Source,
    pub(crate) workspace: PathBuf,
    pub(crate) rows: Option<Result<Arc<[Entry]>, String>>,
    pub(crate) diagnostics: Option<String>,
}

pub(crate) struct Snapshot {
    files: HashMap<OsString, Arc<HistoryFile>>,
    pub(crate) rows: Vec<Arc<SessionSummary>>,
    remote: Vec<SessionSummary>,
}

struct HistoryFile {
    stamp: Option<(SystemTime, u64)>,
    rows: Vec<Arc<SessionSummary>>,
}

impl Snapshot {
    pub(crate) fn load(directory: &Path, previous: Option<&Self>) -> Option<Arc<Self>> {
        let stamps: Vec<_> = fs::read_dir(directory)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
            .map(|entry| {
                let stamp = entry
                    .metadata()
                    .ok()
                    .and_then(|metadata| Some((metadata.modified().ok()?, metadata.len())));
                (entry.file_name(), stamp)
            })
            .collect();
        let cached = |name: &OsString, stamp: Option<(SystemTime, u64)>| {
            previous?
                .files
                .get(name)
                .filter(|file| stamp.is_some() && file.stamp == stamp)
        };
        let remote = morpheus::station::remote_rows();
        if previous.is_some_and(|snapshot| {
            snapshot.remote == remote
                && snapshot.files.len() == stamps.len()
                && stamps
                    .iter()
                    .all(|(name, stamp)| cached(name, *stamp).is_some())
        }) {
            return None;
        }

        let files: HashMap<_, _> = stamps
            .into_iter()
            .map(|(name, stamp)| {
                let file = cached(&name, stamp).cloned().unwrap_or_else(|| {
                    let rows = SessionStore::summarize_history_file(&directory.join(&name))
                        .filter(|row| Source::for_session_id(&row.session_id).is_none())
                        .map(Arc::new)
                        .collect();
                    Arc::new(HistoryFile { stamp, rows })
                });
                (name, file)
            })
            .collect();
        let mut rows: Vec<_> = files
            .values()
            .flat_map(|file| file.rows.iter().cloned())
            .collect();
        if !remote.is_empty() {
            for row in &mut rows {
                Arc::make_mut(row).title = morpheus::station::local_title(&row.title);
            }
            rows.extend(remote.iter().cloned().map(Arc::new));
            rows.sort_by(|a, b| morpheus::station::compare_rows(a, b));
        } else {
            rows.sort_by(|a, b| b.session_id.cmp(&a.session_id));
        }
        Some(Arc::new(Self {
            files,
            rows,
            remote,
        }))
    }
}

impl History {
    pub(crate) fn render(
        &self,
        theme: Theme,
        current: &str,
        opened: Vec<String>,
        cx: &mut Context<Desktop>,
    ) -> Div {
        if let Some(source) = self.source {
            return self.render_native(source, theme, current, opened, cx);
        }
        let mut body = div().flex().flex_col().flex_1().min_h_0();
        let Some(snapshot) = &self.snapshot else {
            return body.child(empty(theme, "Loading sessions…"));
        };
        let total = snapshot.rows.len();
        if total == 0 {
            return body
                .child(empty(theme, "No saved sessions in this project."))
                .children(
                    self.notice
                        .as_deref()
                        .map(|notice| empty(theme, notice.to_owned())),
                );
        }

        let snapshot = snapshot.clone();
        let desktop = cx.weak_entity();
        let current = current.to_owned();
        let pending = self.pending;
        body = body.child(
            uniform_list("session-history", total, move |range, _, _| {
                range
                    .map(|index| {
                        let row = &snapshot.rows[index];
                        let title = session_title(&row.title);
                        let selected = row.session_id == current;
                        let open = opened.contains(&row.session_id);
                        let session = row.session_id.clone();
                        let desktop_open = desktop.clone();
                        let desktop_delete = desktop.clone();
                        let title_tip = title.clone();
                        div()
                            .id(SharedString::from(row.session_id.clone()))
                            .h(px(51.))
                            .px(px(8.))
                            .py(px(2.))
                            .child(
                                div()
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .rounded(px(7.))
                                    .when(selected, |row| row.bg(theme.selected))
                                    .child(
                                        div()
                                            .id("open-session")
                                            .flex_1()
                                            .min_w_0()
                                            .h_full()
                                            .flex()
                                            .flex_col()
                                            .justify_center()
                                            .rounded(px(7.))
                                            .px(px(7.))
                                            .focusable()
                                            .tab_stop(true)
                                            .cursor_pointer()
                                            .hover(move |style| style.bg(theme.hover))
                                            .focus(move |style| style.bg(theme.focus))
                                            .tooltip(move |_, cx| {
                                                tooltip(theme, title_tip.clone(), cx)
                                            })
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(12.))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(10.))
                                                    .text_color(theme.muted)
                                                    .child(if open {
                                                        format!(
                                                            "Open · {}",
                                                            format_session_timestamp(
                                                                row.created_at
                                                            )
                                                        )
                                                    } else {
                                                        format_session_timestamp(row.created_at)
                                                    }),
                                            )
                                            .on_click(move |_, window, cx| {
                                                let _ = desktop_open.update(cx, |desktop, cx| {
                                                    desktop.open_history_session(
                                                        session.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                                    .when(
                                        !pending
                                            && !open
                                            && morpheus::station::split_key(&row.session_id)
                                                .is_none(),
                                        |item| {
                                            let session = row.session_id.clone();
                                            item.child(
                                                control(theme, "delete-session", "×")
                                                    .text_size(px(14.))
                                                    .tooltip(move |_, cx| {
                                                        tooltip(theme, "Delete session", cx)
                                                    })
                                                    .on_click(move |_, window, cx| {
                                                        let _ = desktop_delete.update(
                                                            cx,
                                                            |desktop, cx| {
                                                                desktop.confirm_history_delete(
                                                                    Some(session.clone()),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        );
                                                    }),
                                            )
                                        },
                                    ),
                            )
                    })
                    .collect::<Vec<_>>()
            })
            .flex_1()
            .min_h_0(),
        );
        body.children(
            self.notice
                .as_deref()
                .map(|notice| empty(theme, notice.to_owned())),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .flex_shrink_0()
                .mx(px(8.))
                .px(px(4.))
                .py(px(6.))
                .border_t_1()
                .border_color(theme.border)
                .text_color(theme.muted)
                .text_size(px(11.))
                .child(div().min_w_0().truncate().child(if total == 1 {
                    "1 session".into()
                } else {
                    format!("{total} sessions")
                }))
                .when(!pending, |footer| {
                    footer.child(
                        control(theme, "delete-project-history", "Delete closed").on_click(
                            cx.listener(|desktop, _, window, cx| {
                                desktop.confirm_history_delete(None, window, cx);
                            }),
                        ),
                    )
                }),
        )
    }

    fn render_native(
        &self,
        source: Source,
        theme: Theme,
        current: &str,
        opened: Vec<String>,
        cx: &mut Context<Desktop>,
    ) -> Div {
        let body = div().flex().flex_col().flex_1().min_h_0();
        let Some(history) = self
            .native
            .as_ref()
            .filter(|history| history.source == source)
        else {
            return body.child(empty(theme, "Loading sessions…"));
        };
        let diagnostics = || {
            history
                .diagnostics
                .as_deref()
                .map(|text| empty(theme, text.to_owned()))
        };
        let rows = match &history.rows {
            None => return body.child(empty(theme, "Loading sessions…")),
            Some(Err(error)) => return body.child(empty(theme, error.clone())),
            Some(Ok(rows)) if rows.is_empty() => {
                return body
                    .child(empty(theme, "No sessions in this workspace."))
                    .children(diagnostics());
            }
            Some(Ok(rows)) => rows.clone(),
        };

        let count = rows.len();
        let desktop = cx.weak_entity();
        let current = current.to_owned();
        body.child(
            uniform_list("native-session-history", count, move |range, _, _| {
                range
                    .map(|index| {
                        let entry = &rows[index];
                        let id = native_history::local_id(source, entry);
                        let selected = entry.id == current;
                        let open = opened.contains(&entry.id);
                        let date = format_session_timestamp(entry.updated_at);
                        let entry = entry.clone();
                        let desktop = desktop.clone();
                        div()
                            .id(SharedString::from(id))
                            .h(px(51.))
                            .px(px(8.))
                            .py(px(2.))
                            .child(
                                div()
                                    .id("open-native-session")
                                    .h_full()
                                    .flex()
                                    .flex_col()
                                    .justify_center()
                                    .rounded(px(7.))
                                    .px(px(7.))
                                    .focusable()
                                    .tab_stop(true)
                                    .cursor_pointer()
                                    .when(selected, |row| row.bg(theme.selected))
                                    .hover(move |style| style.bg(theme.hover))
                                    .focus(move |style| style.bg(theme.focus))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(session_title(&entry.title)),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(10.))
                                            .text_color(theme.muted)
                                            .child(if open {
                                                format!("Open · {date}")
                                            } else {
                                                date
                                            }),
                                    )
                                    .on_click(move |_, window, cx| {
                                        let _ = desktop.update(cx, |desktop, cx| {
                                            desktop.open_native_history_session(
                                                source,
                                                entry.clone(),
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                    })
                    .collect::<Vec<_>>()
            })
            .flex_1()
            .min_h_0(),
        )
        .children(diagnostics())
        .children(
            self.notice
                .as_deref()
                .map(|notice| empty(theme, notice.to_owned())),
        )
    }
}

fn session_title(title: &str) -> SharedString {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        "Untitled session".into()
    } else {
        title.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_history_excludes_native_projections() {
        let directory = tempfile::tempdir().unwrap();
        let data = r#"{"title":"History","title_generated":true,"created_at":0,"cwd":"."}"#;
        for id in ["1000", "native-opencode-1001", "native-kilo-1002"] {
            fs::write(directory.path().join(format!("session-{id}.jsonl")), data).unwrap();
        }
        let snapshot = Snapshot::load(directory.path(), None).unwrap();
        assert_eq!(snapshot.rows.len(), 1);
        assert_eq!(snapshot.rows[0].session_id, "1000");
    }

    #[test]
    fn refresh_reuses_unchanged_summaries_and_removes_deleted_files() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("session-1000.jsonl");
        let second = directory.path().join("session-2000.jsonl");
        let write = |path: &Path, title| {
            fs::write(
                path,
                serde_json::to_vec(&serde_json::json!({
                    "title": title,
                    "title_generated": true,
                    "created_at": 0,
                    "cwd": ".",
                }))
                .unwrap(),
            )
            .unwrap();
        };
        write(&first, "First");
        write(&second, "Second");
        let initial = Snapshot::load(directory.path(), None).unwrap();
        assert_eq!(initial.rows[0].session_id, "2000");
        assert!(Snapshot::load(directory.path(), Some(&initial)).is_none());

        write(&first, "Edited first");
        let updated = Snapshot::load(directory.path(), Some(&initial)).unwrap();
        assert!(Arc::ptr_eq(&updated.rows[0], &initial.rows[0]));
        assert_eq!(updated.rows[1].title, "Edited first");

        fs::remove_file(&second).unwrap();
        let removed = Snapshot::load(directory.path(), Some(&updated)).unwrap();
        assert_eq!(removed.rows.len(), 1);
        assert!(Arc::ptr_eq(&removed.rows[0], &updated.rows[1]));
    }
}
