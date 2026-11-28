use gpui::{FontWeight, Window, deferred, div, prelude::*, px};

use super::Desktop;
use crate::{
    component::tabs,
    keymap::*,
    left_panel, theme,
    ui::{header_divider, panel::Side},
};

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *theme::current(cx);
        let strip = tabs::strip(&self.tab_scroll).children(self.chats.iter().enumerate().map(
            |(index, chat)| {
                let id = chat.entity_id();
                tabs::tab(
                    theme,
                    id,
                    chat.read(cx).title().to_owned(),
                    index == self.active,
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
                .min_h_0()
                .child(
                    div()
                        .relative()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .flex_shrink_0()
                        .px(px(20.))
                        .py(px(12.))
                        .child(header_divider(&theme))
                        .child(
                            div()
                                .id("back-to-chat")
                                .cursor_pointer()
                                .px(px(8.))
                                .py(px(4.))
                                .rounded(px(5.))
                                .hover(move |style| style.bg(theme.hover))
                                .text_color(theme.muted)
                                .text_size(px(13.))
                                .child("← Chat")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_route(window, cx);
                                })),
                        )
                        .child(
                            div()
                                .text_size(px(16.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(route.title),
                        ),
                )
                .child(route.view.clone())
        } else {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .when(self.sidebar_visible, |body| {
                    body.child(left_panel::render(
                        &theme,
                        Side::Left.clamp_width(self.sidebar_width, window),
                        cx.listener(|this, width: &gpui::Pixels, _, cx| {
                            this.sidebar_width = *width;
                            cx.notify();
                        }),
                    ))
                })
                .child(self.chats[self.active].clone())
        };

        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme.canvas)
            .text_color(theme.text)
            .key_context(if self.dialog.is_some() {
                "CommandDialog"
            } else {
                "Desktop"
            })
            .on_action(cx.listener(|this, _: &NewTab, window, cx| {
                this.open_chat(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                this.close_chat(this.active, window, cx);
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
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.sidebar_visible = !this.sidebar_visible;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleRightPanel, _, cx| {
                this.chats[this.active].update(cx, |chat, cx| chat.toggle_right_panel(cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleCommands, window, cx| {
                this.close_route(window, cx);
                this.chats[this.active].update(cx, |chat, cx| chat.toggle_commands(window, cx));
            }))
            .on_action(cx.listener(|this, command: &RunCommand, window, cx| {
                this.run_command(command.0, &command.1, window, cx);
            }))
            .on_action(cx.listener(|this, model: &ChooseModel, window, cx| {
                this.choose_model(model.0.clone(), window, cx);
            }))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                if !this.close_dialog(window, cx) && !this.close_route(window, cx) {
                    this.chats[this.active].update(cx, |chat, cx| chat.cancel(cx));
                }
            }))
            .child(
                tabs::bar(&theme).child(strip).child(
                    tabs::new_button(&theme)
                        .on_click(cx.listener(|this, _, window, cx| this.open_chat(window, cx))),
                ),
            )
            .child(body)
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
                        .child(dialog.view.clone()),
                )
            }))
    }
}
