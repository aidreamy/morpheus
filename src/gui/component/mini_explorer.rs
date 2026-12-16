//! A miniature directory explorer: back/forward history, a direct path field
//! and similarity search over the current folder's subdirectories.
//!
//! It is a standalone panel that reports the chosen directory through
//! [`ExplorerEvent`], so any surface needing "pick a folder" can reuse it
//! without knowing what the folder is for.

use std::path::{Path, PathBuf};

use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, ScrollHandle, Subscription, Window, div,
    prelude::*, px,
};

use super::prompt::{Prompt, Submitted};
use crate::{
    keymap::Cancel,
    theme::{self, Theme},
    ui::button,
};

/// What the explorer asks its owner to do.
#[derive(Clone, Debug)]
pub(crate) enum ExplorerEvent {
    /// The user confirmed a directory.
    Picked(PathBuf),
    /// The user closed the explorer without picking.
    Dismissed,
}

impl EventEmitter<ExplorerEvent> for MiniExplorer {}

pub(crate) struct MiniExplorer {
    current: PathBuf,
    /// The trail of directories, in order. It opens on the ancestors of the
    /// starting folder, so going back already leaves it (no jump to home).
    history: Vec<PathBuf>,
    /// Index of `current` inside `history`, for back/forward.
    cursor: usize,
    query: Entity<Prompt>,
    _submitted: Subscription,
    _changed: Subscription,
    /// The current folder's subdirectories, alphabetically.
    dirs: Vec<PathBuf>,
    /// Indices into `dirs` that match the query, best first.
    visible: Vec<usize>,
    selected: usize,
    feedback: Option<String>,
    scroll: ScrollHandle,
    focus: FocusHandle,
}

impl MiniExplorer {
    pub(crate) fn new(start: PathBuf, cx: &mut Context<Self>) -> Self {
        let current = std::fs::canonicalize(&start).unwrap_or(start);
        let query =
            cx.new(|cx| Prompt::field("Type a path or search a folder", String::new(), false, cx));
        let submitted = cx.subscribe(&query, |explorer, _, Submitted(text, _), cx| {
            explorer.submit(&text, cx);
        });
        let changed = cx.observe(&query, |explorer, _, cx| explorer.refilter(cx));
        // The starting folder is the last stop of a trail that begins at the
        // file-system root, so back/forward can step out of it immediately.
        let mut history: Vec<PathBuf> = current
            .ancestors()
            .filter(|path| !path.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .collect();
        history.reverse();
        let cursor = history.len().saturating_sub(1);
        let mut explorer = Self {
            history,
            current,
            cursor,
            query,
            _submitted: submitted,
            _changed: changed,
            dirs: Vec::new(),
            visible: Vec::new(),
            selected: 0,
            feedback: None,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
        };
        explorer.reload(cx);
        explorer
    }

    pub(crate) fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        self.query.read(cx).focus_handle(cx)
    }

    fn pick(&self, cx: &mut Context<Self>) {
        cx.emit(ExplorerEvent::Picked(self.current.clone()));
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.dirs.clear();
        match std::fs::read_dir(&self.current) {
            Ok(entries) => {
                self.dirs = entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.is_dir())
                    .collect();
                self.dirs
                    .sort_by_cached_key(|path| name_of(path).to_lowercase());
                self.feedback = None;
            }
            Err(error) => {
                self.feedback = Some(format!("Cannot read {}: {error}", self.current.display()));
            }
        }
        self.scroll.scroll_to_item(0);
        self.refilter(cx);
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value().trim().to_owned();
        let mut scored: Vec<(i32, usize)> = self
            .dirs
            .iter()
            .enumerate()
            .filter_map(|(index, path)| {
                similarity(&query, &name_of(path)).map(|score| (score, index))
            })
            .collect();
        scored.sort_by_cached_key(|(score, index)| {
            (
                std::cmp::Reverse(*score),
                name_of(&self.dirs[*index]).to_lowercase(),
            )
        });
        self.visible = scored.into_iter().map(|(_, index)| index).collect();
        self.selected = 0;
        self.scroll.scroll_to_item(0);
        cx.notify();
    }

    /// The field's Enter: a path jumps there directly; a plain name whose
    /// best fuzzy match is a folder jumps into that folder.
    fn submit(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = text.trim();
        if text.is_empty() {
            self.pick(cx);
            return;
        }
        if let Ok(path) = morpheus::agent_cwd::resolve(text, &self.current) {
            self.navigate(path, cx);
            return;
        }
        if !text.contains(['/', '\\'])
            && let Some(path) = self.visible.first().map(|index| self.dirs[*index].clone())
        {
            self.navigate(path, cx);
            return;
        }
        self.feedback = Some(format!("No folder matches “{text}”."));
        cx.notify();
    }

    fn navigate(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if path == self.current || !path.is_dir() {
            return;
        }
        self.history.truncate(self.cursor + 1);
        self.history.push(path.clone());
        self.cursor = self.history.len() - 1;
        self.current = path;
        self.query
            .update(cx, |query, cx| query.set_text(String::new(), cx));
        self.reload(cx);
    }

    fn step(&mut self, back: bool, cx: &mut Context<Self>) {
        let next = if back {
            self.cursor.checked_sub(1)
        } else {
            Some(self.cursor + 1).filter(|next| *next < self.history.len())
        };
        let Some(next) = next else {
            return;
        };
        self.cursor = next;
        self.current = self.history[next].clone();
        self.query
            .update(cx, |query, cx| query.set_text(String::new(), cx));
        self.reload(cx);
    }

    fn parent(&mut self, cx: &mut Context<Self>) {
        if let Some(parent) = self.current.parent() {
            self.navigate(parent.to_path_buf(), cx);
        }
    }
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Case-insensitive subsequence score. `None` means the name does not contain
/// the query's letters in order; closer, more contiguous matches score higher
/// so the intended folder floats to the top.
fn similarity(query: &str, name: &str) -> Option<i32> {
    let query: Vec<char> = query.to_lowercase().chars().collect();
    if query.is_empty() {
        return Some(0);
    }
    let name = name.to_lowercase();
    let mut score = 0;
    let mut matched = 0;
    let mut last: Option<usize> = None;
    for (index, character) in name.chars().enumerate() {
        if matched < query.len() && character == query[matched] {
            score += 100 - last.map_or(0, |last| (index - last - 1) as i32 * 5);
            last = Some(index);
            matched += 1;
        }
    }
    (matched == query.len()).then_some(score)
}

