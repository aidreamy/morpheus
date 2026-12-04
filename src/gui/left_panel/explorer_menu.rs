//! Explorer right-click menu: the file-specific adapter over the generic
//! [`ContextMenu`] component.
//!
//! It owns only what the popup must know to exist: the clicked entry, its
//! project root, the focus to restore on close, and the item list with the
//! action each row maps to. Running an action needs the App (clipboard,
//! dialog, explorer refresh), so the adapter never executes anything itself.

use std::path::{Path, PathBuf};

use gpui::{FocusHandle, Pixels, Point};

use crate::component::context_menu::{ContextMenu, ContextMenuItem};

/// What picking a row in the explorer menu does. The App resolves it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileMenuAction {
    /// Open the file in the system editor.
    OpenInEditor,
    /// Copy the path relative to the project root.
    CopyRelativePath,
    /// Copy the absolute path.
    CopyAbsolutePath,
    /// Register the entry in the project's `.gitignore`.
    AddToGitignore,
    /// Delete the file or the whole directory tree.
    Delete,
}

/// An open explorer menu bound to one tree entry.
#[derive(Debug, Clone)]
pub(crate) struct ExplorerMenu {
    pub(crate) menu: ContextMenu<FileMenuAction>,
    /// Project root the entry belongs to (`Copy relative path` and
    /// `.gitignore` are resolved against it).
    pub(crate) root: PathBuf,
    /// The right-clicked entry.
    pub(crate) path: PathBuf,
    pub(crate) is_dir: bool,
    /// Focus to hand back when the menu closes.
    pub(crate) previous_focus: Option<FocusHandle>,
}

impl ExplorerMenu {
    /// Build the menu for `path`, opened at the clicked window position.
    pub(crate) fn new(
        root: &Path,
        path: &Path,
        is_dir: bool,
        anchor: Point<Pixels>,
        previous_focus: Option<FocusHandle>,
    ) -> Self {
        let mut items = Vec::with_capacity(5);
        if !is_dir {
            items.push(ContextMenuItem::new(
                "Open in editor",
                FileMenuAction::OpenInEditor,
            ));
        }
        items.push(ContextMenuItem::new(
            "Copy relative path",
            FileMenuAction::CopyRelativePath,
        ));
        items.push(ContextMenuItem::new(
            "Copy absolute path",
            FileMenuAction::CopyAbsolutePath,
        ));
        items.push(ContextMenuItem::new(
            "Add to .gitignore",
            FileMenuAction::AddToGitignore,
        ));
        items.push(
            ContextMenuItem::new("Delete", FileMenuAction::Delete)
                .danger()
                .separated(),
        );
        Self {
            menu: ContextMenu::new(items, anchor),
            root: root.to_path_buf(),
            path: path.to_path_buf(),
            is_dir,
            previous_focus,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;

    fn menu(is_dir: bool) -> ExplorerMenu {
        ExplorerMenu::new(
            Path::new("/project"),
            Path::new("/project/src/main.rs"),
            is_dir,
            Point {
                x: px(10.),
                y: px(10.),
            },
            None,
        )
    }

    #[test]
    fn files_offer_an_open_action_but_directories_do_not() {
        let file = menu(false);
        assert_eq!(file.menu.items()[0].action, FileMenuAction::OpenInEditor);
        let dir = menu(true);
        assert_eq!(dir.menu.items()[0].action, FileMenuAction::CopyRelativePath);
    }

    #[test]
    fn delete_is_last_dangerous_and_separated() {
        let menu = menu(false);
        let delete = menu.menu.items().last().unwrap();
        assert_eq!(delete.action, FileMenuAction::Delete);
        assert!(delete.danger);
        assert!(delete.separator_before);
    }
}
