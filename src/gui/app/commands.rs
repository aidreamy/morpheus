use std::sync::Arc;

use aiface::connector::ToolCallMode;
use gpui::{
    AnyView, App, ClipboardItem, Context, Entity, EntityId, EventEmitter, FocusHandle,
    NavigationDirection, Subscription, Window, prelude::*,
};
use morpheus::{
    ModelEntry, agent_profiles::ConfidenceCommand, assembly::config::AgentConfig,
    commands::Command, config, coordinator::turn::ConfigTarget,
    session::{external::OpenCodeCompaction, store::SessionStore},
    setup::Setup,
    tools_config::save_tool_call_mode,
};

use super::{Desktop, navigation::Page};
use crate::{
    component::toast::{Toast, ToastVariant},
    keymap::{ChooseModel, MessageHistory, OpenAgentConfig, PaneMessageHistory, RunCommand},
    routes::{
        Saved,
        download::Download,
        issues::{Issues, Navigate},
        preferences::Preferences,
        providers::Providers,
        router::Router,
        session::{Chat, ConfidenceTarget},
        settings::Settings,
    },
    ui::command_dialog::{CommandDialog, Confirmed, PaneAction},
};

pub(super) struct Route {
    pub(super) view: AnyView,
    _event: Subscription,
}

pub(super) struct ActiveDialog {
    pub(super) view: Entity<CommandDialog>,
    _confirmed: Subscription,
    return_focus: Option<FocusHandle>,
}

fn unavailable(command: Command) -> Option<&'static str> {
    match command {
        Command::Download => (!cfg!(feature = "speak") && !cfg!(feature = "listen"))
            .then_some("Model downloads require a build with speech support."),
        Command::Voice => {
            if cfg!(feature = "speak") {
                None
            } else {
                Some("Automatic speech requires a build with voice support.")
            }
        }
        Command::Background
        | Command::Bell
        | Command::Spinner
        | Command::Sessions => Some("This command controls the terminal interface."),
        Command::Manager => None,
        Command::Harness => None,
        Command::Skill => None,
        Command::Themes
        | Command::Wallpaper
        | Command::New
        | Command::Agents
        | Command::Models
        | Command::Compact
        | Command::Export
        | Command::Router
        | Command::Stations
        | Command::Providers
        | Command::Settings
        | Command::Issues
        | Command::Tools
        | Command::ToolCall
        | Command::Rename
        | Command::Worktree
        | Command::Cwd
        | Command::Confidence
        | Command::Undo => None,
    }
}

pub(crate) fn offers_command(command: Command) -> bool {
    unavailable(command).is_none()
}

impl Desktop {
    pub(super) fn run_command(
        &mut self,
        command: Command,
        args: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_command_for(command, args, None, window, cx);
    }

    pub(super) fn run_prompt_command(
        &mut self,
        command: &RunCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.chats[self.active].read(cx).command_pane(command.2, cx);
        self.run_command_for(command.0, &command.1, pane, window, cx);
    }

    pub(super) fn open_prompt_config(
        &mut self,
        action: &OpenAgentConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chat = self.chats[self.active].clone();
        let pane = chat.read(cx).command_pane(action.1, cx);
        self.open_agent_config(action.0, pane, window, cx);
    }

    fn open_agent_config(
        &mut self,
        target: ConfigTarget,
        pane: Option<EntityId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chat = self.chats[self.active].clone();
        let option = match pane {
            Some(pane) => chat.read(cx).external_config_option(pane, target, cx),
            None => chat.read(cx).primary_config_option(target),
        };
        let Some(option) = option else {
            self.toast_active(
                Toast::new(
                    "The agent has not advertised choices for this control.",
                    ToastVariant::Warning,
                )
                .title("Agent settings"),
                cx,
            );
            return;
        };
        self.show_dialog(window, cx, |cx| {
            if target == ConfigTarget::ByCategory("model") {
                CommandDialog::external_models(pane, option, cx)
            } else {
                CommandDialog::external_option(format!("Agent {}", option.name), pane, option, cx)
            }
        });
    }

    fn submit_external_command(
        &mut self,
        chat: &Entity<Chat>,
        pane: Option<EntityId>,
        name: &str,
        args: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let context = if let Some(pane_id) = pane {
            chat.read(cx).external_pane_context(pane_id, cx)
        } else if *chat.read(cx).primary_harness()
            != morpheus::session::execution::PrimaryHarness::Morpheus
        {
            chat.read(cx)
                .primary_metadata()
                .map(|metadata| (metadata.options.clone(), metadata.commands.clone()))
        } else {
            None
        };
        let Some((options, commands)) = context else {
            return false;
        };
        let Some(morpheus::coordinator::agent_commands::ExternalAction::Command(command)) =
            morpheus::coordinator::agent_commands::resolve_external(name, &options, &commands)
        else {
            return false;
        };
        let published = &command.name;
        let text = if args.is_empty() {
            format!("/{published}")
        } else {
            format!("/{published} {args}")
        };
        chat.update(cx, |chat, cx| chat.submit_external_command(pane, text, cx));
        true
    }