impl Render for MiniExplorer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *theme::current(cx);
        let can_back = self.cursor > 0;
        let can_forward = self.cursor + 1 < self.history.len();
        let can_parent = self.current.parent().is_some();
        let rows = self
            .visible
            .iter()
            .enumerate()
            .map(|(position, index)| {
                let path = self.dirs[*index].clone();
                let selected = position == self.selected;
                div()
                    .id(("explorer-entry", position))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .text_size(px(13.))
                    .cursor_pointer()
                    .when(selected, |row| row.bg(theme.selected))
                    .hover(|row| row.bg(theme.hover))
                    .child(div().min_w_0().truncate().child(name_of(&path)))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |explorer, _, _, cx| {
                            explorer.selected = position;
                            explorer.navigate(path.clone(), cx);
                        }),
                    )
            })
            .collect::<Vec<_>>();

        div()
            .id("mini-explorer")
            .track_focus(&self.focus)
            .occlude()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(440.))
            .max_h_full()
            .gap(px(10.))
            .p(px(14.))
            .rounded(px(12.))
            .border_1()
            .border_color(theme.menu_border)
            .bg(theme.menu)
            .shadow_md()
            .on_action(cx.listener(|_, _: &Cancel, _, cx| {
                cx.stop_propagation();
                cx.emit(ExplorerEvent::Dismissed);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        button(&theme, "explorer-back", "←")
                            .when(can_back, |button| {
                                button.on_click(cx.listener(|explorer, _, _, cx| {
                                    explorer.step(true, cx);
                                }))
                            })
                            .when(!can_back, |button| button.text_color(theme.muted)),
                    )
                    .child(
                        button(&theme, "explorer-forward", "→")
                            .when(can_forward, |button| {
                                button.on_click(cx.listener(|explorer, _, _, cx| {
                                    explorer.step(false, cx);
                                }))
                            })
                            .when(!can_forward, |button| button.text_color(theme.muted)),
                    )
                    .child(
                        button(&theme, "explorer-up", "↑")
                            .when(can_parent, |button| {
                                button.on_click(cx.listener(|explorer, _, _, cx| {
                                    explorer.parent(cx);
                                }))
                            })
                            .when(!can_parent, |button| button.text_color(theme.muted)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .child(morpheus::agent_cwd::display(&self.current)),
                    ),
            )
            .child(self.query.clone())
            .child(
                div()
                    .id("explorer-folders")
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .min_h(px(24.))
                    .max_h(px(240.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows)
                    .when(self.visible.is_empty(), |list| {
                        list.child(
                            div()
                                .px(px(10.))
                                .py(px(6.))
                                .text_size(px(12.))
                                .text_color(theme.muted)
                                .child("No folder matches - type a path and press Enter."),
                        )
                    }),
            )
            .children(
                self.feedback
                    .clone()
                    .map(|feedback| hint(&theme, feedback).text_color(theme.text)),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(&theme, "explorer-cancel", "Cancel").on_click(cx.listener(
                            |_, _, _, cx| {
                                cx.emit(ExplorerEvent::Dismissed);
                            },
                        )),
                    )
                    .child(
                        button(&theme, "explorer-pick", "Use this folder")
                            .bg(theme.selected)
                            .on_click(cx.listener(|explorer, _, _, cx| {
                                explorer.pick(cx);
                            })),
                    ),
            )
    }
}

fn hint(theme: &Theme, text: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .text_size(px(11.))
        .text_color(theme.muted)
        .child(text.into())
}

#[cfg(test)]
mod tests {
    use super::similarity;

    #[test]
    fn similarity_matches_subsequences_and_rejects_strangers() {
        assert_eq!(similarity("", "morpheus"), Some(0));
        assert!(similarity("mrp", "morpheus").is_some());
        assert!(similarity("MORP", "morpheus").is_some());
        assert_eq!(similarity("mz", "morpheus"), None);
        // Contiguous prefixes beat scattered letters.
        assert!(similarity("src", "src").unwrap() > similarity("src", "s-r-c").unwrap());
    }
}
