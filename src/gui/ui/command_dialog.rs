use std::path::PathBuf;

use aiface::connector::ToolCallMode;
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, FontWeight, Modifiers, ScrollHandle, Window,
    div, prelude::*, px,
};
use gpui_base::ElementExt;
use morpheus::{ModelEntry, agent_profiles::Confidence};

use super::button;
use crate::{
    component::prompt::{Prompt, Submitted},
    keymap::SHORTCUTS,
    routes::session::ConfidenceTarget,
    theme::{self, Theme},
    util::selectable::Text,
};

/// Key column of the shortcuts dialog, wide enough for the longest key chip.
const SHORTCUT_KEY_COL: gpui::Pixels = px(170.);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaneAction {
    Revert,
    Copy,
    Fork,
}

#[derive(Clone)]
pub(crate) enum Confirmed {
    PaneMessage(PaneAction, gpui::EntityId, usize),
    Rename(String),
    RenameHistory(String, String),
    Theme(String),
    ToolCall(ToolCallMode),
    RevertMessage(String),
    CopyMessage(String),
    ViewDiff(String),
    AskRestoreSnapshot(String),
    RestoreSnapshot(String),
    RestoreVersion(String),
    ForkMessage(String),
    ConfidenceTarget(ConfidenceTarget),
    ConfidenceLevel(ConfidenceTarget, Option<Confidence>),
    Model(Option<gpui::EntityId>, ModelEntry, Option<String>),
    ExternalOption(Option<gpui::EntityId>, String, String),
    PrimaryHarness(morpheus::session::execution::PrimaryHarness),
    Station(Option<gpui::EntityId>, String),
    ScopeWorker(gpui::EntityId),
    ScopeApply,
    ManagerScope(gpui::EntityId, Vec<gpui::EntityId>),
    DeleteSessions(Vec<String>),
    DeleteFile(PathBuf),
    Close,
}

struct Choice {
    label: String,
    detail: Option<String>,
    value: Confirmed,
}

impl Choice {
    fn matches_search(&self, query: &str) -> bool {
        matches!(self.value, Confirmed::ScopeApply)
            || self.label.to_lowercase().contains(&query.to_lowercase())
    }
}

enum Body {
    Shortcuts,
    Diff(String),
    Rename {
        field: Entity<Prompt>,
        session_id: Option<String>,
        original_title: String,
    },
    Choices {
        items: Vec<Choice>,
        current: Option<usize>,
        selected: usize,
    },
    Worktrees(Vec<String>),
    DeleteSessions {
        ids: Vec<String>,
        detail: String,
    },
    DeleteFile {
        path: PathBuf,
        detail: String,
    },
    RestoreSnapshot {
        message: String,
        detail: String,
    },
}

pub(crate) struct CommandDialog {
    title: String,
    focus: FocusHandle,
    scroll: ScrollHandle,
    body: Body,
    feedback: Option<String>,
    /// The reusable search field for pickers with many rows. It renders as the
    /// same `Prompt` field the providers/router views use as their search bar.
    search: Option<Entity<Prompt>>,
    /// Last query seen from `search`; a filter edit resets the selection, but
    /// caret movement alone must not.
    last_query: String,
    scope: Option<(gpui::EntityId, Vec<gpui::EntityId>)>,
}

impl EventEmitter<Confirmed> for CommandDialog {}

impl CommandDialog {
    fn new(title: impl Into<String>, body: Body, cx: &mut Context<Self>) -> Self {
        Self {
            title: title.into(),
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            body,
            feedback: None,
            search: None,
            last_query: String::new(),
            scope: None,
        }
    }

    pub(crate) fn shortcuts(cx: &mut Context<Self>) -> Self {
        Self::new("Keyboard shortcuts", Body::Shortcuts, cx)
    }

    pub(crate) fn diff(text: String, cx: &mut Context<Self>) -> Self {
        Self::new("Message diff", Body::Diff(text), cx)
    }

    pub(crate) fn restore_snapshot(message: String, cx: &mut Context<Self>) -> Self {
        let detail = "Restore the provider snapshot before this message? File changes made after it will be reverted.";
        Self::new(
            "Restore snapshot",
            Body::RestoreSnapshot { message, detail: detail.into() },
            cx,
        )
    }

    pub(crate) fn is_shortcuts(&self) -> bool {
        matches!(self.body, Body::Shortcuts)
    }

