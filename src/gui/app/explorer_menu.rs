//! App-side behavior of the explorer's right-click menu.
//!
//! The popup component owns its geometry and the adapter
//! ([`crate::left_panel::explorer_menu`]) owns the item list; this module
//! bridges the two to the desktop app: it opens the menu on a right-clicked
//! row, routes keys/mouse while it is up, and performs the chosen action. File
//! operations themselves live in [`morpheus::project::file_actions`].
//!
//! The menu is a light popup, not a modal: it sits below the dialog stack and
//! an outside click or Escape dismisses it.

use std::path::PathBuf;

use gpui::{
    AnyElement, ClipboardItem, Context, KeyDownEvent, Pixels, Point, Window, deferred, div,
    prelude::*, px,
};
use morpheus::project::file_actions::{self, GitignoreOutcome};

use super::Desktop;
use crate::component::toast::{Toast, ToastVariant};
use crate::{
    component::context_menu::{ContextMenuOutcome, ITEM_HEIGHT, PADDING, WIDTH},
    left_panel::explorer_menu::{ExplorerMenu, FileMenuAction},
    theme::Theme,
    ui::command_dialog::CommandDialog,
};

impl Desktop {
    /// Open the menu for a right-clicked tree entry, positioned at the click.
    pub(crate) fn open_explorer_menu(
        &mut self,
        path: PathBuf,
        is_dir: bool,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = self.sidebar.explorer.root.clone();
        let previous_focus = window.focused(cx);
        self.explorer_menu = Some(ExplorerMenu::new(
            &root,
            &path,
            is_dir,
            anchor,
            previous_focus,
        ));
        self.explorer_menu_focus.focus(window, cx);
        cx.notify();
    }

