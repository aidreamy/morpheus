use gpui::{App, ClickEvent, FontWeight, Pixels, ScrollHandle, Window, div, prelude::*, px};

pub(crate) use morpheus::commands::Command;
use morpheus_agents::events::AgentCommand;

use crate::theme::Theme;

fn parsed(text: &str) -> Option<(&str, &str)> {
    let command = text.trim().strip_prefix('/')?;
    if command.contains(['\n', '\r']) {
        return None;
    }
    let (name, args) = command
        .split_once(char::is_whitespace)
        .unwrap_or((command, ""));
    Some((name, args.trim_start()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    Builtin(Command),
    Native(AgentCommand),
}

impl Entry {
    fn label(&self) -> (&str, &str) {
        match self {
            Self::Builtin(command) => {
                let (name, description, _) = command.metadata();
                (name, description)
            }
            Self::Native(command) => (&command.name, &command.description),
        }
    }
}

#[derive(Default)]
pub(crate) struct Menu {
    forced: bool,
    dismissed: bool,
    selected: usize,
    scroll: ScrollHandle,
    pane: bool,
    confidence: bool,
    local_pane: bool,
    native: Vec<AgentCommand>,
    native_models: bool,
}

impl Menu {
    pub(crate) fn set_local_pane(&mut self) {
        self.local_pane = true;
    }

    pub(crate) fn set_native(&mut self, commands: Vec<AgentCommand>, models: bool) {
        if self.native != commands || self.native_models != models {
            self.native = commands;
            self.native_models = models;
            self.input_changed();
        }
    }

    pub(crate) fn set_target(&mut self, pane: bool, confidence: bool) {
        if (self.pane, self.confidence) != (pane, confidence) {
            self.pane = pane;
            self.confidence = confidence;
            self.input_changed();
        }
    }

    fn offers(&self, command: Command) -> bool {
        match command {
            Command::Cwd => self.pane,
            Command::Worktree => true,
            Command::Confidence => self.confidence,
            Command::Manager => self.pane || self.local_pane,
            Command::Harness => !self.pane && !self.local_pane,
            Command::Models => !self.confidence || self.native_models,
            Command::Compact | Command::Export => !self.confidence,
            _ => {
                !self.local_pane
                    && (!self.pane || command.metadata().2 == morpheus::commands::Scope::Global)
                    && crate::app::offers_command(command)
            }
        }
    }

    pub(crate) fn input_changed(&mut self) {
        self.forced = false;
        self.dismissed = false;
        self.selected = 0;
        self.scroll.scroll_to_item(0);
    }

    pub(crate) fn is_forced(&self) -> bool {
        self.forced
    }

    pub(crate) fn toggle(&mut self, text: &str) {
        if !self.dismiss(text) {
            self.input_changed();
            self.forced = true;
        }
    }

    pub(crate) fn dismiss(&mut self, text: &str) -> bool {
        let open = !self.options(text).is_empty();
        if open {
            self.dismissed = true;
            self.forced = false;
        }
        open
    }

    pub(crate) fn options(&self, text: &str) -> Vec<Entry> {
        if self.dismissed {
            return Vec::new();
        }
        let query = if self.forced {
            ""
        } else if let Some((name, args)) = parsed(text) {
            if !args.is_empty() {
                return self.exact(name).into_iter().collect();
            }
            name
        } else {
            return Vec::new();
        };
        let query = query.to_ascii_lowercase();
        Command::ALL
            .iter()
            .copied()
            .filter(|command| self.offers(*command) && command.metadata().0.contains(&query))
            .map(Entry::Builtin)
            .chain(
                self.native
                    .iter()
                    .filter(|command| {
                        let name = command.name.to_ascii_lowercase();
                        name.contains(&query)
                            && !matches!(name.as_str(), "manager" | "harness")
                            && !Command::from_name(&name)
                                .is_some_and(|builtin| self.offers(builtin))
                    })
                    .cloned()
                    .map(Entry::Native),
            )
            .collect()
    }

    fn exact(&self, name: &str) -> Option<Entry> {
        if matches!(name.to_ascii_lowercase().as_str(), "manager" | "harness") {
            return Command::from_name(&name.to_ascii_lowercase())
                .filter(|command| self.offers(*command))
                .map(Entry::Builtin);
        }
        Command::from_name(&name.to_ascii_lowercase())
            .filter(|command| self.offers(*command))
            .map(Entry::Builtin)
            .or_else(|| {
                self.native
                    .iter()
                    .find(|command| command.name.eq_ignore_ascii_case(name))
                    .cloned()
                    .map(Entry::Native)
            })
    }

    pub(crate) fn submit<'a>(&self, text: &'a str) -> Option<(Entry, &'a str)> {
        let selected = || {
            self.options(text)
                .into_iter()
                .nth(self.selected)
                .map(|entry| (entry, ""))
        };
        if self.forced {
            selected()
        } else {
            parsed(text)
                .and_then(|(name, args)| {
                    self.exact(name)
                        .or_else(|| {
                            Command::from_name(&name.to_ascii_lowercase())
                                .filter(|command| {
                                    !self.pane
                                        || matches!(command, Command::Manager | Command::Harness)
                                })
                                .map(Entry::Builtin)
                        })
                        .map(|entry| (entry, args))
                })
                .or_else(selected)
        }
    }

    pub(crate) fn consumes_draft(&self) -> bool {
        !self.forced
    }

    pub(crate) fn move_selection(&mut self, text: &str, down: bool) -> bool {
        let count = self.options(text).len();
        if count == 0 {
            return false;
        }
        self.selected = (self.selected + if down { 1 } else { count - 1 }) % count;
        self.scroll.scroll_to_item(self.selected);
        true
    }

    pub(crate) fn render<F>(
        &self,
        theme: Theme,
        text: &str,
        height: Pixels,
        on_pick: F,
    ) -> Option<impl IntoElement>
    where
        F: Fn(Entry, &ClickEvent, &mut Window, &mut App) + Clone + 'static,
    {
        let options = self.options(text);
        if options.is_empty() {
            return None;
        }

        Some(
            div()
                .id("slash-menu")
                .flex()
                .flex_col()
                .min_h_0()
                .w_full()
                .mb(px(8.))
                .rounded(px(14.))
                .border_1()
                .border_color(theme.menu_border)
                .bg(theme.menu)
                .shadow_md()
                .block_mouse_except_scroll()
                .child(
                    div()
                        .id("command-options")
                        .min_h_0()
                        .max_h(height)
                        .p(px(5.))
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .children(options.into_iter().enumerate().map(|(index, command)| {
                            let (name, description) = command.label();
                            let shortcut = (command == Entry::Builtin(Command::New)).then_some(
                                if cfg!(target_os = "macos") {
                                    "⌘T"
                                } else {
                                    "Ctrl+T"
                                },
                            );
                            let on_pick = on_pick.clone();
                            div()
                                .id(("slash-command", index))
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(px(8.))
                                .cursor_pointer()
                                .when(index == self.selected, |row| row.bg(theme.selected))
                                .hover(move |style| style.bg(theme.hover))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_size(px(14.))
                                                .line_height(px(19.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.text)
                                                .child(format!("/{name}")),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .line_height(px(16.))
                                                .text_color(theme.muted)
                                                .child(description.to_owned()),
                                        ),
                                )
                                .children(shortcut.map(|shortcut| {
                                    div()
                                        .flex_shrink_0()
                                        .px(px(6.))
                                        .py(px(2.))
                                        .rounded(px(5.))
                                        .border_1()
                                        .border_color(theme.focus)
                                        .text_size(px(11.))
                                        .text_color(theme.text)
                                        .child(shortcut)
                                }))
                                .on_click(move |event, window, cx| {
                                    on_pick(command.clone(), event, window, cx)
                                })
                        })),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_menu_uses_native_commands_and_reserves_local_commands() {
        let native = AgentCommand {
            name: "models".into(),
            description: "Select an ACP model".into(),
            input_hint: Some("model".into()),
        };
        let mut menu = Menu::default();
        assert!(menu.options("/confidence").is_empty());
        menu.set_target(true, true);
        menu.set_native(
            vec![
                native.clone(),
                AgentCommand {
                    name: "confidence".into(),
                    description: String::new(),
                    input_hint: None,
                },
            ],
            false,
        );
        assert_eq!(
            menu.options("/confidence"),
            [Entry::Builtin(Command::Confidence)]
        );
        assert_eq!(
            menu.submit("/confidence claude#2 high"),
            Some((Entry::Builtin(Command::Confidence), "claude#2 high")),
        );
        assert_eq!(
            menu.submit("/MODELS claude"),
            Some((Entry::Native(native), "claude"))
        );
        menu.set_target(false, false);
        menu.set_native(Vec::new(), false);
        assert_eq!(menu.options("/models"), [Entry::Builtin(Command::Models)]);
    }

    #[test]
    fn desktop_menu_offers_terminal_commands_with_desktop_handlers() {
        let menu = Menu::default();
        assert_eq!(menu.options("/themes"), [Entry::Builtin(Command::Themes)]);
        assert_eq!(menu.options("/rename"), [Entry::Builtin(Command::Rename)]);
        assert_eq!(
            menu.options("/toolcall"),
            [Entry::Builtin(Command::ToolCall)]
        );
        assert_eq!(menu.options("/CALL"), [Entry::Builtin(Command::ToolCall)]);
        assert_eq!(
            menu.options("/worktree"),
            [Entry::Builtin(Command::Worktree)]
        );
        assert_eq!(
            menu.options("/worktree list"),
            [Entry::Builtin(Command::Worktree)]
        );
        assert_eq!(menu.options("/agents"), [Entry::Builtin(Command::Agents)]);
        for text in ["/close", "/stop", "/sidebar", "/right-panel", "/wallpaper"] {
            assert!(menu.options(text).is_empty());
        }
    }

    #[test]
    fn complete_commands_and_arguments_resolve_after_dismissing_the_menu() {
        let mut menu = Menu::default();
        assert!(menu.dismiss("/models"));
        assert_eq!(
            menu.submit("/models "),
            Some((Entry::Builtin(Command::Models), ""))
        );
        assert_eq!(
            menu.submit(" /models  auto "),
            Some((Entry::Builtin(Command::Models), "auto"))
        );
        assert_eq!(
            menu.submit(r#"/worktree add "/tmp/my tree" branch"#),
            Some((
                Entry::Builtin(Command::Worktree),
                r#"add "/tmp/my tree" branch"#
            )),
        );
        assert_eq!(
            menu.submit("/wallpaper off"),
            Some((Entry::Builtin(Command::Wallpaper), "off"))
        );
        assert_eq!(menu.submit("/tmp/my-tree"), None);
        assert_eq!(menu.submit("/models\nDocument these commands."), None);
    }

    #[test]
    fn command_palette_preserves_the_current_draft() {
        let mut menu = Menu::default();
        menu.toggle("/tmp/path");
        assert_eq!(
            menu.submit("/tmp/path"),
            Some((Entry::Builtin(Command::Models), ""))
        );
        assert!(!menu.consumes_draft());
    }
}
