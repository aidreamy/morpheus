use gpui::{
    App, Context, FocusHandle, KeyDownEvent, KeyUpEvent, Modifiers, Window, deferred, div,
    prelude::*, px,
};
use morpheus::commands::Command;

use super::{Desktop, offers_command};
use crate::{component::tabs, theme::Theme};

#[derive(Clone, Copy)]
enum Item {
    Command(Command, &'static str),
    Appearance,
    Back,
}

impl Item {
    fn label(self) -> &'static str {
        match self {
            Self::Command(_, label) => label,
            Self::Appearance => "Appearance",
            Self::Back => "‹  Appearance",
        }
    }

    fn enabled(self) -> bool {
        match self {
            Self::Command(command, _) => offers_command(command),
            Self::Appearance | Self::Back => true,
        }
    }
}

const ITEMS: &[Item] = &[
    Item::Appearance,
    Item::Command(Command::Tools, "Tools"),
    Item::Command(Command::Providers, "Providers"),
    Item::Command(Command::Issues, "Issues"),
    Item::Command(Command::Download, "Download"),
    Item::Command(Command::Settings, "Settings"),
];
const APPEARANCE_ITEMS: &[Item] = &[
    Item::Back,
    Item::Command(Command::Themes, "Themes"),
    Item::Command(Command::Wallpaper, "Wallpaper"),
];

pub(super) struct ApplicationMenu {
    focus: FocusHandle,
    open: Option<OpenMenu>,
}

struct OpenMenu {
    selected: usize,
    appearance: bool,
    previous_focus: Option<FocusHandle>,
}

impl OpenMenu {
    fn items(&self) -> &'static [Item] {
        if self.appearance {
            APPEARANCE_ITEMS
        } else {
            ITEMS
        }
    }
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
        self.close_wallpaper(window, cx);
        self.explorer_menu = None;
        if self.close_menu(window, cx) {
            return;
        }
        self.menu.open = Some(OpenMenu {
            selected: 0,
            appearance: false,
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
        let Some(menu) = &mut self.menu.open else {
            return;
        };
        let Some(&item) = menu.items().get(index) else {
            return;
        };
        match item {
            Item::Appearance | Item::Back => {
                menu.appearance = !menu.appearance;
                menu.selected = usize::from(menu.appearance);
                cx.notify();
            }
            Item::Command(command, _) if offers_command(command) => {
                self.close_menu(window, cx);
                self.run_command(command, "", window, cx);
            }
            Item::Command(..) => {}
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
                        .child(self.menu_popup(menu, theme, cx)),
                )
                .with_priority(1),
            )
        } else {
            slot.child(button)
        }
    }

    fn menu_popup(
        &self,
        menu: &OpenMenu,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = menu.selected;
        let appearance = menu.appearance;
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
                let Some(menu) = &mut this.menu.open else {
                    return;
                };
                let items = menu.items();
                let len = items.len();
                let step = match keys.key.as_str() {
                    "right"
                        if keys.modifiers == Modifiers::none()
                            && matches!(items.get(menu.selected), Some(Item::Appearance)) =>
                    {
                        menu.appearance = true;
                        menu.selected = 1;
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    "left" if keys.modifiers == Modifiers::none() && menu.appearance => {
                        menu.appearance = false;
                        menu.selected = 0;
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    "down" | "tab" if keys.modifiers == Modifiers::none() => 1,
                    "up" if keys.modifiers == Modifiers::none() => len - 1,
                    "tab" if keys.modifiers == Modifiers::shift() => len - 1,
                    _ => return,
                };
                if let Some(next) = (1..=len)
                    .map(|offset| (menu.selected + step * offset) % len)
                    .find(|&index| items[index].enabled())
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
                menu.items()
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(index, item)| {
                        let row = div()
                            .id(("application-menu-item", index))
                            .flex()
                            .items_center()
                            .justify_between()
                            .h(px(30.))
                            .px(px(8.))
                            .rounded(px(5.))
                            .text_size(px(13.))
                            .child(item.label())
                            .children(matches!(item, Item::Appearance).then_some("›"));
                        if item.enabled() {
                            row.cursor_pointer()
                                .when(index == selected, |row| row.bg(theme.selected))
                                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                    if let Some(menu) = &mut this.menu.open
                                        && menu.appearance == appearance
                                        && menu.selected != index
                                    {
                                        menu.selected = index;
                                        cx.notify();
                                    }
                                }))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if this
                                        .menu
                                        .open
                                        .as_ref()
                                        .is_some_and(|menu| menu.appearance == appearance)
                                    {
                                        this.choose_menu_item(index, window, cx);
                                    }
                                }))
                        } else {
                            row.text_color(theme.muted)
                                .child(div().text_size(px(11.)).child("Terminal only"))
                        }
                    }),
            )
    }
}