    pub(crate) fn rename(title: String, cx: &mut Context<Self>) -> Self {
        Self::rename_dialog(title, None, cx)
    }

    pub(crate) fn rename_history(id: String, title: String, cx: &mut Context<Self>) -> Self {
        Self::rename_dialog(title, Some(id), cx)
    }

    fn rename_dialog(title: String, session_id: Option<String>, cx: &mut Context<Self>) -> Self {
        let original_title = title.clone();
        let field = cx.new(|cx| {
            let mut prompt = Prompt::field("Session name", title, false, cx);
            prompt.select_all();
            prompt
        });
        cx.subscribe(&field, |dialog, _, Submitted(name, _), cx| {
            dialog.confirm_name(name, cx);
        })
        .detach();
        Self::new(
            "Rename session",
            Body::Rename {
                field,
                session_id,
                original_title,
            },
            cx,
        )
    }

    pub(crate) fn themes(current: &str, cx: &mut Context<Self>) -> Self {
        let registry = morpheus::theme::ThemeRegistry::new();
        let mut names = registry.names();
        names.sort_unstable();
        let current = names.iter().position(|name| *name == current);
        let items = names
            .into_iter()
            .map(|name| Choice {
                label: name.into(),
                detail: None,
                value: Confirmed::Theme(name.into()),
            })
            .collect();
        Self::choices("Themes", items, current, cx).with_search("Search themes", cx)
    }

    pub(crate) fn stations(
        pane: Option<gpui::EntityId>,
        stations: &morpheus::setup::stations::Stations,
        current_id: &str,
        cx: &mut Context<Self>,
    ) -> Self {
        let rows: Vec<_> = stations.rows().collect();
        let current = rows.iter().position(|row| row.id == current_id);
        let items = rows
            .into_iter()
            .map(|row| Choice {
                label: row.label,
                detail: Some(row.detail),
                value: Confirmed::Station(pane, row.id),
            })
            .collect();
        Self::choices("Stations", items, current, cx).with_search("Search stations", cx)
    }

    pub(crate) fn tool_call(mode: ToolCallMode, cx: &mut Context<Self>) -> Self {
        let items = [
            (
                "Native",
                "Use structured tool calls from the provider.",
                ToolCallMode::Native,
            ),
            (
                "Inline",
                "Parse tool calls from JSON text in the response.",
                ToolCallMode::Inline,
            ),
        ]
        .into_iter()
        .map(|(label, detail, mode)| Choice {
            label: label.into(),
            detail: Some(detail.into()),
            value: Confirmed::ToolCall(mode),
        })
        .collect();
        Self::choices(
            "Tool call mode",
            items,
            Some(usize::from(mode == ToolCallMode::Inline)),
            cx,
        )
    }

    pub(crate) fn history_actions(
        message: String,
        can_modify: bool,
        can_diff: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut items = Vec::new();
        if can_modify {
            items.push(Choice {
                label: "Revert".into(),
                detail: Some("Restore prompt, drop later messages".into()),
                value: Confirmed::RevertMessage(message.clone()),
            });
        }
        items.push(Choice {
            label: "Copy".into(),
            detail: Some("Copy message text to clipboard".into()),
            value: Confirmed::CopyMessage(message.clone()),
        });
        if can_modify {
            items.push(Choice {
                label: "Fork".into(),
                detail: Some("Branch a new session from here".into()),
                value: Confirmed::ForkMessage(message.clone()),
            });
        }
        if can_diff {
            items.push(Choice {
                label: "View diff".into(),
                detail: Some("Show the provider file changes".into()),
                value: Confirmed::ViewDiff(message.clone()),
            });
            items.push(Choice {
                label: "Restore snapshot".into(),
                detail: Some("Restore files to before this message".into()),
                value: Confirmed::AskRestoreSnapshot(message),
            });
        }
        Self::choices("Message Actions", items, None, cx)
    }

    /// The message actions of an external agent pane: the row is a position
    /// in the pane's own timeline, so its prompt has no session message id.
    pub(crate) fn pane_history_actions(
        pane: gpui::EntityId,
        row: usize,
        can_modify: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut items = Vec::new();
        if can_modify {
            items.push(Choice {
                label: "Revert".into(),
                detail: Some("Restore prompt, drop later messages".into()),
                value: Confirmed::PaneMessage(PaneAction::Revert, pane, row),
            });
        }
        items.push(Choice {
            label: "Copy".into(),
            detail: Some("Copy the prompt text to clipboard".into()),
            value: Confirmed::PaneMessage(PaneAction::Copy, pane, row),
        });
        if can_modify {
            items.push(Choice {
                label: "Fork".into(),
                detail: Some("Branch a new session from here".into()),
                value: Confirmed::PaneMessage(PaneAction::Fork, pane, row),
            });
        }
        Self::choices("Message Actions", items, None, cx)
    }

