use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui::{
    Div, Hsla, SharedString, UniformListScrollHandle, div, prelude::*, px, rgb, uniform_list,
};
use morpheus::project::{
    explorer_status::{GitFileStatus, GitWatcher, LspFileStatus, StatusIndex},
    file_tree::ExplorerEntry,
};

use super::{empty, tooltip};
use crate::{app::Desktop, theme::Theme};

pub(crate) type Tree = Result<Arc<[ExplorerEntry]>, String>;

#[derive(Default)]
pub(crate) struct Explorer {
    pub(crate) root: PathBuf,
    pub(crate) expanded: HashSet<PathBuf>,
    pub(crate) tree: Option<Tree>,
    pub(crate) watcher: Option<GitWatcher>,
    pub(crate) statuses: Arc<StatusIndex>,
    pub(crate) notice: Option<String>,
    scroll: UniformListScrollHandle,
}

impl Explorer {
    pub(crate) fn render(&self, theme: Theme, cwd: &str, cx: &mut Context<Desktop>) -> Div {
        let path = Path::new(cwd);
        let project = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let full_path = SharedString::from(cwd.to_owned());
        let body = div().flex().flex_col().flex_1().min_h_0().child(
            div()
                .id("explorer-directory")
                .mx(px(8.))
                .mb(px(6.))
                .px(px(7.))
                .py(px(5.))
                .rounded(px(5.))
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .bg(theme.surface)
                .text_size(px(11.))
                .text_color(theme.muted)
                .tooltip(move |_, cx| tooltip(theme, full_path.clone(), cx))
                .child(project),
        );
        if path != self.root {
            return body.child(empty(theme, "Loading files…"));
        }
        let rows = match &self.tree {
            None => return body.child(empty(theme, "Loading files…")),
            Some(Err(error)) => return body.child(empty(theme, error.clone())),
            Some(Ok(rows)) if rows.is_empty() => {
                return body.child(empty(theme, "This folder is empty."));
            }
            Some(Ok(rows)) => rows.clone(),
        };
        let desktop = cx.weak_entity();
        let statuses = self.statuses.clone();
        body.child(
            uniform_list("project-tree", rows.len(), move |range, _, _| {
                range
                    .map(|index| {
                        let row = &rows[index];
                        let path = row.path.clone();
                        let is_dir = row.is_dir;
                        let status = statuses.entry_status(&path, is_dir);
                        let name = path
                            .file_name()
                            .unwrap_or(path.as_os_str())
                            .to_string_lossy()
                            .into_owned();
                        let tip = SharedString::from(path.to_string_lossy().into_owned());
                        let desktop = desktop.clone();
                        div()
                            .id(Arc::<Path>::from(path.clone()))
                            .h(px(26.))
                            .px(px(7.))
                            .child(
                                div()
                                    .id("tree-entry")
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .pl(px((row.depth.min(8) * 10 + 5) as f32))
                                    .pr(px(5.))
                                    .rounded(px(5.))
                                    .text_size(px(12.))
                                    .focusable()
                                    .tab_stop(true)
                                    .cursor_pointer()
                                    .hover(move |style| style.bg(theme.hover))
                                    .focus(move |style| style.bg(theme.focus))
                                    .tooltip(move |_, cx| tooltip(theme, tip.clone(), cx))
                                    .child(
                                        div()
                                            .w(px(9.))
                                            .flex_shrink_0()
                                            .text_center()
                                            .text_color(theme.muted)
                                            .child(match (is_dir, row.expanded) {
                                                (true, true) => "⌄",
                                                (true, false) => "›",
                                                _ => "·",
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(if is_dir {
                                                theme.text
                                            } else {
                                                status
                                                    .git
                                                    .map_or(theme.muted, |git| git_marker(git).1)
                                            })
                                            .child(name),
                                    )
                                    .children(status.git.filter(|_| is_dir).map(|git| {
                                        let (label, color) = git_marker(git);
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(10.))
                                            .text_color(color)
                                            .child(label)
                                    }))
                                    .children(status.lsp.map(|lsp| {
                                        let (label, color) = match lsp {
                                            LspFileStatus::Error => ("×", rgb(0xe89191)),
                                            LspFileStatus::Warning => ("!", rgb(0xddbd7c)),
                                        };
                                        div().flex_shrink_0().text_color(color).child(label)
                                    }))
                                    .on_click(move |_, _, cx| {
                                        let _ = desktop.update(cx, |desktop, cx| {
                                            desktop.activate_tree_entry(path.clone(), is_dir, cx);
                                        });
                                    }),
                            )
                    })
                    .collect::<Vec<_>>()
            })
            .track_scroll(self.scroll.clone())
            .flex_1()
            .min_h_0(),
        )
        .children(
            self.notice
                .as_deref()
                .map(|notice| empty(theme, notice.to_owned())),
        )
    }
}

fn git_marker(status: GitFileStatus) -> (&'static str, Hsla) {
    match status {
        GitFileStatus::Added => ("+", rgb(0x8dca9c).into()),
        GitFileStatus::Modified => ("M", rgb(0xddbd7c).into()),
        GitFileStatus::Deleted => ("−", rgb(0xe89191).into()),
    }
}