    /// Dismiss the menu and hand focus back to where it came from.
    pub(super) fn close_explorer_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.take_explorer_menu(window, cx).is_some()
    }

    fn take_explorer_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<ExplorerMenu> {
        let menu = self.explorer_menu.take()?;
        if let Some(focus) = &menu.previous_focus {
            focus.focus(window, cx);
        } else {
            self.focus_chat(window, cx);
        }
        cx.notify();
        Some(menu)
    }

    /// Full-window layer that dismisses the menu on any click outside it.
    pub(super) fn explorer_menu_dismiss_layer(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        self.explorer_menu.is_some().then(|| {
            deferred(
                div()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                        this.close_explorer_menu(window, cx);
                    })),
            )
        })
    }

    /// The floating box itself, anchored on the right-clicked row.
    pub(super) fn explorer_menu_layer(
        &self,
        theme: Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let menu = self.explorer_menu.as_ref()?;
        let bounds = menu.menu.bounds(window.viewport_size());
        let selected = menu.menu.selected();
        let items = menu.menu.items().to_vec();

        let mut rows: Vec<AnyElement> = Vec::with_capacity(items.len() * 2);
        for (index, item) in items.into_iter().enumerate() {
            if item.separator_before {
                rows.push(
                    div()
                        .h(px(1.))
                        .my(px(4.))
                        .mx(-PADDING)
                        .bg(theme.menu_border)
                        .into_any_element(),
                );
            }
            let action = item.action;
            rows.push(
                div()
                    .id(("explorer-menu-item", index))
                    .flex()
                    .items_center()
                    .h(ITEM_HEIGHT)
                    .px(px(8.))
                    .rounded(px(5.))
                    .text_size(px(12.))
                    .cursor_pointer()
                    .text_color(if item.danger { theme.error } else { theme.text })
                    .when(index == selected, |row| row.bg(theme.selected))
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if let Some(menu) = this.explorer_menu.as_mut()
                            && menu.menu.select(index)
                        {
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(menu) = this.take_explorer_menu(window, cx) {
                            this.apply_file_menu_action(&menu, action, window, cx);
                        }
                    }))
                    .child(item.label)
                    .into_any_element(),
            );
        }

        Some(
            deferred(
                div()
                    .id("explorer-context-menu")
                    .track_focus(&self.explorer_menu_focus)
                    .absolute()
                    .left(bounds.origin.x)
                    .top(bounds.origin.y)
                    .w(WIDTH)
                    .p(PADDING)
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.menu_border)
                    .bg(theme.menu)
                    .shadow_md()
                    .occlude()
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let outcome = match this.explorer_menu.as_mut() {
                            Some(menu) => menu.menu.handle_key(&event.keystroke),
                            None => return,
                        };
                        match outcome {
                            Some(ContextMenuOutcome::Consumed) => {
                                cx.stop_propagation();
                                cx.notify();
                            }
                            Some(ContextMenuOutcome::Dismissed) => {
                                this.close_explorer_menu(window, cx);
                                cx.stop_propagation();
                            }
                            Some(ContextMenuOutcome::Selected(action)) => {
                                if let Some(menu) = this.take_explorer_menu(window, cx) {
                                    this.apply_file_menu_action(&menu, action, window, cx);
                                }
                                cx.stop_propagation();
                            }
                            None => {}
                        }
                    }))
                    .children(rows),
            )
            .with_priority(1),
        )
    }

    /// Run one menu action. Clipboard, toasts and the confirm dialog are App
    /// concerns; the filesystem work is delegated to the core module.
    fn apply_file_menu_action(
        &mut self,
        menu: &ExplorerMenu,
        action: FileMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            FileMenuAction::OpenInEditor => {
                self.activate_tree_entry(menu.path.clone(), false, cx);
            }
            FileMenuAction::CopyRelativePath => {
                let path = file_actions::relative_path(&menu.root, &menu.path);
                let text = file_actions::path_text(&path);
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.toast_active(
                    Toast::new("Copied relative path", ToastVariant::Info)
                        .duration(std::time::Duration::from_millis(2500)),
                    cx,
                );
            }
            FileMenuAction::CopyAbsolutePath => {
                let text = file_actions::path_text(&menu.path);
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.toast_active(
                    Toast::new("Copied absolute path", ToastVariant::Info)
                        .duration(std::time::Duration::from_millis(2500)),
                    cx,
                );
            }
            FileMenuAction::AddToGitignore => {
                let root = menu.root.clone();
                let path = menu.path.clone();
                let worker = cx
                    .background_spawn(async move { file_actions::add_to_gitignore(&root, &path) });
                cx.spawn(async move |desktop, cx| {
                    let result = worker.await;
                    let _ = desktop.update(cx, |desktop, cx| {
                        desktop.refresh_sidebar(true, cx);
                        match &result {
                            Ok(GitignoreOutcome::Added) => desktop.toast_active(
                                Toast::new("Added to .gitignore", ToastVariant::Info)
                                    .duration(std::time::Duration::from_millis(2500)),
                                cx,
                            ),
                            Ok(GitignoreOutcome::AlreadyPresent) => desktop.toast_active(
                                Toast::new("Already in .gitignore", ToastVariant::Info)
                                    .duration(std::time::Duration::from_millis(2500)),
                                cx,
                            ),
                            Err(error) => desktop.toast_active(
                                Toast::new(format!("Failed: {error}"), ToastVariant::Error)
                                    .title("Add to .gitignore")
                                    .duration(std::time::Duration::from_secs(4)),
                                cx,
                            ),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            FileMenuAction::Delete => {
                let path = menu.path.clone();
                let is_dir = menu.is_dir;
                self.show_dialog(window, cx, |cx| {
                    CommandDialog::delete_file(path, is_dir, cx)
                });
            }
        }
    }

    /// Delete a tree entry after the user confirmed it.
    pub(super) fn delete_explorer_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let worker = cx.background_spawn(async move { file_actions::delete_path(&path) });
        cx.spawn(async move |desktop, cx| {
            let result = worker.await;
            let _ = desktop.update(cx, |desktop, cx| {
                match result {
                    Ok(()) => {
                        desktop.refresh_sidebar(true, cx);
                        desktop.toast_active(
                            Toast::new("Deleted", ToastVariant::Info)
                                .duration(std::time::Duration::from_millis(2500)),
                            cx,
                        );
                    }
                    Err(error) => {
                        desktop.toast_active(
                            Toast::new(format!("Failed: {error}"), ToastVariant::Error)
                                .title("Delete")
                                .duration(std::time::Duration::from_secs(4)),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
