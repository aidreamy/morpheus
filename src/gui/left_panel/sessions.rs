use std::{path::PathBuf, sync::Arc, time::Instant};

use gpui::{Div, FontWeight, SharedString, div, prelude::*, px, uniform_list};
use morpheus::{
    server::CatalogSnapshot,
    session::{
        native_history::{self, Entry, Source},
        store::format_session_timestamp,
    },
};

use super::{control, empty, tooltip};
use crate::{app::Desktop, component::spinner::spinner, theme::Theme};

#[derive(Default)]
pub(crate) struct History {
    pub(crate) snapshot: Option<Arc<CatalogSnapshot>>,
    pub(crate) catalog_loading: bool,
    pub(crate) catalog_error: Option<String>,
    pub(crate) catalog_retry_at: Option<Instant>,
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

impl History {
    pub(crate) fn catalog_complete(&self) -> bool {
        !self.catalog_loading
            && self.catalog_error.is_none()
            && self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.unreadable_files == 0)
    }

    fn operation_notice(&self, theme: Theme) -> Option<Div> {
        let notice = self.notice.as_deref()?;
        if !self.pending {
            return Some(empty(theme, notice.to_owned()));
        }
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .mx(px(10.))
                .py(px(6.))
                .text_sm()
                .text_color(theme.muted)
                .child(spinner(theme.muted, 12.))
                .child(notice.to_owned()),
        )
    }

    fn catalog_status(&self, theme: Theme, cx: &mut Context<Desktop>) -> Option<Div> {
        if self.catalog_loading {
            return Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .mx(px(10.))
                    .py(px(6.))
                    .text_sm()
                    .text_color(theme.muted)
                    .child(spinner(theme.muted, 12.))
                    .child("Loading sessions…"),
            );
        }
        let notice = self.catalog_error.clone().or_else(|| {
            let count = self.snapshot.as_ref()?.unreadable_files;
            (count > 0).then(|| format!("{count} history files could not be fully read."))
        })?;
        Some(
            div()
                .flex()
                .flex_col()
                .mx(px(8.))
                .gap(px(4.))
                .child(empty(theme, notice))
                .child(
                    control(theme, "retry-local-history", "Retry").on_click(
                        cx.listener(|desktop, _, _, cx| desktop.refresh_sidebar(true, cx)),
                    ),
                ),
        )
    }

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
        let mut body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .children(self.catalog_status(theme, cx));
        let Some(snapshot) = &self.snapshot else {
            return body;
        };
        let total = snapshot.rows.len();
        if total == 0 {
            return body
                .when(self.catalog_complete(), |body| {
                    body.child(empty(theme, "No saved sessions in this project."))
                })
                .children(self.operation_notice(theme));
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
                        let desktop_rename = desktop.clone();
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
                                        let rename_id = row.session_id.clone();
                                        let session = row.session_id.clone();
                                        item.child(
                                            control(theme, "rename-session", "Rename").on_click(
                                                move |_, window, cx| {
                                                    let _ =
                                                        desktop_rename.update(cx, |desktop, cx| {
                                                            desktop.confirm_history_rename(
                                                                rename_id.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        });
                                                },
                                            ),
                                        )
                                        .child(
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
        body.children(self.operation_notice(theme)).child(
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
                .when(!pending && self.catalog_complete(), |footer| {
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
    fn bulk_actions_require_a_complete_idle_catalog() {
        let mut history = History::default();
        assert!(!history.catalog_complete());
        history.snapshot = Some(Arc::new(CatalogSnapshot {
            revision: 1,
            rows: Vec::new(),
            unreadable_files: 1,
        }));
        assert!(!history.catalog_complete());
        Arc::get_mut(history.snapshot.as_mut().unwrap())
            .unwrap()
            .unreadable_files = 0;
        assert!(history.catalog_complete());
        history.catalog_loading = true;
        assert!(!history.catalog_complete());
        history.catalog_loading = false;
        history.catalog_error = Some("Catalog unavailable".into());
        assert!(!history.catalog_complete());
    }
}