    fn run_command_for(
        &mut self,
        command: Command,
        args: &str,
        pane: Option<gpui::EntityId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chat = self.chats[self.active].clone();
        if let Some(message) = unavailable(command) {
            chat.update(cx, |chat, cx| {
                chat.toast(
                    Toast::new(message, ToastVariant::Warning)
                        .title("Unavailable")
                        .duration(std::time::Duration::from_secs(4)),
                    cx,
                )
            });
            return;
        }

        match (command, args) {
            (Command::Manager, "") if let Some(pane) = pane => {
                if let Err(message) =
                    chat.update(cx, |chat, cx| chat.update_manager(pane, None, cx))
                {
                    self.toast_active(
                        Toast::new(message, ToastVariant::Warning).title("Manager"),
                        cx,
                    );
                }
            }
            (Command::Manager, variant @ ("add" | "edit")) if let Some(pane) = pane => {
                match chat
                    .read(cx)
                    .manager_scope_options(pane, variant == "edit", cx)
                {
                    Ok(options) => {
                        self.show_dialog(window, cx, |cx| {
                            CommandDialog::manager_scope(pane, options, cx)
                        });
                    }
                    Err(message) => self.toast_active(
                        Toast::new(message, ToastVariant::Warning).title("Manager"),
                        cx,
                    ),
                }
            }
            (Command::Harness, "") if pane.is_none() => {
                let current = chat.read(cx).primary_harness().clone();
                self.show_dialog(window, cx, |cx| {
                    CommandDialog::primary_harness(&current, cx)
                });
            }
            (Command::Harness, _) => {
                let message = if pane.is_some() {
                    "Focus the primary chat to select its harness."
                } else {
                    "Use /harness on its own."
                };
                self.toast_active(
                    Toast::new(message, ToastVariant::Warning).title("Primary harness"),
                    cx,
                );
            }
            (Command::Manager, _) => {
                let message = if pane.is_none() {
                    "Focus an agent pane to change its Manager role."
                } else {
                    "Usage: /manager, /manager add, or /manager edit"
                };
                self.toast_active(
                    Toast::new(message, ToastVariant::Warning).title("Manager"),
                    cx,
                );
            }
            (Command::Models, args)
                if pane.is_none()
                    && *chat.read(cx).primary_harness()
                        != morpheus::session::execution::PrimaryHarness::Morpheus =>
            {
                if let Some(option) = chat.read(cx).primary_model_option() {
                    if args.is_empty() {
                        self.show_dialog(window, cx, |cx| {
                            CommandDialog::external_models(None, option, cx)
                        });
                    } else if let Err(error) = chat.update(cx, |chat, cx| {
                        chat.select_primary_model(&option.id, args, cx)
                    }) {
                        self.toast_active(
                            Toast::new(error, ToastVariant::Warning).title("Agent model"),
                            cx,
                        );
                    }
                } else if !self.submit_external_command(&chat, None, "models", args, cx) {
                    self.toast_active(Toast::new(
                        "The external harness has not advertised model choices. Use its own controls if it does not offer them here.",
                        ToastVariant::Warning,
                    ).title("Agent model"), cx);
                }
            }
            (Command::Models, "") => {
                if let Some(chat) = self.morpheus_target(pane, cx) {
                    chat.update(cx, |chat, cx| chat.open_models(window, cx));
                } else if let Some(pane) = pane
                    && let Some(option) = chat.read(cx).external_model_option(pane, cx)
                {
                    self.show_dialog(window, cx, |cx| {
                        CommandDialog::external_models(Some(pane), option, cx)
                    });
                } else if pane.is_some() {
                    self.submit_external_command(&chat, pane, "models", "", cx);
                }
            }
            (Command::Models, args) => {
                if let Some(chat) = self.morpheus_target(pane, cx) {
                    self.select_model(&chat, args, cx);
                } else if let Some(pane) = pane {
                    if let Some(option) = chat.read(cx).external_model_option(pane, cx) {
                        if let Err(message) = chat.update(cx, |chat, cx| {
                            chat.select_external_model(pane, &option.id, args, cx)
                        }) {
                            self.toast_active(
                                Toast::new(message, ToastVariant::Warning).title("Agent model"),
                                cx,
                            );
                        }
                    } else {
                        self.submit_external_command(&chat, Some(pane), "models", args, cx);
                    }
                }
            }
            (Command::Worktree, args) => self.run_worktree(args, pane, window, cx),
            (Command::Cwd, args) => {
                chat.update(cx, |chat, cx| chat.set_focused_pane_cwd(pane, args, cx))
            }
            (Command::Confidence, args) => self.run_confidence(args, pane, window, cx),
            (Command::Agents, args) if args.split_whitespace().next() == Some("manager") => {
                self.toast_active(
                    Toast::new(
                        "Focus an agent pane and use /manager.",
                        ToastVariant::Warning,
                    )
                    .title("Agents"),
                    cx,
                );
            }
            (Command::Agents, args) => {
                chat.update(cx, |chat, cx| chat.open_agents(args, window, cx))
            }
            (Command::Wallpaper, args) => {
                let chat = chat.read(cx);
                let base = chat
                    .worktree_target(pane, cx)
                    .map(|(cwd, _, _)| cwd)
                    .unwrap_or_else(|| chat.cwd().into());
                self.run_wallpaper(args, base, window, cx);
            }
            (_, args) if !args.is_empty() => {
                let name = command.metadata().0;
                chat.update(cx, |chat, cx| {
                    chat.toast(
                        Toast::new(format!("Use /{name} on its own."), ToastVariant::Warning)
                            .title("Command")
                            .duration(std::time::Duration::from_secs(4)),
                        cx,
                    )
                });
            }
            (Command::Themes, _) => {
                let current = Setup::load().appearance.theme;
                let current = if current.is_empty() {
                    "morpheus"
                } else {
                    &current
                };
                self.show_dialog(window, cx, |cx| CommandDialog::themes(current, cx));
            }
            (Command::New, _) => self.open_chat_for_current_harness(window, cx),
            (Command::Compact, args) => {
                if (pane.is_some()
                    || !OpenCodeCompaction::supports(chat.read(cx).primary_harness()))
                    && self.submit_external_command(&chat, pane, "compact", args, cx)
                {
                    return;
                }
                if let Some(chat) = self.morpheus_target(pane, cx) {
                    chat.update(cx, |chat, cx| chat.compact(cx));
                }
            }
            (Command::Export, _) => {
                if let Some(chat) = self.morpheus_target(pane, cx) {
                    chat.update(cx, |chat, cx| chat.export(cx));
                }
            }
            (Command::Undo, _) => self.open_undo(window, cx),
            (Command::Router, _) => self.open_page(Page::Router, window, cx),
            (Command::Stations, _) => {
                let Some(target) = self.morpheus_target(pane, cx) else {
                    self.toast_active(
                        Toast::new(
                            "Stations apply to Morpheus chats, not external agent panes.",
                            ToastVariant::Warning,
                        )
                        .title("Station"),
                        cx,
                    );
                    return;
                };
                let current = target.read(cx).station().to_string();
                let stations = Setup::load().stations;
                self.show_dialog(window, cx, |cx| {
                    CommandDialog::stations(pane, &stations, &current, cx)
                });
            }
            (Command::Providers, _) => self.open_page(Page::Providers, window, cx),
            (Command::Issues, _) => self.open_page(Page::Issues, window, cx),
            (Command::Settings, _) => self.open_page(Page::Settings, window, cx),
            (Command::Tools, _) => self.open_page(Page::Tools, window, cx),
            (Command::ToolCall, _) => {
                let mode = chat.read(cx).tool_call_mode();
                self.show_dialog(window, cx, |cx| CommandDialog::tool_call(mode, cx));
            }
            (Command::Download, _) => self.open_page(Page::Download, window, cx),
            (Command::Voice, _) => {
                let mut setup = Setup::load();
                setup.tts.toggle_auto_generate();
                let toast = if setup.save() {
                    self.reload_configuration(&setup, cx);
                    Toast::new(
                        if setup.tts.auto_generate {
                            "Automatic speech enabled."
                        } else {
                            "Automatic speech disabled."
                        },
                        ToastVariant::Info,
                    )
                } else {
                    Toast::new(
                        "Could not save automatic speech settings.",
                        ToastVariant::Warning,
                    )
                };
                self.toast_active(
                    toast
                        .title("Voice")
                        .duration(std::time::Duration::from_secs(4)),
                    cx,
                );
            }
            (Command::Rename, _) => {
                let title = chat.read(cx).title().to_owned();
                self.show_dialog(window, cx, |cx| CommandDialog::rename(title, cx));
            }
            // `/skill` is intercepted by the prompt: picking it pre-fills
            // `/skill:` and opens the skill menu there.
            (Command::Skill, _) => {}
            _ => unreachable!("unsupported desktop command handled above"),
        }
    }

