use gpui::{
    App, Context, FocusHandle, KeyDownEvent, KeyUpEvent, Modifiers, Window, deferred, div,
    prelude::*, px,
};
use morpheus::commands::Command;

use super::{Desktop, offers_command};
use crate::{component::tabs, theme::Theme};

const ITEMS: [(Command, &str); 5] = [
    (Command::Tools, "Tools"),
    (Command::Providers, "Providers"),
    (Command::Issues, "Issues"),
    (Command::Download, "Download"),
    (Command::Settings, "Settings"),
];

pub(super) struct ApplicationMenu {
    focus: FocusHandle,
    open: Option<OpenMenu>,
}

struct OpenMenu {
    selected: usize,
    previous_focus: Option<FocusHandle>,
}

impl ApplicationMenu {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            focus: cx.focus_handle(),
            open: None,
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }
}

impl Desktop {
    pub(super) fn toggle_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.explorer_menu = None;
        if self.close_menu(window, cx) {
            return;
        }
        self.menu.open = Some(OpenMenu {
            selected: 0,
            previous_focus: window.focused(cx),
        });
        self.menu.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.menu.open.take() else {
            return false;
        };
        if let Some(focus) = menu.previous_focus {
            focus.focus(window, cx);
        } else {
            window.blur(cx);
        }
        cx.notify();
        true
    }

    fn choose_menu_item(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_menu(window, cx) {
            self.run_command(ITEMS[index].0, "", window, cx);
        }
    }

    pub(super) fn menu_dismiss_layer(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.menu.is_open().then(|| {
            deferred(
                div()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                        this.close_menu(window, cx);
                    })),
            )
        })
    }

    pub(super) fn menu_button(&self, theme: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let button = tabs::menu_button(&theme)
            .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(window, cx)));
        let slot = div().size(tabs::HEADER_BUTTON_SIZE).flex_shrink_0();
        if let Some(menu) = &self.menu.open {
            // Keep the trigger and popup above the outside-click layer.
            slot.child(
                deferred(
                    div()
                        .relative()
                        .size_full()
                        .child(button.bg(theme.selected).occlude())
                        .child(self.menu_popup(menu.selected, theme, cx)),
                )
                .with_priority(1),
            )
        } else {
            slot.child(button)
        }
    }

    fn menu_popup(
        &self,
        selected: usize,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("application-menu")
            .track_focus(&self.menu.focus)
            .absolute()
            .left_0()
            .top_full()
            .mt(px(6.))
            .w(px(208.))
            .p(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.menu_border)
            .bg(theme.menu)
            .shadow_md()
            .occlude()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let keys = &event.keystroke;
                let len = ITEMS.len();
                let step = match keys.key.as_str() {
                    "down" | "tab" if keys.modifiers == Modifiers::none() => 1,
                    "up" if keys.modifiers == Modifiers::none() => len - 1,
                    "tab" if keys.modifiers == Modifiers::shift() => len - 1,
                    _ => return,
                };
                if let Some(menu) = &mut this.menu.open
                    && let Some(next) = (1..=len)
                        .map(|offset| (menu.selected + step * offset) % len)
                        .find(|&index| offers_command(ITEMS[index].0))
                {
                    menu.selected = next;
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, window, cx| {
                let keys = &event.keystroke;
                if keys.modifiers == Modifiers::none()
                    && matches!(keys.key.as_str(), "enter" | "space")
                    && let Some(menu) = &this.menu.open
                {
                    this.choose_menu_item(menu.selected, window, cx);
                    cx.stop_propagation();
                }
            }))
            .children(
                ITEMS
                    .into_iter()
                    .enumerate()
                    .map(|(index, (command, label))| {
                        let row = div()
                            .id(("application-menu-item", index))
                            .flex()
                            .items_center()
                            .justify_between()
                            .h(px(30.))
                            .px(px(8.))
                            .rounded(px(5.))
                            .text_size(px(13.))
                            .child(label);
                        if offers_command(command) {
                            row.cursor_pointer()
                                .when(index == selected, |row| row.bg(theme.selected))
                                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                    if let Some(menu) = &mut this.menu.open
                                        && menu.selected != index
                                    {
                                        menu.selected = index;
                                        cx.notify();
                                    }
                                }))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.choose_menu_item(index, window, cx);
                                }))
                        } else {
                            row.text_color(theme.muted)
                                .child(div().text_size(px(11.)).child("Terminal only"))
                        }
                    }),
            )
    }
}