    pub(crate) fn undo_versions(versions: Vec<(String, String)>, cx: &mut Context<Self>) -> Self {
        let items = versions
            .into_iter()
            .rev()
            .map(|(version, prompt)| Choice {
                label: if prompt.is_empty() {
                    version.clone()
                } else {
                    format!("{version} · {prompt}")
                },
                detail: None,
                value: Confirmed::RestoreVersion(version),
            })
            .collect();
        Self::choices("Restore session", items, None, cx)
    }

    pub(crate) fn confidence_targets(
        targets: Vec<ConfidenceTarget>,
        cx: &mut Context<Self>,
    ) -> Self {
        let items = targets
            .into_iter()
            .map(|target| Choice {
                label: target.profile.summary(),
                detail: None,
                value: Confirmed::ConfidenceTarget(target),
            })
            .collect();
        Self::choices("Agent confidence", items, None, cx)
    }

    pub(crate) fn confidence(target: ConfidenceTarget, cx: &mut Context<Self>) -> Self {
        let current = target.profile.confidence;
        let levels = std::iter::once(None).chain(Confidence::ALL.into_iter().map(Some));
        let mut selected = 0;
        let items = levels
            .enumerate()
            .map(|(index, level)| {
                if current == level {
                    selected = index;
                }
                let label = level.map_or("Unrated", Confidence::label);
                Choice {
                    label: label.to_owned(),
                    detail: None,
                    value: Confirmed::ConfidenceLevel(target.clone(), level),
                }
            })
            .collect();
        let mut dialog = Self::choices("Confidence", items, Some(selected), cx);
        dialog.feedback = Some(target.profile.summary());
        dialog
    }

    pub(crate) fn restore_focus(&self) -> bool {
        self.is_shortcuts()
            || self.title.starts_with("Agent ")
            || matches!(
                self.title.as_str(),
                "Confidence"
                    | "Reasoning effort"
                    | "Worktrees"
                    | "Primary harness"
                    | "Manager scope"
            )
    }

    pub(crate) fn external_models(
        pane: Option<gpui::EntityId>,
        option: morpheus_agents::events::AgentConfigOption,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::option_dialog("Agent model", pane, option, true, cx)
    }

    pub(crate) fn external_option(
        title: impl Into<String>,
        pane: Option<gpui::EntityId>,
        option: morpheus_agents::events::AgentConfigOption,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::option_dialog(title, pane, option, false, cx)
    }

    fn option_dialog(
        title: impl Into<String>,
        pane: Option<gpui::EntityId>,
        option: morpheus_agents::events::AgentConfigOption,
        model: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let current = option
            .values
            .iter()
            .position(|item| item.value == option.current);
        let items = option
            .values
            .into_iter()
            .map(|item| Choice {
                label: if item.name.is_empty() {
                    item.value.clone()
                } else {
                    item.name
                },
                detail: None,
                value: Confirmed::ExternalOption(pane, option.id.clone(), item.value),
            })
            .collect();
        Self::choices(title, items, current, cx)
            .with_search(if model { "Search models" } else { "Search" }, cx)
    }

