//! App-side behavior of the explorer's right-click menu.
//!
//! The popup component owns its geometry and the adapter
//! ([`crate::left_panel::explorer_menu`]) owns the item list; this module
//! bridges the two to the App: it opens the menu on a right-clicked row,
//! routes keys/mouse while it is up, and performs the chosen action. File
//! operations themselves live in [`morpheus::project::file_actions`].
//!
//! The menu is a light popup, NOT a modal: it sits below the dialog stack
//! (`modal_box_open` / the question and permission boxes close it), and an
//! unrelated key closes it and continues to its normal handler.

use std::path::Path;

use crossterm::event::KeyCode;
use morpheus::project::file_actions::{self, GitignoreOutcome};
use morpheus_tui::core::types::{MouseButton, MouseEvent, MouseEventType};

use super::{App, PendingSessionDelete};
use crate::component::context_menu::ContextMenuOutcome;
use crate::left_panel::explorer_menu::{ExplorerMenu, FileMenuAction};
use crate::ui::dialogs::DialogType;
use crate::ui::toast::{ToastOptions, ToastVariant};
use crate::util::selection;

impl App {
    /// Open the menu for a right-clicked tree entry, positioned at the click.
    pub(super) fn open_explorer_menu(
        &mut self,
        root: std::path::PathBuf,
        path: std::path::PathBuf,
        is_dir: bool,
        anchor: (u16, u16),
    ) {
        self.explorer_menu = Some(ExplorerMenu::new(&root, &path, is_dir, anchor));
    }

    /// Returns `true` when the menu consumed the key. A key the menu does not
    /// use closes it and falls through to the normal dispatch.
    pub(super) fn handle_explorer_menu_key(&mut self, key: KeyCode) -> bool {
        let outcome = match self.explorer_menu.as_mut() {
            Some(menu) => menu.menu.handle_key(key),
            None => return false,
        };
        match outcome {
            ContextMenuOutcome::Consumed => true,
            ContextMenuOutcome::Dismissed => {
                self.explorer_menu = None;
                true
            }
            ContextMenuOutcome::Unhandled => {
                self.explorer_menu = None;
                false
            }
            ContextMenuOutcome::Selected(action) => {
                if let Some(menu) = self.explorer_menu.take() {
                    self.apply_file_menu_action(&menu, action);
                }
                true
            }
        }
    }

    /// Returns `true` when the menu consumed the mouse event. A right press
    /// outside closes the menu WITHOUT consuming, so the explorer immediately
    /// reopens it on the row under the new pointer position (VS Code/Zed
    /// behavior); everything else outside dismisses and is swallowed.
    pub(super) fn handle_explorer_menu_mouse(&mut self, mouse: &MouseEvent) -> bool {
        let screen = self.terminal_size();
        let outcome = match self.explorer_menu.as_mut() {
            Some(menu) => menu.menu.handle_mouse(mouse, screen),
            None => return false,
        };
        match outcome {
            ContextMenuOutcome::Consumed => true,
            ContextMenuOutcome::Selected(action) => {
                if let Some(menu) = self.explorer_menu.take() {
                    self.apply_file_menu_action(&menu, action);
                }
                true
            }
            ContextMenuOutcome::Dismissed => {
                self.explorer_menu = None;
                !(mouse.button == MouseButton::Right
                    && mouse.event_type == MouseEventType::Down)
            }
            ContextMenuOutcome::Unhandled => false,
        }
    }

    /// Run one menu action. Clipboard/toasts/confirm boxes are App concerns;
    /// the filesystem work is delegated to the core module.
    fn apply_file_menu_action(&mut self, menu: &ExplorerMenu, action: FileMenuAction) {
        match action {
            FileMenuAction::OpenInEditor => self.open_file_in_editor(&menu.path),
            FileMenuAction::CopyRelativePath => {
                let path = file_actions::relative_path(&menu.root, &menu.path);
                self.copy_explorer_path(&file_actions::path_text(&path), "relative path");
            }
            FileMenuAction::CopyAbsolutePath => {
                let text = file_actions::path_text(&menu.path);
                self.copy_explorer_path(&text, "absolute path");
            }
            FileMenuAction::AddToGitignore => {
                self.add_explorer_path_to_gitignore(&menu.root, &menu.path);
            }
            FileMenuAction::Delete => {
                let name = menu
                    .path
                    .file_name()
                    .map_or_else(|| file_actions::path_text(&menu.path), |n| {
                        n.to_string_lossy().into_owned()
                    });
                let kind = if menu.is_dir { "folder" } else { "file" };
                self.pending_delete = Some(PendingSessionDelete::File(menu.path.clone()));
                self.dialog.show(DialogType::Confirm {
                    message: format!("Delete {kind} \"{name}\"? This cannot be undone."),
                });
                // Destructive confirms default to "No", like session deletes.
                if let Some(d) = self.dialog.current_mut() {
                    d.selected = 1;
                }
            }
        }
    }

    fn copy_explorer_path(&mut self, text: &str, what: &str) {
        let copied = selection::copy_to_clipboard(text);
        self.toast_state.show(ToastOptions {
            title: None,
            message: if copied {
                format!("Copied {what}")
            } else {
                format!("Could not copy {what} (clipboard unavailable)")
            },
            variant: if copied {
                ToastVariant::Info
            } else {
                ToastVariant::Warning
            },
            duration_ms: 2500,
        });
    }

    fn add_explorer_path_to_gitignore(&mut self, root: &Path, path: &Path) {
        match file_actions::add_to_gitignore(root, path) {
            Ok(GitignoreOutcome::Added) => {
                self.toast_state.show(ToastOptions {
                    title: None,
                    message: "Added to .gitignore".into(),
                    variant: ToastVariant::Info,
                    duration_ms: 2500,
                });
                // The new line must show up when `.gitignore` itself is in
                // the tree; the cheap refresh only re-reads expanded dirs.
                if let Some(explorer) = &mut self.file_explorer {
                    explorer.refresh();
                }
            }
            Ok(GitignoreOutcome::AlreadyPresent) => {
                self.toast_state.show(ToastOptions {
                    title: None,
                    message: "Already in .gitignore".into(),
                    variant: ToastVariant::Info,
                    duration_ms: 2500,
                });
            }
            Err(err) => {
                self.toast_state.show(ToastOptions {
                    title: Some("Add to .gitignore".into()),
                    message: format!("Failed: {err}"),
                    variant: ToastVariant::Error,
                    duration_ms: 4000,
                });
            }
        }
    }

    /// Delete a tree entry after the user confirmed it.
    pub(super) fn delete_explorer_path(&mut self, path: &Path) {
        match file_actions::delete_path(path) {
            Ok(()) => {
                if let Some(explorer) = &mut self.file_explorer {
                    explorer.refresh();
                }
                self.toast_state.show(ToastOptions {
                    title: None,
                    message: "Deleted".into(),
                    variant: ToastVariant::Info,
                    duration_ms: 2500,
                });
            }
            Err(err) => {
                self.toast_state.show(ToastOptions {
                    title: Some("Delete".into()),
                    message: format!("Failed: {err}"),
                    variant: ToastVariant::Error,
                    duration_ms: 4000,
                });
            }
        }
    }
}
