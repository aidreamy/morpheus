use std::path::PathBuf;

use aiface::connector::ToolCallMode;
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, FontWeight, Modifiers, ScrollHandle, Window,
    div, prelude::*, px,
};
use morpheus::{ModelEntry, agent_profiles::Confidence};

use super::button;
use crate::{
    component::prompt::{Prompt, Submitted},
    keymap::SHORTCUTS,
    routes::session::ConfidenceTarget,
    theme::{self, Theme},
};

#[derive(Clone)]
pub(crate) enum Confirmed {
    Rename(String),
    #[cfg(feature = "speak")]
    DownloadVoice(&'static morpheus::speak::install::Bundle),
    Theme(String),
    ToolCall(ToolCallMode),
    RevertMessage(String),
    RestoreVersion(String),
    ForkMessage(String),
    ConfidenceTarget(ConfidenceTarget),
    ConfidenceLevel(ConfidenceTarget, Option<Confidence>),
    Model(Option<gpui::EntityId>, ModelEntry, Option<String>),
    ExternalModel(Option<gpui::EntityId>, String, String),
    PrimaryHarness(morpheus::session::execution::PrimaryHarness),
    ScopeWorker(gpui::EntityId),
    ScopeApply,
    ManagerScope(gpui::EntityId, Vec<gpui::EntityId>),
    DeleteSessions(Vec<String>),
    DeleteFile(PathBuf),
    Close,
}

struct Choice {
    label: String,
    detail: Option<&'static str>,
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
    Rename(Entity<Prompt>),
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
}

pub(crate) struct CommandDialog {
    title: &'static str,
    focus: FocusHandle,
    scroll: ScrollHandle,
    body: Body,
    feedback: Option<String>,
    search: Option<String>,
    scope: Option<(gpui::EntityId, Vec<gpui::EntityId>)>,
}

impl EventEmitter<Confirmed> for CommandDialog {}

impl CommandDialog {
    fn new(title: &'static str, body: Body, cx: &mut Context<Self>) -> Self {
        Self {
            title,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            body,
            feedback: None,
            search: None,
            scope: None,
        }
    }

    pub(crate) fn shortcuts(cx: &mut Context<Self>) -> Self {
        Self::new("Keyboard shortcuts", Body::Shortcuts, cx)
    }

    pub(crate) fn is_shortcuts(&self) -> bool {
        matches!(self.body, Body::Shortcuts)
    }

    pub(crate) fn rename(title: String, cx: &mut Context<Self>) -> Self {
        let field = cx.new(|cx| {
            let mut prompt = Prompt::field("Session name", title, false, cx);
            prompt.select_all();
            prompt
        });
        cx.subscribe(&field, |dialog, _, Submitted(name, _), cx| {
            dialog.confirm_name(name, cx);
        })
        .detach();
        Self::new("Rename session", Body::Rename(field), cx)
    }

    #[cfg(feature = "speak")]
    pub(crate) fn voice_download(cx: &mut Context<Self>) -> Self {
        use morpheus::speak::install::BUNDLES;

        let items = BUNDLES
            .iter()
            .map(|bundle| Choice {
                label: format!("{} · {} voices", bundle.label, bundle.voices),
                detail: Some(bundle.languages),
                value: Confirmed::DownloadVoice(bundle),
            })
            .collect();
        Self::choices("Download a voice model", items, None, cx)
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
        Self::choices("Themes", items, current, cx)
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
            detail: Some(detail),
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
        can_revert: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut items = Vec::new();
        if can_revert {
            items.push(Choice {
                label: "Revert to before this message".into(),
                detail: Some("The prior session state can be restored with /undo."),
                value: Confirmed::RevertMessage(message.clone()),
            });
        }
        items.push(Choice {
            label: "Fork through this message".into(),
            detail: Some("Open a new tab with the history up to this point."),
            value: Confirmed::ForkMessage(message),
        });
        Self::choices("Message history", items, None, cx)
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
            || matches!(
                self.title,
                "Agent confidence"
                    | "Confidence"
                    | "Reasoning effort"
                    | "Worktrees"
                    | "Agent model"
                    | "Primary harness"
                    | "Manager scope"
            )
    }

    pub(crate) fn external_models(
        pane: Option<gpui::EntityId>,
        option: morpheus_agents::events::AgentConfigOption,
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
                value: Confirmed::ExternalModel(pane, option.id.clone(), item.value),
            })
            .collect();
        Self::choices("Agent model", items, current, cx)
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
        title: &'static str,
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
        let mut dialog = Self::choices("Primary harness", items, selected, cx);
        dialog.search = Some(String::new());
        dialog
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
        let mut dialog = Self::choices("Manager scope", items, None, cx);
        dialog.search = Some(String::new());
        dialog.scope = Some((manager, workers));
        dialog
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

    pub(crate) fn focus(&self, window: &mut Window, cx: &App) {
        if let Body::Rename(field) = &self.body {
            field.read(cx).focus(window);
        } else {
            self.focus.focus(window);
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
                .children(SHORTCUTS.iter().map(|group| {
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
                                .child(group.title),
                        )
                        .children(group.entries.iter().map(|&(key, description)| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .py(px(2.))
                                .child(
                                    div().w(px(130.)).flex().flex_shrink_0().child(
                                        div()
                                            .px(px(6.))
                                            .py(px(2.))
                                            .rounded(px(4.))
                                            .bg(theme.surface)
                                            .text_size(px(12.))
                                            .child(key),
                                    ),
                                )
                                .child(div().min_w_0().text_size(px(13.)).child(description))
                        }))
                }))
                .into_any_element(),
            Body::Rename(field) => field.clone().into_any_element(),
            Body::DeleteSessions { detail, .. } | Body::DeleteFile { detail, .. } => {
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
                        .filter(|(_, item)| {
                            self.search.as_deref().is_none_or(|query| {
                                item.matches_search(query)
                            })
                        })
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
                                        .children(item.detail.map(|detail| {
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
                    if matches!(self.body, Body::Worktrees(_) | Body::Shortcuts) {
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
                Body::Rename(field) => {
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
                                (offset.y + step).clamp(-dialog.scroll.max_offset().height, px(0.));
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
                        Body::DeleteSessions { .. } | Body::DeleteFile { .. }
                    ) {
                        crate::routes::handle_tab(event, window, cx);
                        return;
                    }
                    let Body::Choices {
                        items, selected, ..
                    } = &mut dialog.body
                    else {
                        return;
                    };
                    if event.keystroke.modifiers != Modifiers::none() {
                        return;
                    }
                    if let Some(search) = &mut dialog.search {
                        let edited = match event.keystroke.key.as_str() {
                            "backspace" => {
                                search.pop();
                                true
                            }
                            "up" | "down" | "enter" => false,
                            _ => {
                                if let Some(text) = &event.keystroke.key_char {
                                    search.push_str(text);
                                    true
                                } else {
                                    false
                                }
                            }
                        };
                        if edited {
                            *selected = items
                                .iter()
                                .position(|item| item.matches_search(search))
                                .unwrap_or(0);
                            dialog.scroll.scroll_to_item(0);
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                    }
                    let visible: Vec<_> = items
                        .iter()
                        .enumerate()
                        .filter_map(|(index, item)| {
                            dialog
                                .search
                                .as_deref()
                                .is_none_or(|query| item.matches_search(query))
                                .then_some(index)
                        })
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
                    .child(self.title),
            )
            .children(
                self.search
                    .as_ref()
                    .map(|query| hint(&theme, format!("Search  {query}"))),
            )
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
