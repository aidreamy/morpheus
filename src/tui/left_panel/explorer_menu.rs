//! Explorer right-click menu: the file-specific adapter over the generic
//! [`ContextMenu`] component.
//!
//! It owns only what the popup must know to exist: the clicked entry, its
//! project root, and the item list with the action each row maps to. Running
//! an action needs the App (clipboard, toast, confirm dialog, explorer
//! refresh), so the adapter never executes anything itself.

use std::path::{Path, PathBuf};

use crate::component::context_menu::{ContextMenu, ContextMenuItem};

/// What picking a row in the explorer menu does. The App resolves it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileMenuAction {
    /// Open the file in the configured terminal editor.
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
pub struct ExplorerMenu {
    pub menu: ContextMenu<FileMenuAction>,
    /// Project root the entry belongs to (`Copy relative path` and
    /// `.gitignore` are resolved against it).
    pub root: PathBuf,
    /// The right-clicked entry.
    pub path: PathBuf,
    pub is_dir: bool,
}

impl ExplorerMenu {
    /// Build the menu for `path`, opened at the clicked screen cell.
    pub fn new(root: &Path, path: &Path, is_dir: bool, anchor: (u16, u16)) -> Self {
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
        }
    }
}
