mod icons;

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui::{
    Div, FontWeight, Hsla, MouseButton, MouseDownEvent, Pixels, SharedString, Stateful,
    UniformListScrollHandle, WeakEntity, div, prelude::*, px, rgb, uniform_list,
};
use morpheus::project::{
    explorer_status::{EntryStatus, GitFileStatus, GitWatcher, LspFileStatus, StatusIndex},
    file_tree::ExplorerEntry,
};

use self::icons::{Glyph, disclosure};
use super::{empty, tooltip};
use crate::{
    app::Desktop,
    theme::{self, Theme},
};

const INDENT_STEP: f32 = 14.;
const ROW_PADDING: f32 = 5.;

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
    pub(crate) fn render(
        &self,
        theme: Theme,
        width: Pixels,
        cwd: &str,
        cx: &mut Context<Desktop>,
    ) -> Div {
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
                .py(px(6.))
                .rounded(px(5.))
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(7.))
                .bg(theme.surface)
                .border_1()
                .border_color(theme.border)
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .tooltip(move |_, cx| tooltip(theme, full_path.clone(), cx))
                .child(Glyph::OpenFolder.render(theme))
                .child(div().flex_1().min_w_0().truncate().child(project)),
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
        // Keep the icon and filename visible in deeply nested rows.
        let max_depth = ((f32::from(width) - 112.) / INDENT_STEP).clamp(1., 14.) as usize;
        body.child(
            uniform_list("project-tree", rows.len(), move |range, _, _| {
                range
                    .map(|index| {
                        let entry = &rows[index];
                        let status = statuses.entry_status(&entry.path, entry.is_dir);
                        render_entry(theme, entry, status, max_depth, desktop.clone())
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

fn render_entry(
    theme: Theme,
    entry: &ExplorerEntry,
    status: EntryStatus,
    max_depth: usize,
    desktop: WeakEntity<Desktop>,
) -> Stateful<Div> {
    let path = entry.path.clone();
    let is_dir = entry.is_dir;
    let depth = entry.depth.min(max_depth);
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned();
    let tip = SharedString::from(path.to_string_lossy().into_owned());
    let glyph = match (is_dir, entry.expanded) {
        (true, true) => Glyph::OpenFolder,
        (true, false) => Glyph::Folder,
        _ => Glyph::file(&name),
    };
    let git = status.git.map(|status| git_marker(status, &theme));
    let name_color = if is_dir {
        theme.text
    } else {
        git.map_or(theme.muted, |(_, color)| color)
    };

    div()
        .id(Arc::<Path>::from(path.clone()))
        .h(px(26.))
        .px(px(6.))
        .child(
            div()
                .id("tree-entry")
                .relative()
                .h_full()
                .flex()
                .items_center()
                .gap(px(5.))
                .pl(px(ROW_PADDING + depth as f32 * INDENT_STEP))
                .pr(px(6.))
                .rounded(px(4.))
                .text_size(px(12.))
                .focusable()
                .tab_stop(true)
                .cursor_pointer()
                .hover(move |style| style.bg(theme.hover))
                .focus(move |style| style.bg(theme.selected))
                .tooltip(move |_, cx| tooltip(theme, tip.clone(), cx))
                .children((0..depth).map(|level| {
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(ROW_PADDING + 6. + level as f32 * INDENT_STEP))
                        .w(px(1.))
                        .bg(theme.muted.opacity(0.20))
                }))
                .child(
                    div()
                        .w(px(12.))
                        .flex_shrink_0()
                        .children(is_dir.then(|| disclosure(entry.expanded, theme.muted))),
                )
                .child(glyph.render(theme))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(name_color)
                        .child(name),
                )
                .children(git.map(|(label, color)| status_marker(label, color)))
                .children(status.lsp.map(|lsp| match lsp {
                    LspFileStatus::Error => {
                        status_marker("×", theme::semantic_color(rgb(0xe89191).into(), &theme))
                    }
                    LspFileStatus::Warning => {
                        status_marker("!", theme::semantic_color(rgb(0xddbd7c).into(), &theme))
                    }
                }))
                .on_mouse_down(MouseButton::Right, {
                    let path = path.clone();
                    let desktop = desktop.clone();
                    move |event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        let position = event.position;
                        let _ = desktop.update(cx, |desktop, cx| {
                            desktop.open_explorer_menu(
                                path.clone(),
                                is_dir,
                                position,
                                window,
                                cx,
                            );
                        });
                    }
                })
                .on_click(move |_, _, cx| {
                    let _ = desktop.update(cx, |desktop, cx| {
                        desktop.activate_tree_entry(path.clone(), is_dir, cx);
                    });
                }),
        )
}

fn status_marker(label: &'static str, color: Hsla) -> Div {
    div()
        .flex_shrink_0()
        .min_w(px(9.))
        .text_center()
        .text_size(px(10.))
        .text_color(color)
        .child(label)
}

fn git_marker(status: GitFileStatus, theme: &Theme) -> (&'static str, Hsla) {
    let (label, color) = match status {
        GitFileStatus::Added => ("+", rgb(0x8dca9c).into()),
        GitFileStatus::Modified => ("M", rgb(0xddbd7c).into()),
        GitFileStatus::Deleted => ("−", rgb(0xe89191).into()),
    };
    (label, theme::semantic_color(color, theme))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_and_lsp_colors_are_visible_in_every_theme() {
        for name in morpheus::theme::ThemeRegistry::new().names() {
            let theme = theme::named(name).unwrap();
            let colors = [
                git_marker(GitFileStatus::Added, &theme).1,
                git_marker(GitFileStatus::Modified, &theme).1,
                git_marker(GitFileStatus::Deleted, &theme).1,
                theme::semantic_color(rgb(0xe89191).into(), &theme),
                theme::semantic_color(rgb(0xddbd7c).into(), &theme),
            ];
            for color in colors {
                for bg in [theme.panel, theme.surface, theme.hover, theme.selected] {
                    assert!(
                        theme::contrast_hsla(color, bg) >= 4.49,
                        "{name}: {color:?} on {bg:?}"
                    );
                }
            }
        }
    }
}
