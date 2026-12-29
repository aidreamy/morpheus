use gpui::{
    ClipboardItem, KeyDownEvent, MouseButton, MouseDownEvent, NavigationDirection, Window,
    deferred, div, prelude::*, px,
};

use super::Desktop;
use crate::{component::tabs, keymap::*, left_panel::tooltip, theme, ui::panel::Side};

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *theme::current(cx);
        self.refresh_branch(cx);
        let active_chat = self.chats[self.active].read(cx);
        let cwd = active_chat.cwd();
        let working_context = tabs::working_context(&theme, cwd, self.branch.as_deref());
        let strip = tabs::strip(&self.tab_scroll).children(self.chats.iter().enumerate().map(
            |(index, chat)| {
                let id = chat.entity_id();
                tabs::tab(
                    theme,
                    id,
                    chat.read(cx).title().to_owned(),
                    index == self.active,
                    chat.read(cx).attention(),
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        if let Some(index) = this.chat_index(id) {
                            this.activate(index, window, cx);
                            this.chats[index]
                                .update(cx, |chat, cx| chat.reveal_attention(window, cx));
                        }
                    }),
                    cx.listener(move |this, _, window, cx| {
                        if let Some(index) = this.chat_index(id) {
                            this.activate(index, window, cx);
                        }
                    }),
                    cx.listener(move |this, _, window, cx| {
                        if let Some(index) = this.chat_index(id) {
                            this.close_chat(index, window, cx);
                        }
                    }),
                )
            },
        ));

        let body = if let Some(route) = &self.route {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(route.view.clone())
        } else {
            let sidebar = self.sidebar.visible.then(|| {
                let chat = self.chats[self.active].read(cx);
                let cwd = chat.cwd().to_owned();
                let (id, opened) = if self.sidebar.mode == crate::left_panel::Mode::History
                    && let Some(source) = self.sidebar.history.source
                {
                    let workspace = self
                        .sidebar
                        .history
                        .native
                        .as_ref()
                        .filter(|history| history.source == source)
                        .and_then(|history| history.rows.as_ref()?.as_ref().ok()?.first())
                        .map(|entry| entry.workspace.as_path())
                        .unwrap_or_else(|| std::path::Path::new(&cwd));
                    (
                        chat.native_history_binding(source, workspace)
                            .unwrap_or_default()
                            .to_owned(),
                        self.chats
                            .iter()
                            .filter_map(|chat| {
                                chat.read(cx)
                                    .native_history_binding(source, workspace)
                                    .map(str::to_owned)
                            })
                            .collect(),
                    )
                } else {
                    (
                        chat.session_id().to_owned(),
                        self.chats
                            .iter()
                            .map(|chat| chat.read(cx).session_id().to_owned())
                            .collect(),
                    )
                };
                self.sidebar.render(
                    theme,
                    Side::Left.clamp_width(self.sidebar.width, window),
                    &id,
                    &cwd,
                    opened,
                    cx,
                )
            });
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .children(sidebar)
                .child(self.chats[self.active].clone())
        };

        let toast_overlay = {
            let desktop = cx.entity().downgrade();
            crate::component::toast::render(&theme, &self.toasts, move |id, _, _, cx| {
                let _ = desktop.update(cx, |desktop, cx| desktop.dismiss_toast(id, cx));
            })
        };
        let navigation = div()
            .ml_auto()
            .flex()
            .items_center()
            .flex_shrink_0()
            .children(
                [NavigationDirection::Back, NavigationDirection::Forward].map(|direction| {
                    let enabled = self.chat_navigation[self.active].can_step(direction);
                    tabs::navigation_button(theme, direction, enabled).when(enabled, |button| {
                        button.on_click(cx.listener(move |this, _, window, cx| {
                            this.navigate(direction, window, cx);
                        }))
                    })
                }),
            );

        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme.canvas)
            .text_color(theme.text)
            .key_context(if self.dialog.is_some() || self.wallpaper_editor.is_some() {
                "CommandDialog"
            } else if self.menu.is_open() {
                "ApplicationMenu"
            } else {
                "Desktop"
            })
            .child(gpui_base::TextSelectionLayer)
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                if let MouseButton::Navigate(direction) = event.button
                    && this.navigate(direction, window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .capture_key_down(cx.listener(|_, event: &KeyDownEvent, window, cx| {
                let modifiers = event.keystroke.modifiers;
                if event.keystroke.key == "c"
                    && !modifiers.alt
                    && !modifiers.shift
                    && (modifiers.control || modifiers.platform)
                    && gpui_base::TextSelection::has_selection(window, cx)
                {
                    let text = gpui_base::TextSelection::selected_text(window, cx);
                    if !text.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                this.activate((this.active + 1) % this.chats.len(), window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                this.activate(
                    (this.active + this.chats.len() - 1) % this.chats.len(),
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                this.toggle_sidebar(window, cx);
            }))
            .on_action(cx.listener(|this, action: &ShowSidebar, window, cx| {
                this.show_sidebar(action.0, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleRightPanel, window, cx| {
                if this.route.is_none() {
                    this.chats[this.active]
                        .update(cx, |chat, cx| chat.toggle_right_panel(window, cx));
                }
            }))
            .on_action(cx.listener(|this, action: &ShowPanel, window, cx| {
                if this.route.is_none() {
                    this.chats[this.active]
                        .update(cx, |chat, cx| chat.show_panel(action.0, window, cx));
                }
            }))
            .on_action(cx.listener(|this, action: &FocusAgentPane, window, cx| {
                if this.route.is_none() {
                    this.chats[this.active]
                        .update(cx, |chat, cx| chat.focus_agent_slot(action.0, window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &RevealAttention, window, cx| {
                if this.route.is_none() && this.dialog.is_none() {
                    this.chats[this.active]
                        .update(cx, |chat, cx| chat.reveal_attention(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleShortcuts, window, cx| {
                this.toggle_shortcuts(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleCommands, window, cx| {
                this.close_route(window, cx);
                this.chats[this.active].update(cx, |chat, cx| chat.toggle_commands(window, cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleApplicationMenu, window, cx| {
                this.toggle_menu(window, cx);
            }))
            .on_action(cx.listener(|this, command: &RunCommand, window, cx| {
                this.run_prompt_command(command, window, cx);
            }))
            .on_action(cx.listener(
                |this, action: &crate::keymap::OpenAgentConfig, window, cx| {
                    this.open_prompt_config(action, window, cx);
                },
            ))
            .on_action(cx.listener(|this, action: &MessageHistory, window, cx| {
                this.open_message_history(action, window, cx);
            }))
            .on_action(
                cx.listener(|this, action: &PaneMessageHistory, window, cx| {
                    this.open_pane_message_history(action, window, cx);
                }),
            )
            .on_action(cx.listener(|this, model: &ChooseModel, window, cx| {
                this.choose_model(model, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                if !this.close_explorer_menu(window, cx)
                    && !this.close_menu(window, cx)
                    && !this.close_wallpaper(window, cx)
                    && !this.close_dialog(window, cx)
                    && !this.close_route(window, cx)
                {
                    this.chats[this.active].update(cx, |chat, cx| chat.cancel(cx));
                }
            }))
            .child(
                tabs::bar(&theme)
                    .child(self.menu_button(theme, cx))
                    .child(
                        tabs::sidebar_button(&theme, self.sidebar.visible && self.route.is_none())
                            .tooltip(move |_, cx| tooltip(theme, "Toggle sidebar · Ctrl+B", cx))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_sidebar(window, cx);
                            })),
                    )
                    .child(working_context)
                    .child(strip)
                    .child(
                        tabs::new_button(&theme).on_click(cx.listener(|this, _, window, cx| {
                            this.open_chat_for_current_harness(window, cx)
                        })),
                    )
                    .child(navigation),
            )
            .child(body)
            .children(self.explorer_menu_dismiss_layer(cx))
            .children(self.explorer_menu_layer(theme, window, cx))
            .children(self.menu_dismiss_layer(cx))
            .children(self.dialog.as_ref().map(|dialog| {
                deferred(
                    div()
                        .id("command-dialog-overlay")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p(px(16.))
                        .bg(theme.scrim)
                        .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                            this.close_dialog(window, cx);
                        }))
                        .child(dialog.view.clone()),
                )
            }))
            .children(self.wallpaper_overlay(theme, cx))
            .children(toast_overlay)
    }
}
