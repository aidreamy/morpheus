use gpui::{
    App, ClickEvent, Div, FontWeight, Pixels, ScrollHandle, Stateful, Window, div, prelude::*, px,
};

pub(crate) use morpheus::commands::Command;
use morpheus::coordinator::agent_commands::{
    COMMAND_GROUPS, CommandGroup, external_extras, is_blocked, option_for_group, published_command,
    resolve,
};
use morpheus::coordinator::turn::{ConfigTarget, match_option};
use morpheus::skill_command::{self, SkillEntry};
use morpheus_agents::events::{AgentCommand, AgentConfigOption};
use tokio::sync::oneshot;

use crate::{component::spinner::spinner, theme::Theme};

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

fn command_name(command: Command) -> &'static str {
    match command {
        Command::Wallpaper => "wallpapers",
        _ => command.metadata().0,
    }
}

fn builtin(name: &str) -> Option<Command> {
    if name.eq_ignore_ascii_case(command_name(Command::Wallpaper)) {
        return Some(Command::Wallpaper);
    }
    Command::from_name(&name.to_ascii_lowercase())
}

pub(crate) fn wallpaper_argument(text: &str) -> Option<&str> {
    let (name, args) = parsed(text)?;
    (builtin(name) == Some(Command::Wallpaper)).then_some(args)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    Builtin(Command),
    Config(&'static CommandGroup),
    Native(AgentCommand),
    Skill(SkillEntry),
}

impl Entry {
    fn label(&self) -> (String, &str) {
        match self {
            Self::Builtin(command) => {
                let name = command_name(*command);
                let description = if *command == Command::Wallpaper {
                    "Change the chat wallpaper"
                } else {
                    command.metadata().1
                };
                (format!("/{name}"), description)
            }
            Self::Config(group) => (format!("/{}", group.id), group.desc),
            Self::Native(command) => (format!("/{}", command.name), &command.description),
            Self::Skill(skill) => (
                format!("/{}", skill.command_name()),
                &skill.description,
            ),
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
    native_options: Vec<AgentConfigOption>,
    native_agent: String,
    native_loading: bool,
    native_compaction: bool,
    pending_catalog: Option<oneshot::Sender<()>>,
    skills: Vec<SkillEntry>,
}

impl Menu {
    pub(crate) fn set_local_pane(&mut self) {
        self.local_pane = true;
    }

    pub(crate) fn set_native_context(
        &mut self,
        commands: Vec<AgentCommand>,
        options: Vec<AgentConfigOption>,
        agent: String,
        loading: bool,
    ) {
        if self.native_agent != agent {
            self.cancel_pending();
        }
        if self.native != commands || self.native_options != options || self.native_agent != agent {
            self.native = commands;
            self.native_options = options;
            self.native_agent = agent;
            self.selected = 0;
            self.scroll.scroll_to_item(0);
        }
        self.native_loading = loading;
        if !loading && let Some(pending) = self.pending_catalog.take() {
            let _ = pending.send(());
        }
    }

    pub(crate) fn set_native_compaction(&mut self, supported: bool) {
        self.native_compaction = supported;
    }

    pub(crate) fn waits_for_catalog(&self, text: &str) -> bool {
        self.native_loading
            && (self.forced
                || parsed(text).is_some_and(|(name, _)| {
                    skill_command::menu_query(text).is_none()
                        && skill_command::name_from_command(name).is_none()
                        && match builtin(name) {
                            Some(Command::Compact) => !self.native_compaction,
                            None | Some(Command::Models) => true,
                            _ => false,
                        }
                }))
    }

    pub(crate) fn shows_loading(&self, text: &str) -> bool {
        !self.dismissed && self.waits_for_catalog(text)
    }

    pub(crate) fn wait_for_catalog(&mut self, text: &str) -> Option<oneshot::Receiver<()>> {
        if self.forced || !self.waits_for_catalog(text) || parsed(text)?.0.is_empty() {
            return None;
        }
        self.dismissed = false;
        let (sender, receiver) = oneshot::channel();
        self.pending_catalog = Some(sender);
        Some(receiver)
    }

    pub(crate) fn cancel_pending(&mut self) {
        self.pending_catalog = None;
    }

    fn config_group_available(&self, group: &CommandGroup) -> bool {
        option_for_group(group, &self.native_options).is_some()
    }

    fn local_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Command::ALL
            .iter()
            .copied()
            .filter(|command| self.offers(*command))
            .map(|command| command.metadata().0.to_string())
            .collect();
        if self.offers(Command::Wallpaper) {
            names.push(command_name(Command::Wallpaper).into());
        }
        names.push("manager".to_string());
        names.push("harness".to_string());
        names
    }

    fn visible_native(&self) -> Vec<AgentCommand> {
        external_extras(
            &self.native,
            &self.native_agent,
            &self.native_options,
            &self.local_names(),
        )
    }

    pub(crate) fn set_skills(&mut self, skills: Vec<SkillEntry>) {
        if self.skills != skills {
            self.skills = skills;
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
            Command::Models => {
                !self.confidence
                    || match_option(&self.native_options, ConfigTarget::ByCategory("model"))
                        .is_some_and(|option| !option.values.is_empty())
            }
            Command::Compact | Command::Export => !self.confidence,
            _ => {
                !self.local_pane
                    && (!self.pane || command.metadata().2 == morpheus::commands::Scope::Global)
                    && crate::app::offers_command(command)
            }
        }
    }

    pub(crate) fn input_changed(&mut self) {
        self.cancel_pending();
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
        let open = self.shows_loading(text) || !self.options(text).is_empty();
        if open {
            self.cancel_pending();
            self.dismissed = true;
            self.forced = false;
        }
        open
    }

    pub(crate) fn options(&self, text: &str) -> Vec<Entry> {
        if self.dismissed {
            return Vec::new();
        }
        if !self.forced
            && let Some(query) = skill_command::menu_query(text)
        {
            return self
                .skills
                .iter()
                .filter(|skill| skill_command::matches_name(&skill.name, query))
                .cloned()
                .map(Entry::Skill)
                .collect();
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
        let mut entries: Vec<Entry> = Command::ALL
            .iter()
            .copied()
            .filter(|command| self.offers(*command) && command_name(*command).contains(&query))
            .map(Entry::Builtin)
            .collect();
        entries.extend(
            COMMAND_GROUPS
                .iter()
                .filter(|group| {
                    self.config_group_available(group)
                        && !Command::from_name(group.id).is_some_and(|builtin| self.offers(builtin))
                        && group.id.contains(&query)
                })
                .map(Entry::Config),
        );
        entries.extend(
            self.visible_native()
                .into_iter()
                .filter(|command| command.name.to_ascii_lowercase().contains(&query))
                .map(Entry::Native),
        );
        entries
    }

    fn exact(&self, name: &str) -> Option<Entry> {
        if matches!(name.to_ascii_lowercase().as_str(), "manager" | "harness") {
            return builtin(name)
                .filter(|command| self.offers(*command))
                .map(Entry::Builtin);
        }
        builtin(name)
            .filter(|command| self.offers(*command))
            .map(Entry::Builtin)
            .or_else(|| {
                let group = resolve(name)?;
                self.config_group_available(group)
                    .then_some(Entry::Config(group))
            })
            .or_else(|| {
                published_command(&self.native, name)
                    .filter(|command| !is_blocked(&self.native_agent, &command.name))
                    .cloned()
                    .map(Entry::Native)
            })
            .or_else(|| {
                let skill_name = skill_command::name_from_command(name)?;
                self.skills
                    .iter()
                    .find(|skill| skill.name.eq_ignore_ascii_case(skill_name))
                    .cloned()
                    .map(Entry::Skill)
            })
    }

    pub(crate) fn submit<'a>(&self, text: &'a str) -> Option<(Entry, &'a str)> {
        if self.waits_for_catalog(text) {
            return None;
        }
        let selected = || {
            self.options(text)
                .into_iter()
                .nth(self.selected)
                .map(|entry| (entry, ""))
        };
        if self.forced {
            selected()
        } else {
            self.typed_submission(text).or_else(selected)
        }
    }

    pub(crate) fn deferred_submission<'a>(&self, text: &'a str) -> Option<(Entry, &'a str)> {
        if self.dismissed || self.waits_for_catalog(text) {
            return None;
        }
        self.typed_submission(text)
    }

    fn typed_submission<'a>(&self, text: &'a str) -> Option<(Entry, &'a str)> {
        let (name, args) = parsed(text)?;
        let entry = self.exact(name).or_else(|| {
            builtin(name)
                .filter(|command| {
                    !self.pane || matches!(command, Command::Manager | Command::Harness)
                })
                .map(Entry::Builtin)
        })?;
        Some((entry, args))
    }

    pub(crate) fn consumes_draft(&self) -> bool {
        !self.forced
    }

    pub(crate) fn move_selection(&mut self, text: &str, down: bool) -> bool {
        if self.shows_loading(text) {
            return true;
        }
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
    ) -> Option<Stateful<Div>>
    where
        F: Fn(Entry, &ClickEvent, &mut Window, &mut App) + Clone + 'static,
    {
        let loading = self.shows_loading(text);
        let options = if loading {
            Vec::new()
        } else {
            self.options(text)
        };
        if !loading && options.is_empty() {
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
                        .when(loading, |list| {
                            list.child(
                                div().px(px(10.)).py(px(6.)).child(spinner(theme.muted, 14.)),
                            )
                        })
                        .children(options.into_iter().enumerate().map(|(index, command)| {
                            let (label, description) = command.label();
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
                                                .child(label),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .line_height(px(16.))
                                                .text_color(theme.muted)
                                                .child(description.to_owned()),
                                        ),
                                )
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
    fn external_models_waits_for_catalog() {
        let mut menu = Menu::default();
        menu.set_native_context(vec![], vec![], "claude".into(), true);
        assert!(menu.shows_loading("/models"));
        assert!(menu.submit("/models").is_none());
        assert_eq!(
            menu.submit("/harness"),
            Some((Entry::Builtin(Command::Harness), ""))
        );
        assert!(menu.waits_for_catalog("/compact"));
        menu.set_native_compaction(true);
        assert_eq!(
            menu.submit("/compact"),
            Some((Entry::Builtin(Command::Compact), ""))
        );
        let mut ready = menu.wait_for_catalog("/models").unwrap();
        assert_eq!(ready.try_recv(), Err(oneshot::error::TryRecvError::Empty));

        menu.set_native_context(vec![], vec![], "claude".into(), false);
        assert_eq!(ready.try_recv(), Ok(()));
        assert!(!menu.shows_loading("/models"));
        assert_eq!(
            menu.deferred_submission("/models"),
            Some((Entry::Builtin(Command::Models), ""))
        );
    }

    #[test]
    fn external_command_arrival_resolves_the_original_spelling_and_arguments() {
        let mut menu = Menu::default();
        menu.set_target(true, true);
        menu.set_native_context(vec![], vec![], "claude".into(), true);
        let draft = "/models fast";
        let mut ready = menu.wait_for_catalog(draft).unwrap();
        let model = AgentCommand {
            name: "model".into(),
            description: String::new(),
            input_hint: None,
        };
        menu.set_native_context(vec![model.clone()], vec![], "claude".into(), false);

        assert_eq!(ready.try_recv(), Ok(()));
        assert_eq!(
            menu.deferred_submission(draft),
            Some((Entry::Native(model), "fast"))
        );
    }

    #[test]
    fn editing_or_dismissing_the_menu_cancels_submission() {
        let mut menu = Menu::default();
        menu.set_native_context(vec![], vec![], "claude".into(), true);
        let mut edited = menu.wait_for_catalog("/models").unwrap();
        menu.input_changed();
        assert_eq!(edited.try_recv(), Err(oneshot::error::TryRecvError::Closed));

        let mut dismissed = menu.wait_for_catalog("/models").unwrap();
        assert!(menu.dismiss("/models"));
        menu.set_native_context(vec![], vec![], "claude".into(), false);
        assert_eq!(dismissed.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        assert!(menu.options("/models").is_empty());
        assert!(menu.deferred_submission("/models").is_none());
    }

    #[test]
    fn blocked_external_commands_stay_hidden_with_arguments() {
        let mut menu = Menu::default();
        menu.set_native_context(
            vec![AgentCommand {
                name: "permission-mode".into(),
                description: "Select permissions".into(),
                input_hint: Some("mode".into()),
            }],
            vec![],
            "claude".into(),
            false,
        );
        assert!(menu.options("/permission-mode auto").is_empty());
        assert!(menu.submit("/permission-mode auto").is_none());
    }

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
        menu.set_native_context(
            vec![
                native.clone(),
                AgentCommand {
                    name: "confidence".into(),
                    description: String::new(),
                    input_hint: None,
                },
            ],
            vec![],
            "claude".into(),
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
        menu.set_native_context(vec![], vec![], String::new(), false);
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
        assert_eq!(
            menu.options("/wallpapers"),
            [Entry::Builtin(Command::Wallpaper)]
        );
        for text in ["/close", "/stop", "/sidebar", "/right-panel"] {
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
            menu.submit("/wallpapers off"),
            Some((Entry::Builtin(Command::Wallpaper), "off"))
        );
        assert_eq!(
            menu.submit(r#"/wallpaper "wall art.png" -20,10"#),
            Some((
                Entry::Builtin(Command::Wallpaper),
                r#""wall art.png" -20,10"#
            ))
        );
        assert_eq!(menu.submit("/tmp/my-tree"), None);
        assert_eq!(menu.submit("/models\nDocument these commands."), None);
    }

    #[test]
    fn skill_mode_lists_only_skills_after_the_colon_and_filters_by_name() {
        let mut menu = Menu::default();
        menu.set_skills(vec![
            SkillEntry {
                name: "code-review".into(),
                description: "Review changes".into(),
            },
            SkillEntry {
                name: "deploy".into(),
                description: "Deploy the app".into(),
            },
        ]);
        assert_eq!(
            menu.options("/skill:"),
            [
                Entry::Skill(SkillEntry {
                    name: "code-review".into(),
                    description: "Review changes".into(),
                }),
                Entry::Skill(SkillEntry {
                    name: "deploy".into(),
                    description: "Deploy the app".into(),
                }),
            ]
        );
        assert_eq!(
            menu.options("/skill:dep"),
            [Entry::Skill(SkillEntry {
                name: "deploy".into(),
                description: "Deploy the app".into(),
            })]
        );
        assert_eq!(
            menu.options("/skill"),
            [Entry::Builtin(Command::Skill)],
            "without the colon the normal `/skill` command is offered again"
        );
        assert_eq!(
            menu.submit("/skill:dep"),
            Some((
                Entry::Skill(SkillEntry {
                    name: "deploy".into(),
                    description: "Deploy the app".into(),
                }),
                ""
            ))
        );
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
