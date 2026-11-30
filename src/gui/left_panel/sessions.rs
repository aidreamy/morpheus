use std::{fs, sync::Arc, time::SystemTime};

use gpui::{Div, FontWeight, SharedString, div, prelude::*, px, uniform_list};
use morpheus::session::store::{SessionStore, SessionSummary, format_session_timestamp};

use super::{control, empty, tooltip};
use crate::{app::Desktop, theme::Theme};

#[derive(Default)]
pub(crate) struct History {
    pub(crate) snapshot: Option<Arc<Snapshot>>,
    pub(crate) pending: bool,
    pub(crate) notice: Option<String>,
}

pub(crate) struct Snapshot {
    stamps: Vec<(std::ffi::OsString, SystemTime, u64)>,
    pub(crate) rows: Vec<SessionSummary>,
}

impl Snapshot {
    pub(crate) fn load(store: &SessionStore, previous: Option<&Self>) -> Option<Arc<Self>> {
        let mut stamps: Vec<_> = fs::read_dir(store.sessions_dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
            .filter_map(|entry| {
                let metadata = entry.metadata().ok()?;
                Some((entry.file_name(), metadata.modified().ok()?, metadata.len()))
            })
            .collect();
        stamps.sort_unstable();
        if previous.is_some_and(|snapshot| snapshot.stamps == stamps) {
            return None;
        }
        let rows = store.list_sessions();
        Some(Arc::new(Self { stamps, rows }))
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
                        let title: SharedString = if row.title.trim().is_empty() {
                            "Untitled session".into()
                        } else {
                            row.title
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" ")
                                .into()
                        };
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
                                    .when(!pending && !open, |item| {
                                        let session = row.session_id.clone();
                                        item.child(
                                            control(theme, "delete-session", "×")
                                                .text_size(px(14.))
                                                .tooltip(move |_, cx| {
                                                    tooltip(theme, "Delete session", cx)
                                                })
                                                .on_click(move |_, window, cx| {
                                                    let _ =
                                                        desktop_delete.update(cx, |desktop, cx| {
                                                            desktop.confirm_history_delete(
                                                                Some(session.clone()),
                                                                window,
                                                                cx,
                                                            );
                                                        });
                                                }),
                                        )
                                    }),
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
}
