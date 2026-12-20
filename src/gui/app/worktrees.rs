use std::path::PathBuf;

use gpui::{Context, EntityId, Window};
use morpheus::{
    assembly::agent_runtime,
    git::worktree::{self, AssignedBy, Binding, WorktreeCommand, parse_worktree_command},
};

use super::Desktop;
use crate::{
    component::toast::{Toast, ToastVariant},
    ui::command_dialog::CommandDialog,
};

impl Desktop {
    pub(super) fn run_worktree(
        &mut self,
        args: &str,
        pane: Option<EntityId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chat = self.chats[self.active].clone();
        let Some((cwd, busy, pinned)) = chat.read(cx).worktree_target(pane, cx) else {
            return;
        };
        let command = if args.is_empty() {
            Some(WorktreeCommand::List)
        } else {
            parse_worktree_command(Some(args))
        };
        match command {
            Some(WorktreeCommand::List) => self.list_worktrees(cwd, window, cx),
            Some(_)
                if pane.is_none()
                    && morpheus::session::native_history::Source::for_session_id(
                        chat.read(cx).session_id(),
                    )
                    .is_some() =>
            {
                self.toast_active(
                    Toast::new(
                        "This native session belongs to its original workspace.",
                        ToastVariant::Warning,
                    )
                    .title("Worktree"),
                    cx,
                );
            }
            Some(_) if busy => {
                chat.update(cx, |chat, cx| {
                    chat.toast(
                        Toast::new(
                            "The agent is working - wait for it to finish.",
                            ToastVariant::Warning,
                        )
                        .title("Worktree")
                        .duration(std::time::Duration::from_secs(4)),
                        cx,
                    )
                });
            }
            Some(WorktreeCommand::Exit) => {
                chat.update(cx, |chat, cx| {
                    if pinned {
                        chat.set_target_worktree(pane, None, &self.config, cx);
                        let next = chat
                            .worktree_target(pane, cx)
                            .map(|(cwd, _, _)| cwd)
                            .unwrap_or(cwd);
                        chat.toast(
                            Toast::new(
                                format!("Working directory is {}.", next.display()),
                                ToastVariant::Info,
                            )
                            .title("Worktree")
                            .duration(std::time::Duration::from_secs(4)),
                            cx,
                        );
                    } else {
                        chat.toast(
                            Toast::new(
                                "This agent has no worktree binding.",
                                ToastVariant::Warning,
                            )
                            .title("Worktree")
                            .duration(std::time::Duration::from_secs(6)),
                            cx,
                        );
                    }
                });
            }
            Some(WorktreeCommand::Add { path, branch }) => {
                self.attach_worktree(pane, path.map(PathBuf::from), branch, cx);
            }
            None => chat.update(cx, |chat, cx| {
                chat.toast(
                    Toast::new(
                        "Usage: /worktree add [<path>] <branch> - or /worktree exit, \
                         \"/worktree list\"",
                        ToastVariant::Warning,
                    )
                    .title("Worktree")
                    .duration(std::time::Duration::from_secs(6)),
                    cx,
                );
            }),
        }
    }

    fn list_worktrees(&mut self, cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let repo = PathBuf::from(&self.config.cwd);
        let dialog = self
            .show_dialog(window, cx, CommandDialog::worktrees)
            .downgrade();
        let worker = agent_runtime().spawn_blocking(move || {
            worktree::list(&repo).map(|entries| {
                entries
                    .into_iter()
                    .map(|entry| {
                        let branch = entry.branch.as_deref().unwrap_or("Detached HEAD");
                        let current = if worktree::same_path(&cwd, &entry.path) {
                            " · Current"
                        } else {
                            ""
                        };
                        format!("{branch}{current}\n{}", entry.path.display())
                    })
                    .collect::<Vec<_>>()
            })
        });
        cx.spawn(async move |_, cx| {
            let rows = match worker.await {
                Ok(Ok(rows)) if !rows.is_empty() => rows,
                Ok(Ok(_)) => vec!["Git reported no worktrees.".into()],
                Ok(Err(error)) => vec![format!("Could not list worktrees. {error}")],
                Err(_) => vec!["Could not list worktrees.".into()],
            };
            let _ = dialog.update(cx, |dialog, cx| dialog.show_worktrees(rows, cx));
        })
        .detach();
    }

    fn attach_worktree(
        &mut self,
        pane: Option<EntityId>,
        path: Option<PathBuf>,
        branch: String,
        cx: &mut Context<Self>,
    ) {
        let repo = PathBuf::from(&self.config.cwd);
        let owner = &self.chats[self.active];
        owner.update(cx, |chat, cx| chat.set_target_worktree_busy(pane, true, cx));
        let owner = owner.downgrade();
        let worker = agent_runtime().spawn_blocking(move || {
            worktree::create_or_adopt(&repo, &branch, path.as_deref(), AssignedBy::User)
        });
        cx.spawn(async move |desktop, cx| {
            let result = worker.await;
            let _ = desktop.update(cx, |desktop, cx| {
                let Some(owner) = owner.upgrade() else {
                    return;
                };
                if owner.read(cx).worktree_target(pane, cx).is_none() {
                    return;
                }
                let config = &desktop.config;
                let (message, variant) = match result {
                    Ok(Ok((worktree, _)))
                        if desktop.chats.iter().any(|chat| {
                            chat.read(cx).worktree_in_use(
                                &worktree.path,
                                chat == &owner && pane.is_none(),
                                pane.filter(|_| chat == &owner),
                                cx,
                            )
                        }) =>
                    {
                        (
                            format!(
                                "Another agent is already using {}.",
                                worktree.path.display()
                            ),
                            ToastVariant::Warning,
                        )
                    }
                    Ok(Ok((worktree, binding))) => {
                        let action = match binding {
                            Binding::Created => "Created worktree",
                            Binding::Adopted => "Attached to worktree",
                            // `create_or_adopt` (the only engine call here)
                            // never reports the branch-addressed reuse.
                            Binding::Reused | Binding::Switched => "Opened worktree",
                        };
                        let message =
                            format!("{action} {} · {}", worktree.branch, worktree.path.display());
                        owner.update(cx, |chat, cx| {
                            chat.set_target_worktree(pane, Some(worktree), config, cx)
                        });
                        (message, ToastVariant::Info)
                    }
                    Ok(Err(error)) => (
                        format!("Could not open the worktree. {error}"),
                        ToastVariant::Error,
                    ),
                    Err(_) => (
                        "Could not open the worktree.".to_owned(),
                        ToastVariant::Error,
                    ),
                };
                owner.update(cx, |chat, cx| {
                    chat.set_target_worktree_busy(pane, false, cx);
                    chat.toast(
                        Toast::new(message, variant)
                            .title("Worktree")
                            .duration(std::time::Duration::from_secs(8)),
                        cx,
                    );
                });
            });
        })
        .detach();
    }
}