    pub(crate) fn reasoning(
        pane: Option<gpui::EntityId>,
        model: ModelEntry,
        levels: Vec<String>,
        current: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Self {
        let items = levels
            .into_iter()
            .map(|level| Choice {
                label: if level == "default" {
                    "Default".into()
                } else {
                    level.clone()
                },
                detail: None,
                value: Confirmed::Model(pane, model.clone(), (level != "default").then_some(level)),
            })
            .collect();
        Self::choices("Reasoning effort", items, current, cx)
    }

    fn choices(
        title: impl Into<String>,
        items: Vec<Choice>,
        current: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Self {
        let selected = current.unwrap_or_default();
        let dialog = Self::new(
            title,
            Body::Choices {
                items,
                current,
                selected,
            },
            cx,
        );
        dialog.scroll.scroll_to_item(selected);
        dialog
    }

    pub(crate) fn primary_harness(
        current: &morpheus::session::execution::PrimaryHarness,
        cx: &mut Context<Self>,
    ) -> Self {
        let catalog = morpheus::session::external::harness_catalog();
        let selected = catalog.iter().position(|(harness, _)| harness == current);
        let items = catalog
            .into_iter()
            .map(|(harness, label)| Choice {
                label,
                detail: None,
                value: Confirmed::PrimaryHarness(harness),
            })
            .collect();
        Self::choices("Primary harness", items, selected, cx).with_search("Search harnesses", cx)
    }

    pub(crate) fn manager_scope(
        manager: gpui::EntityId,
        options: Vec<(gpui::EntityId, String, bool)>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut workers = Vec::new();
        let mut items = vec![Choice {
            label: "Apply scope".into(),
            detail: None,
            value: Confirmed::ScopeApply,
        }];
        items.extend(options.into_iter().map(|(id, label, selected)| {
            if selected {
                workers.push(id);
            }
            Choice {
                label,
                detail: None,
                value: Confirmed::ScopeWorker(id),
            }
        }));
        let mut dialog =
            Self::choices("Manager scope", items, None, cx).with_search("Search agents", cx);
        dialog.scope = Some((manager, workers));
        dialog
    }

    /// Attach the shared search field to this picker. The field is the same
    /// `Prompt` component the providers and router views use, so text editing,
    /// paste and IME behave identically everywhere.
    fn with_search(mut self, placeholder: &'static str, cx: &mut Context<Self>) -> Self {
        let field = cx.new(|cx| Prompt::field(placeholder, String::new(), false, cx));
        cx.observe(&field, |dialog, _, cx| {
            let query = dialog.search_value(cx);
            // A caret move also notifies; only a real filter edit resets the
            // selection to the first match.
            if query != dialog.last_query {
                dialog.last_query = query;
                dialog.reset_selection(cx);
            }
        })
        .detach();
        cx.subscribe(&field, |dialog, _, Submitted(_, _), cx| {
            dialog.activate_selected(cx);
        })
        .detach();
        self.search = Some(field);
        self
    }

    fn search_value(&self, cx: &App) -> String {
        self.search
            .as_ref()
            .map_or_else(String::new, |field| field.read(cx).value().to_lowercase())
    }

    fn reset_selection(&mut self, cx: &mut Context<Self>) {
        let query = self.search_value(cx);
        if let Body::Choices {
            items, selected, ..
        } = &mut self.body
        {
            *selected = items
                .iter()
                .position(|item| item.matches_search(&query))
                .unwrap_or(0);
        }
        self.scroll.scroll_to_item(0);
        cx.notify();
    }

    /// Enter on the search field activates the highlighted row, but never a
    /// row the filter hides.
    fn activate_selected(&mut self, cx: &mut Context<Self>) {
        let query = self.search_value(cx);
        let value = match &self.body {
            Body::Choices {
                items, selected, ..
            } => items
                .get(*selected)
                .filter(|item| item.matches_search(&query))
                .map(|item| item.value.clone()),
            _ => None,
        };
        if let Some(value) = value {
            self.activate_choice(value, cx);
        }
    }

    /// Move the highlight through the filtered rows; used by Up/Down while the
    /// search field owns the focus (the field consumes those keys).
    fn move_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        let query = self.search_value(cx);
        let next = {
            let Body::Choices {
                items, selected, ..
            } = &mut self.body
            else {
                return;
            };
            let visible: Vec<usize> = items
                .iter()
                .enumerate()
                .filter(|(_, item)| item.matches_search(&query))
                .map(|(index, _)| index)
                .collect();
            if visible.is_empty() {
                return;
            }
            let position = visible
                .iter()
                .position(|index| index == selected)
                .unwrap_or(0);
            let next = if down {
                (position + 1) % visible.len()
            } else {
                (position + visible.len() - 1) % visible.len()
            };
            *selected = visible[next];
            next
        };
        self.scroll.scroll_to_item(next);
        cx.notify();
    }

    fn activate_choice(&mut self, value: Confirmed, cx: &mut Context<Self>) {
        match value {
            Confirmed::ScopeWorker(id) => {
                if let Some((_, workers)) = &mut self.scope {
                    if workers.contains(&id) {
                        workers.retain(|worker| *worker != id);
                    } else {
                        workers.push(id);
                    }
                    cx.notify();
                }
            }
            Confirmed::ScopeApply => {
                if let Some((manager, workers)) = &self.scope {
                    cx.emit(Confirmed::ManagerScope(*manager, workers.clone()));
                }
            }
            _ => cx.emit(value),
        }
    }

    pub(crate) fn delete_sessions(ids: Vec<String>, cx: &mut Context<Self>) -> Self {
        let (title, detail) = if ids.len() == 1 {
            (
                "Delete session?",
                "This session will be permanently deleted.".into(),
            )
        } else {
            (
                "Delete saved sessions?",
                format!(
                    "Permanently delete {} closed sessions in this project.",
                    ids.len()
                ),
            )
        };
        Self::new(title, Body::DeleteSessions { ids, detail }, cx)
    }

    pub(crate) fn delete_file(path: PathBuf, is_dir: bool, cx: &mut Context<Self>) -> Self {
        let (title, kind) = if is_dir {
            ("Delete folder?", "folder")
        } else {
            ("Delete file?", "file")
        };
        let name = path.file_name().map_or_else(
            || path.to_string_lossy().into_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        let detail = format!("Permanently delete the {kind} “{name}”. This cannot be undone.");
        Self::new(title, Body::DeleteFile { path, detail }, cx)
    }

    pub(crate) fn worktrees(cx: &mut Context<Self>) -> Self {
        Self::new(
            "Git worktrees",
            Body::Worktrees(vec!["Loading worktrees…".into()]),
            cx,
        )
    }

    pub(crate) fn show_worktrees(&mut self, rows: Vec<String>, cx: &mut Context<Self>) {
        self.body = Body::Worktrees(rows);
        cx.notify();
    }

    pub(crate) fn focus_handle(&self, cx: &App) -> FocusHandle {
        if let Body::Rename { field, .. } = &self.body {
            field.read(cx).focus_handle(cx)
        } else if let Some(search) = &self.search {
            search.read(cx).focus_handle(cx)
        } else {
            self.focus.clone()
        }
    }

    pub(crate) fn feedback(&mut self, message: &str, cx: &mut Context<Self>) {
        self.feedback = Some(message.into());
        cx.notify();
    }

    fn confirm_name(&mut self, name: &str, cx: &mut Context<Self>) {
        let name = name.trim();
        if name.is_empty() {
            self.feedback("Enter a session name.", cx);
        } else if let Body::Rename {
            session_id: Some(id),
            original_title,
            ..
        } = &self.body
        {
            if name == original_title.trim() {
                cx.emit(Confirmed::Close);
            } else {
                cx.emit(Confirmed::RenameHistory(id.clone(), name.into()));
            }
        } else {
            cx.emit(Confirmed::Rename(name.into()));
        }
    }

    fn point_to_choice(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Body::Choices { selected, .. } = &mut self.body
            && *selected != index
        {
            *selected = index;
            cx.notify();
        }
    }
}

impl Render for CommandDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *theme::current(cx);
        let query = self.search_value(cx);
        let is_picker = matches!(self.body, Body::Choices { .. });
        let is_shortcuts = self.is_shortcuts();
        let scroll_height = if is_shortcuts {
            (window.viewport_size().height * 0.58).min(px(440.))
        } else {
            (window.viewport_size().height * 0.45).min(px(280.))
        };
        let scrollable = div()
            .id("command-dialog-options")
            .min_h_0()
            .max_h(scroll_height)
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        let body = match &self.body {
            Body::Shortcuts => scrollable
                .flex()
                .flex_col()
                .gap(px(14.))
                .pr(px(8.))
                .children(SHORTCUTS.iter().enumerate().map(|(group_index, group)| {
                    div()
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted)
                                .child(Text::new(
                                    &theme,
                                    ("shortcut-group", group_index),
                                    group.title,
                                )),
                        )
                        .children(group.entries.iter().enumerate().map(
                            |(entry_index, &(key, description))| {
                                let row = group_index * 100 + entry_index;
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .py(px(2.))
                                    .child(
                                        div().w(SHORTCUT_KEY_COL).flex().flex_shrink_0().child(
                                            div()
                                                .max_w(SHORTCUT_KEY_COL)
                                                .px(px(6.))
                                                .py(px(2.))
                                                .rounded(px(4.))
                                                .bg(theme.surface)
                                                .text_size(px(12.))
                                                .child(Text::new(
                                                    &theme,
                                                    ("shortcut-key", row),
                                                    key,
                                                )),
                                        ),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_size(px(13.))
                                            .child(Text::new(
                                                &theme,
                                                ("shortcut-desc", row),
                                                description,
                                            )),
                                    )
                            },
                        ))
                }))
                .contain_text_selection("shortcuts-selection")
                .into_any_element(),
            Body::Rename { field, .. } => field.clone().into_any_element(),
            Body::Diff(text) => scrollable
                .flex()
                .flex_col()
                .gap(px(1.))
                .children(text.lines().map(|line| {
                    div()
                        .flex_shrink_0()
                        .px(px(8.))
                        .py(px(1.))
                        .text_size(px(12.))
                        .child(line.to_string())
                }))
                .into_any_element(),
            Body::DeleteSessions { detail, .. }
            | Body::DeleteFile { detail, .. }
            | Body::RestoreSnapshot { detail, .. } => {
                hint(&theme, detail.clone()).into_any_element()
            }
            Body::Choices {
                items,
                current,
                selected,
            } => scrollable
                .flex()
                .flex_col()
                .gap(px(6.))
                .children(
                    items
                        .iter()
                        .enumerate()
                        .filter(|(_, item)| item.matches_search(&query))
                        .map(|(index, item)| {
                            let value = item.value.clone();
                            let is_current = *current == Some(index) || matches!(&item.value, Confirmed::ScopeWorker(id)
                                if self.scope.as_ref().is_some_and(|(_, workers)| workers.contains(id)));
                            let selection_label = if self.scope.is_some() { "Selected" } else { "Current" };
                            div()
                                .id(("dialog-option", index))
                                .w_full()
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(12.))
                                .px(px(12.))
                                .py(px(8.))
                                .rounded(px(8.))
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.surface)
                                .cursor_pointer()
                                .when(*selected == index, |row| {
                                    row.bg(theme.selected).border_color(theme.focus)
                                })
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .gap(px(2.))
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_size(px(14.))
                                                .line_height(px(20.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(item.label.clone()),
                                        )
                                        .children(item.detail.as_deref().map(|detail| {
                                            hint(&theme, detail).line_height(px(17.))
                                        })),
                                )
                                .children(
                                    is_current.then(|| hint(&theme, selection_label).flex_shrink_0()),
                                )
                                .on_mouse_move(cx.listener(move |dialog, _, _, cx| {
                                    dialog.point_to_choice(index, cx);
                                }))
                                .on_click(cx.listener(move |dialog, _, _, cx| {
                                    dialog.point_to_choice(index, cx);
                                    dialog.activate_choice(value.clone(), cx);
                                }))
                        }),
                )
                .into_any_element(),
            Body::Worktrees(rows) => div()
                .flex()
                .flex_col()
                .min_h_0()
                .gap(px(8.))
                .child(
                    scrollable.children(
                        rows.iter()
                            .cloned()
                            .map(|row| div().px(px(8.)).py(px(5.)).text_size(px(13.)).child(row)),
                    ),
                )
                .child(hint(
                    &theme,
                    "Use /worktree add [path] <branch> to attach or /worktree exit to return.",
                ))
                .into_any_element(),
        };

        let footer = div()
            .flex()
            .justify_end()
            .gap(px(8.))
            .child(
                button(
                    &theme,
                    "dismiss-dialog",
                    if matches!(self.body, Body::Worktrees(_) | Body::Shortcuts | Body::Diff(_)) {
                        "Close"
                    } else {
                        "Cancel"
                    },
                )
                .when(is_picker, |button| {
                    button
                        .rounded(px(8.))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.menu)
                })
                .on_click(cx.listener(|_, _, _, cx| cx.emit(Confirmed::Close))),
            )
            .children(match &self.body {
                Body::Rename { field, .. } => {
                    let field = field.clone();
                    Some(
                        button(&theme, "confirm-rename", "Rename")
                            .bg(theme.selected)
                            .on_click(cx.listener(move |dialog, _, _, cx| {
                                let name = field.read(cx).value().to_owned();
                                dialog.confirm_name(&name, cx);
                            })),
                    )
                }
                Body::DeleteSessions { ids, .. } => {
                    let ids = ids.clone();
                    Some(
                        button(&theme, "confirm-delete-sessions", "Delete")
                            .bg(theme.selected)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(Confirmed::DeleteSessions(ids.clone()));
                            })),
                    )
                }
                Body::DeleteFile { path, .. } => {
                    let path = path.clone();
                    Some(
                        button(&theme, "confirm-delete-file", "Delete")
                            .bg(theme.selected)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(Confirmed::DeleteFile(path.clone()));
                            })),
                    )
                }
                Body::RestoreSnapshot { message, .. } => {
                    let message = message.clone();
                    Some(
                        button(&theme, "confirm-restore-snapshot", "Restore")
                            .bg(theme.selected)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(Confirmed::RestoreSnapshot(message.clone()));
                            })),
                    )
                }
                _ => None,
            });

        div()
            .id("command-dialog")
            .track_focus(&self.focus)
            .occlude()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(480.))
            .max_h_full()
            .gap(px(12.))
            .p(px(16.))
            .rounded(px(12.))
            .border_1()
            .border_color(theme.menu_border)
            .bg(theme.menu)
            .shadow_md()
            .when(is_shortcuts, |panel| panel.key_context("ShortcutsDialog"))
            .when(is_picker, |panel| {
                panel
                    .max_w(px(432.))
                    .gap(px(16.))
                    .p(px(20.))
                    .rounded(px(16.))
                    .shadow_lg()
            })
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(Confirmed::Close)))
            // The search field consumes Up/Down for its caret, so the dialog
            // intercepts them first and moves the picker selection instead.
            .capture_key_down(cx.listener(|dialog, event: &gpui::KeyDownEvent, _, cx| {
                if dialog.search.is_some()
                    && event.keystroke.modifiers == Modifiers::none()
                    && matches!(event.keystroke.key.as_str(), "up" | "down")
                {
                    dialog.move_selection(event.keystroke.key == "down", cx);
                    cx.stop_propagation();
                }
            }))
            .on_key_down(
                cx.listener(|dialog, event: &gpui::KeyDownEvent, window, cx| {
                    if dialog.is_shortcuts() {
                        let page = dialog.scroll.bounds().size.height;
                        let step = match event.keystroke.key.as_str() {
                            "up" | "k" => Some(px(24.)),
                            "down" | "j" => Some(px(-24.)),
                            "pageup" => Some(page),
                            "pagedown" => Some(-page),
                            _ => None,
                        };
                        if event.keystroke.modifiers == Modifiers::none()
                            && let Some(step) = step
                        {
                            let mut offset = dialog.scroll.offset();
                            offset.y =
                                (offset.y + step).clamp(-dialog.scroll.max_offset().y, px(0.));
                            dialog.scroll.set_offset(offset);
                            cx.stop_propagation();
                            cx.notify();
                        } else {
                            crate::routes::handle_tab(event, window, cx);
                        }
                        return;
                    }
                    if matches!(
                        dialog.body,
                        Body::DeleteSessions { .. }
                            | Body::DeleteFile { .. }
                            | Body::RestoreSnapshot { .. }
                    ) {
                        crate::routes::handle_tab(event, window, cx);
                        return;
                    }
                    if event.keystroke.modifiers != Modifiers::none() {
                        return;
                    }
                    let query = dialog.search_value(cx);
                    let Body::Choices {
                        items, selected, ..
                    } = &mut dialog.body
                    else {
                        return;
                    };
                    let visible: Vec<_> = items
                        .iter()
                        .enumerate()
                        .filter_map(|(index, item)| item.matches_search(&query).then_some(index))
                        .collect();
                    if visible.is_empty() {
                        return;
                    }
                    let mut position = visible
                        .iter()
                        .position(|index| index == selected)
                        .unwrap_or(0);
                    match event.keystroke.key.as_str() {
                        "up" => position = (position + visible.len() - 1) % visible.len(),
                        "down" => position = (position + 1) % visible.len(),
                        "enter" if !event.is_held => {
                            let value = items[visible[position]].value.clone();
                            dialog.activate_choice(value, cx);
                            cx.stop_propagation();
                            return;
                        }
                        _ => return,
                    }
                    *selected = visible[position];
                    dialog.scroll.scroll_to_item(position);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .text_size(px(if is_picker { 18. } else { 16. }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.title.clone()),
            )
            .children(self.search.clone())
            .child(body)
            .children(
                self.feedback
                    .clone()
                    .map(|feedback| hint(&theme, feedback).text_color(theme.text)),
            )
            .child(footer)
    }
}

fn hint(theme: &Theme, text: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .text_size(px(12.))
        .text_color(theme.muted)
        .child(text.into())
}