    pub(super) fn open_message_history(
        &mut self,
        action: &MessageHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The action can fire from a tab or from a Morpheus pane inside one.
        let Some(chat) = self
            .chats
            .iter()
            .find(|chat| chat.entity_id() == action.0)
            .cloned()
            .or_else(|| {
                self.chats
                    .iter()
                    .find_map(|owner| owner.read(cx).morpheus_pane(action.0))
            })
        else {
            return;
        };
        let can_modify = chat.read(cx).has_checkpoint(&action.1);
        let can_diff = chat.read(cx).can_show_native_diff(&action.1);
        if can_modify || can_diff {
            self.show_dialog(window, cx, |cx| {
                CommandDialog::history_actions(action.1.clone(), can_modify, can_diff, cx)
            });
            self.message_target = Some(chat);
        }
    }

    /// Open the message actions for an external agent pane. Its timeline has
    /// no session message ids, so the row itself identifies the prompt.
    pub(super) fn open_pane_message_history(
        &mut self,
        action: &PaneMessageHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.external_pane(action.0, cx) else {
            return;
        };
        if pane.read(cx).prompt_text(action.1).is_none() {
            return;
        }
        let can_modify = pane.read(cx).can_rewind();
        let row = action.1;
        let pane_id = action.0;
        self.show_dialog(window, cx, |cx| {
            CommandDialog::pane_history_actions(pane_id, row, can_modify, cx)
        });
    }

    /// The conversation the open message-actions dialog acts on. A pane
    /// action targets the pane's own chat; everything else targets the active
    /// chat.
    fn message_chat(&self) -> &Entity<Chat> {
        self.message_target
            .as_ref()
            .unwrap_or(&self.chats[self.active])
    }

    fn external_pane(
        &self,
        id: EntityId,
        cx: &App,
    ) -> Option<Entity<crate::routes::session::ExternalPane>> {
        self.chats
            .iter()
            .find_map(|chat| chat.read(cx).external_pane(id))
    }

    fn open_undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chat = self.chats[self.active].clone();
        let versions = chat.read(cx).undo_versions();
        if versions.is_empty() {
            self.toast_active(
                Toast::new("No session reverts to undo.", ToastVariant::Info)
                    .title("Restore session")
                    .duration(std::time::Duration::from_secs(4)),
                cx,
            );
            return;
        }
        self.show_dialog(window, cx, |cx| CommandDialog::undo_versions(versions, cx));
    }

    fn run_confidence(
        &mut self,
        args: &str,
        pane: Option<gpui::EntityId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chat = self.chats[self.active].clone();
        let targets = chat.read(cx).confidence_targets(cx);
        let parsed = ConfidenceCommand::parse(args);
        let result = match parsed {
            Ok(ConfidenceCommand::Show(None)) if targets.is_empty() => {
                Err("Add an external agent with /agents first.")
            }
            Ok(ConfidenceCommand::Show(None)) => {
                let target = targets
                    .iter()
                    .find(|target| Some(target.pane) == pane)
                    .or_else(|| (targets.len() == 1).then(|| &targets[0]));
                if let Some(target) = target {
                    self.open_confidence(target.clone(), window, cx);
                } else {
                    self.show_dialog(window, cx, |cx| {
                        CommandDialog::confidence_targets(targets, cx)
                    });
                }
                Ok(())
            }
            Ok(command) => {
                let id = match &command {
                    ConfidenceCommand::Show(Some(id)) => id,
                    ConfidenceCommand::Set { agent, .. } => agent,
                    ConfidenceCommand::Show(None) => unreachable!(),
                };
                match targets
                    .into_iter()
                    .find(|target| target.profile.id.eq_ignore_ascii_case(id))
                {
                    Some(target) => match command {
                        ConfidenceCommand::Set { level, .. } => {
                            chat.update(cx, |chat, cx| chat.save_confidence(&target, level, cx))
                        }
                        ConfidenceCommand::Show(_) => {
                            self.open_confidence(target, window, cx);
                            Ok(())
                        }
                    },
                    None => Err("Choose an external agent by its ID from /confidence."),
                }
            }
            Err(message) => Err(message),
        };
        if let Err(message) = result {
            self.toast_active(
                Toast::new(message, ToastVariant::Warning)
                    .title("Confidence")
                    .duration(std::time::Duration::from_secs(4)),
                cx,
            );
        }
    }

    fn open_confidence(
        &mut self,
        target: ConfidenceTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_dialog(window, cx, |cx| CommandDialog::confidence(target, cx));
    }

    fn morpheus_target(&self, pane: Option<EntityId>, cx: &gpui::App) -> Option<Entity<Chat>> {
        let chat = &self.chats[self.active];
        match pane {
            Some(id) => chat.read(cx).morpheus_pane(id),
            None => Some(chat.clone()),
        }
    }

    fn select_model(&mut self, chat: &Entity<Chat>, args: &str, cx: &mut Context<Self>) {
        let mut words = args.split_whitespace();
        let model = match (words.next(), words.next(), words.next()) {
            (Some("auto"), None, None) => ModelEntry {
                provider: String::new(),
                model: "auto".into(),
            },
            (Some(provider), Some(model), None) if model != "auto" => {
                let provider = provider.to_ascii_lowercase();
                if !aiface::connector::known_providers().any(|name| name == provider) {
                    chat.update(cx, |chat, cx| {
                        chat.toast(
                            Toast::new(
                                format!("Unknown provider {provider}."),
                                ToastVariant::Warning,
                            )
                            .title("Models")
                            .duration(std::time::Duration::from_secs(4)),
                            cx,
                        )
                    });
                    return;
                }
                ModelEntry {
                    provider,
                    model: model.into(),
                }
            }
            _ => {
                chat.update(cx, |chat, cx| {
                    chat.toast(
                        Toast::new(
                            "Use /models <provider> <model> or /models auto.",
                            ToastVariant::Warning,
                        )
                        .title("Models")
                        .duration(std::time::Duration::from_secs(4)),
                        cx,
                    )
                });
                return;
            }
        };
        chat.update(cx, |chat, cx| {
            let reasoning = chat
                .matches_model(&model)
                .then(|| chat.reasoning())
                .flatten()
                .map(str::to_owned);
            chat.apply_model(&model, reasoning, cx);
        });
    }

    pub(super) fn choose_model(
        &mut self,
        action: &ChooseModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.chats[self.active].read(cx).command_pane(action.1, cx);
        let Some(chat) = self.morpheus_target(pane, cx) else {
            return;
        };
        let model = action.0.clone();
        let levels = if model.provider.is_empty() {
            config::auto_reasoning_levels()
        } else if config::model_supports_reasoning(&model.model) {
            config::model_reasoning_levels(&model.model)
        } else {
            chat.update(cx, |chat, cx| chat.apply_model(&model, None, cx));
            return;
        };
        let chat = chat.read(cx);
        let current = chat
            .matches_model(&model)
            .then(|| {
                levels
                    .iter()
                    .position(|level| level == chat.reasoning().unwrap_or("default"))
            })
            .flatten();
        self.show_dialog(window, cx, |cx| {
            CommandDialog::reasoning(pane, model, levels, current, cx)
        });
    }

    fn reload_configuration(&mut self, setup: &Setup, cx: &mut Context<Self>) {
        morpheus::harness::lsp::set_lsp_enabled(setup.lsp);
        self.config = Arc::new(AgentConfig::from_setup(setup, &self.config.cwd));
        for chat in &self.chats {
            chat.update(cx, |chat, cx| chat.refresh_config(setup, &self.config, cx));
        }
    }

    pub(super) fn open_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.chat_navigation[self.active].open(page);
        self.display_page(page, window, cx);
    }

    pub(super) fn navigate(
        &mut self,
        direction: NavigationDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if direction == NavigationDirection::Back
            && let Some(issues) = self
                .route
                .as_ref()
                .and_then(|route| route.view.clone().downcast::<Issues>().ok())
            && issues.update(cx, |issues, cx| issues.back(window, cx))
        {
            return true;
        }
        let Some(page) = self.chat_navigation[self.active].step(direction) else {
            return false;
        };
        self.display_page(page, window, cx);
        true
    }

    pub(super) fn leave_issues(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self
            .route
            .as_ref()
            .and_then(|route| route.view.clone().downcast::<Issues>().ok())
        {
            view.update(cx, Issues::leave);
        }
    }

    fn display_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.close_wallpaper(window, cx);
        if page != Page::Issues {
            self.leave_issues(cx);
        }
        self.explorer_menu = None;
        match page {
            Page::Chat => {
                self.route = None;
                self.focus_chat(window, cx);
                cx.notify();
            }
            Page::Router => {
                let view = cx.new(Router::new);
                view.read(cx).focus_handle(cx).focus(window, cx);
                self.show_route(view, window, cx);
            }
            Page::Providers => {
                let view = cx.new(|cx| Providers::new(window, cx));
                view.read(cx).focus_handle(cx).focus(window, cx);
                self.show_route(view, window, cx);
            }
            Page::Download => {
                let view = cx.new(Download::new);
                view.read(cx).focus_handle(cx).focus(window, cx);
                self.show_route(view, window, cx);
            }
            Page::Settings | Page::Integrations => {
                let view = cx.new(if page == Page::Settings {
                    Settings::new
                } else {
                    Settings::integrations
                });
                view.read(cx).focus_handle(cx).focus(window, cx);
                self.show_route(view, window, cx);
            }
            Page::Tools => {
                let cwd = self.chats[self.active].read(cx).cwd().to_owned();
                let view = cx.new(|cx| Preferences::new(cwd, cx));
                view.read(cx).focus_handle(cx).focus(window, cx);
                self.show_route(view, window, cx);
            }
            Page::Issues => self.show_issues(window, cx),
        }
    }

    fn show_issues(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(debug_assertions)]
        let mock = self.mock_issues;
        #[cfg(not(debug_assertions))]
        let mock = false;
        let chat = self.chats[self.active].clone();
        if self
            .issues
            .as_ref()
            .is_none_or(|view| !view.read(cx).belongs_to(&chat, mock))
        {
            self.issues = Some(cx.new(|cx| Issues::new(&chat, mock, cx)));
        }
        let view = self
            .issues
            .as_ref()
            .expect("Issues view initialized")
            .clone();
        view.update(cx, Issues::enter);
        view.read(cx).focus_handle(cx).focus(window, cx);
        let event = cx.subscribe_in(&view, window, |desktop, view, event, window, cx| {
            if desktop
                .route
                .as_ref()
                .is_none_or(|route| route.view.entity_id() != view.entity_id())
            {
                return;
            }
            match event {
                Navigate::Settings => desktop.open_page(Page::Integrations, window, cx),
                Navigate::Send => {
                    let chat = desktop.chats[desktop.active].clone();
                    let Some(destination) =
                        view.update(cx, |issues, cx| issues.dispatch_review(&chat, cx))
                    else {
                        return;
                    };
                    use crate::routes::session::GitHubDispatch;
                    desktop.close_route(window, cx);
                    match destination {
                        GitHubDispatch::Pane(pane) => {
                            chat.update(cx, |chat, cx| chat.focus_issue_pane(pane, window, cx))
                        }
                        GitHubDispatch::Background(background) => {
                            let title = background.read(cx).title().to_owned();
                            let session_id = background.read(cx).session_id().to_owned();
                            let log = morpheus::github::issues::background_log_path(&session_id);
                            desktop.add_chat(background, cx);
                            desktop.refresh_sidebar(true, cx);
                            desktop.toast_active(
                                Toast::new(
                                    format!(
                                        "Started “{title}” in a new tab. Log: {}",
                                        log.display()
                                    ),
                                    ToastVariant::Info,
                                )
                                .title("Issues"),
                                cx,
                            );
                            cx.notify();
                        }
                        GitHubDispatch::Visible(background) => {
                            let title = background.read(cx).title().to_owned();
                            desktop.add_chat(background, cx);
                            let index = desktop.chats.len() - 1;
                            desktop.activate(index, window, cx);
                            desktop.refresh_sidebar(true, cx);
                            desktop.toast_active(
                                Toast::new(
                                    format!("Started “{title}” in a new tab."),
                                    ToastVariant::Info,
                                )
                                .title("Issues"),
                                cx,
                            );
                            cx.notify();
                        }
                        GitHubDispatch::BackgroundAgent { title, log } => {
                            desktop.toast_active(
                                Toast::new(
                                    format!(
                                        "Dispatched “{title}” to a background agent. Log: {}",
                                        log.display()
                                    ),
                                    ToastVariant::Info,
                                )
                                .title("Issues"),
                                cx,
                            );
                            cx.notify();
                        }
                    }
                }
            }
        });
        self.route = Some(Route {
            view: view.into(),
            _event: event,
        });
        cx.notify();
    }

    fn show_route<V: Render + EventEmitter<Saved>>(
        &mut self,
        view: Entity<V>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let saved = cx.subscribe_in(&view, window, |desktop, _, saved, _, cx| {
            desktop.reload_configuration(&Setup::load(), cx);
            if let Some(change) = &saved.provider_change {
                for chat in &desktop.chats {
                    chat.update(cx, |chat, cx| chat.update_provider(change, cx));
                }
            }
            if let Some(model) = &saved.model {
                desktop.chats[desktop.active].update(cx, |chat, cx| {
                    chat.apply_model(model, None, cx);
                });
            }
        });
        self.route = Some(Route {
            view: view.into(),
            _event: saved,
        });
        cx.notify();
    }

    pub(super) fn close_route(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.route.is_none() {
            return false;
        }
        self.chat_navigation[self.active].return_to_chat();
        self.display_page(Page::Chat, window, cx);
        true
    }

    pub(super) fn toggle_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.view.read(cx).is_shortcuts())
        {
            self.close_dialog(window, cx);
        } else if self.dialog.is_none() {
            self.show_dialog(window, cx, CommandDialog::shortcuts);
        }
    }

    pub(super) fn show_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        create: impl FnOnce(&mut Context<CommandDialog>) -> CommandDialog,
    ) -> Entity<CommandDialog> {
        self.close_wallpaper(window, cx);
        self.explorer_menu = None;
        // A new dialog starts with no message target; the history dialog sets
        // its own right after this call.
        self.message_target = None;
        let view = cx.new(create);
        let confirmed = cx.subscribe_in(&view, window, |desktop, view, event, window, cx| {
            if desktop
                .dialog
                .as_ref()
                .is_some_and(|dialog| &dialog.view == view)
            {
                desktop.confirm_dialog(view, event, window, cx);
            }
        });
        let return_focus = view
            .read(cx)
            .restore_focus()
            .then(|| {
                self.dialog
                    .as_ref()
                    .and_then(|dialog| dialog.return_focus.clone())
                    .or_else(|| window.focused(cx))
            })
            .flatten();
        view.read(cx).focus_handle(cx).focus(window, cx);
        self.dialog = Some(ActiveDialog {
            view: view.clone(),
            _confirmed: confirmed,
            return_focus,
        });
        cx.notify();
        view
    }

    fn confirm_dialog(
        &mut self,
        view: &Entity<CommandDialog>,
        event: &Confirmed,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chat = &self.chats[self.active];
        match event {
            Confirmed::Theme(name) => {
                let Some(theme) = crate::theme::named(name) else {
                    return;
                };
                let mut setup = Setup::load();
                setup.appearance.theme = name.clone();
                if !setup.save() {
                    view.update(cx, |view, cx| {
                        view.feedback("Could not save the theme.", cx)
                    });
                    return;
                }
                cx.set_global(theme);
                cx.refresh_windows();
            }
            Confirmed::Rename(title) => chat.update(cx, |chat, cx| chat.rename(title.clone(), cx)),
            Confirmed::RenameHistory(id, title) => {
                self.rename_history_session(id.clone(), title.clone(), cx)
            }
            Confirmed::Model(pane, model, effort) => {
                if let Some(chat) = self.morpheus_target(*pane, cx) {
                    chat.update(cx, |chat, cx| chat.apply_model(model, effort.clone(), cx));
                }
            }
            Confirmed::ExternalOption(pane, option, value) => {
                if let Err(error) = chat.update(cx, |chat, cx| match pane {
                    Some(pane) => chat.select_external_config(*pane, option, value, cx),
                    None => chat.select_primary_config(option, value, cx),
                }) {
                    view.update(cx, |view, cx| view.feedback(&error, cx));
                    return;
                }
            }
            Confirmed::PrimaryHarness(harness) => {
                if let Err(error) = self.switch_history_harness(harness, window, cx) {
                    view.update(cx, |view, cx| view.feedback(&error, cx));
                    return;
                }
            }
            Confirmed::Station(pane, id) => {
                let Some(target) = self.morpheus_target(*pane, cx) else {
                    view.update(cx, |view, cx| {
                        view.feedback("The target chat is no longer available.", cx)
                    });
                    return;
                };
                target.update(cx, |chat, cx| chat.set_station(id.clone(), cx));
            }
            Confirmed::ManagerScope(pane, workers) => {
                if let Err(error) =
                    chat.update(cx, |chat, cx| chat.update_manager(*pane, Some(workers), cx))
                {
                    view.update(cx, |view, cx| view.feedback(&error, cx));
                    return;
                }
            }
            Confirmed::ScopeWorker(_) | Confirmed::ScopeApply => return,
            Confirmed::ToolCall(mode) => {
                let mut setup = Setup::load();
                if !save_tool_call_mode(&mut setup, *mode) {
                    view.update(cx, |view, cx| {
                        view.feedback("Could not save the tool call mode.", cx)
                    });
                    return;
                }
                self.reload_configuration(&Setup::load(), cx);
                let message = match mode {
                    ToolCallMode::Native => "Native tool calls selected.",
                    ToolCallMode::Inline => "Inline tool calls selected.",
                };
                self.chats[self.active].update(cx, |chat, cx| {
                    chat.toast(
                        Toast::new(message, ToastVariant::Info)
                            .title("Tool calls")
                            .duration(std::time::Duration::from_secs(3)),
                        cx,
                    )
                });
            }
            Confirmed::RevertMessage(message) => {
                let chat = self.message_chat().clone();
                if let Err(error) =
                    chat.update(cx, |chat, cx| chat.revert_message(message, window, cx))
                {
                    view.update(cx, |view, cx| view.feedback(error, cx));
                    return;
                }
            }
            Confirmed::CopyMessage(message) => {
                match self.message_chat().read(cx).message_text(message) {
                    Some(text) if !text.is_empty() => {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                    _ => self.toast_active(
                        Toast::new("Nothing to copy in this message.", ToastVariant::Info)
                            .title("Copy"),
                        cx,
                    ),
                }
            }
            Confirmed::ViewDiff(message) => {
                let chat = self.message_chat().clone();
                let Some(session) = chat.read(cx).native_diff_session(message) else {
                    return;
                };
                let message = message.clone();
                let task = morpheus::assembly::agent_runtime().spawn(async move {
                    morpheus::session::native_history::message_diff(&session, &message).await
                });
                cx.spawn_in(window, async move |desktop, cx| {
                    let result = task.await;
                    let _ = cx.update(|window, cx| {
                        let _ = desktop.update(cx, |desktop, cx| match result {
                            Ok(Ok(diffs)) => {
                                let text = format_diffs(&diffs);
                                if text.is_empty() {
                                    desktop.toast_active(
                                        Toast::new(
                                            "No file changes for this message.",
                                            ToastVariant::Info,
                                        )
                                        .title("Message diff"),
                                        cx,
                                    );
                                } else {
                                    desktop.show_dialog(window, cx, |cx| {
                                        CommandDialog::diff(text, cx)
                                    });
                                }
                            }
                            Ok(Err(error)) => desktop.toast_active(
                                Toast::new(error, ToastVariant::Warning).title("Message diff"),
                                cx,
                            ),
                            Err(_) => desktop.toast_active(
                                Toast::new(
                                    "Could not load the message diff.",
                                    ToastVariant::Warning,
                                )
                                .title("Message diff"),
                                cx,
                            ),
                        });
                    });
                })
                .detach();
                return;
            }
            Confirmed::AskRestoreSnapshot(message) => {
                let message = message.clone();
                self.show_dialog(window, cx, |cx| {
                    CommandDialog::restore_snapshot(message, cx)
                });
                return;
            }
            Confirmed::RestoreSnapshot(message) => {
                let chat = self.message_chat().clone();
                let Some(session) = chat.read(cx).native_diff_session(message) else {
                    return;
                };
                let target = morpheus::session::native_history::RestoreTarget::new(&session);
                if !chat.update(cx, |chat, cx| chat.begin_native_restore(cx)) {
                    return;
                }
                let message = message.clone();
                let chat = chat.clone();
                let task = morpheus::assembly::agent_runtime().spawn(async move {
                    morpheus::session::native_history::restore_snapshot(&session, &message).await
                });
                cx.spawn_in(window, async move |desktop, cx| {
                    let result = task.await;
                    let _ = cx.update(|_window, cx| {
                        let _ = desktop.update(cx, |desktop, cx| match result {
                            Ok(Ok(messages)) => {
                                let applied = chat.update(cx, |chat, cx| {
                                    chat.apply_native_restore(&target, messages, cx)
                                });
                                if applied {
                                    desktop.toast_active(
                                        Toast::new(
                                            "Provider snapshot restored.",
                                            ToastVariant::Info,
                                        )
                                        .title("Restore snapshot"),
                                        cx,
                                    );
                                } else {
                                    desktop.toast_active(
                                        Toast::new(
                                            "The conversation changed while restoring; the snapshot was not applied.",
                                            ToastVariant::Warning,
                                        )
                                        .title("Restore snapshot"),
                                        cx,
                                    );
                                }
                            }
                            Ok(Err(error)) => {
                                let _ = chat.update(cx, |chat, cx| {
                                    chat.cancel_native_restore(cx);
                                });
                                desktop.toast_active(
                                    Toast::new(error, ToastVariant::Warning)
                                        .title("Restore snapshot"),
                                    cx,
                                );
                            }
                            Err(_) => {
                                let _ = chat.update(cx, |chat, cx| {
                                    chat.cancel_native_restore(cx);
                                });
                                desktop.toast_active(
                                    Toast::new(
                                        "Could not restore the provider snapshot.",
                                        ToastVariant::Warning,
                                    )
                                    .title("Restore snapshot"),
                                    cx,
                                );
                            }
                        });
                    });
                })
                .detach();
                return;
            }
            Confirmed::RestoreVersion(version) => {
                if let Err(error) = chat.update(cx, |chat, cx| chat.restore_version(version, cx)) {
                    view.update(cx, |view, cx| view.feedback(error, cx));
                    return;
                }
            }
            Confirmed::PaneMessage(action, pane_id, row) => {
                let Some(pane) = self.external_pane(*pane_id, cx) else {
                    return;
                };
                match action {
                    PaneAction::Copy => match pane.read(cx).prompt_text(*row) {
                        Some(text) if !text.is_empty() => {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
                        }
                        _ => self.toast_active(
                            Toast::new("Nothing to copy in this message.", ToastVariant::Info)
                                .title("Copy"),
                            cx,
                        ),
                    },
                    PaneAction::Revert => {
                        if let Err(error) = pane.update(cx, |pane, cx| pane.rewind(*row, cx)) {
                            view.update(cx, |view, cx| view.feedback(error, cx));
                            return;
                        }
                        // The pane dropped its agent session: persist its new
                        // reference now that it is out of its own update.
                        let owner = pane.read(cx).owner();
                        let _ = owner.update(cx, |chat, cx| chat.persist_panes(cx));
                    }
                    PaneAction::Fork => {
                        let Some((messages, context, title)) = pane.read(cx).fork_prefix(*row)
                        else {
                            return;
                        };
                        let store = SessionStore::new();
                        let Some((id, created_at)) = store.claim_fresh_session_id() else {
                            view.update(cx, |view, cx| {
                                view.feedback("Could not create the branch.", cx)
                            });
                            return;
                        };
                        let session =
                            crate::routes::session::forked_session(id, created_at, title, messages);
                        store.save_session_with_context(&session, &context);
                        let chat = cx.new(|cx| {
                            Chat::resume(self.config.clone(), store, session, Some(context), cx)
                        });
                        self.add_chat(chat, cx);
                        self.activate(self.chats.len() - 1, window, cx);
                        return;
                    }
                }
            }
            Confirmed::ForkMessage(message) => {
                match self.message_chat().read(cx).fork_message(message) {
                    Ok((store, session, context)) => {
                        let chat = cx.new(|cx| {
                            crate::routes::session::Chat::resume(
                                self.config.clone(),
                                store,
                                session,
                                context,
                                cx,
                            )
                        });
                        self.add_chat(chat, cx);
                        self.activate(self.chats.len() - 1, window, cx);
                    }
                    Err(error) => view.update(cx, |view, cx| view.feedback(error, cx)),
                }
                return;
            }
            Confirmed::ConfidenceTarget(target) => {
                self.open_confidence(target.clone(), window, cx);
                return;
            }
            Confirmed::ConfidenceLevel(target, level) => {
                if let Err(message) =
                    chat.update(cx, |chat, cx| chat.save_confidence(target, *level, cx))
                {
                    view.update(cx, |view, cx| view.feedback(message, cx));
                    return;
                }
            }
            Confirmed::DeleteSessions(ids) => self.delete_history_sessions(ids.clone(), cx),
            Confirmed::DeleteFile(path) => self.delete_explorer_path(path.clone(), cx),
            Confirmed::Close => {}
        }
        self.close_dialog(window, cx);
    }

    pub(super) fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.message_target = None;
        let Some(dialog) = self.dialog.take() else {
            return false;
        };
        if let Some(focus) = dialog.return_focus {
            focus.focus(window, cx);
        } else {
            self.chats[self.active]
                .read(cx)
                .prompt_focus_handle(cx)
                .focus(window, cx);
        }
        cx.notify();
        true
    }
}

fn format_diffs(diffs: &[morpheus_agents::opencode::api::FileDiff]) -> String {
    let mut out = String::new();
    for diff in diffs {
        if !out.is_empty() {
            out.push('\n');
        }
        let status = diff.status.as_deref().unwrap_or("modified");
        out.push_str(&format!(
            "{} ({status})  +{} -{}\n",
            diff.file, diff.additions, diff.deletions
        ));
        if !diff.patch.trim().is_empty() {
            out.push_str(diff.patch.trim_end());
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}
