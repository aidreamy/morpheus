use std::path::Path;

use gpui::{
    App, ClickEvent, Div, EntityId, Hsla, NavigationDirection, PathBuilder, ScrollHandle, Stateful,
    Window, canvas, div, point, prelude::*, px, relative,
};

use crate::{left_panel::tooltip, routes::session::Attention, theme::Theme, ui::header_divider};

pub(crate) const HEADER_HEIGHT: gpui::Pixels = px(50.);
pub(crate) const HEADER_BUTTON_SIZE: gpui::Pixels = px(32.);

pub(crate) fn bar(theme: &Theme) -> Div {
    div()
        .relative()
        .flex()
        .items_center()
        .gap(px(6.))
        .h(HEADER_HEIGHT)
        .px(px(8.))
        .flex_shrink_0()
        .bg(theme.panel)
        .child(header_divider(theme))
}

pub(crate) fn working_context(theme: &Theme, cwd: &str, branch: Option<&str>) -> Div {
    let path = Path::new(cwd);
    let directory = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .min_w_0()
        .max_w(relative(0.45))
        .pr(px(4.))
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(theme.text)
        .child(
            div()
                .min_w_0()
                .max_w(px(144.))
                .truncate()
                .child(directory.into_owned()),
        )
        .children(branch.map(|branch| {
            div()
                .flex()
                .items_center()
                .gap(px(3.))
                .min_w_0()
                .text_color(theme.muted)
                .child(icon(Icon::Branch, theme.muted))
                .child(
                    div()
                        .min_w_0()
                        .max_w(px(144.))
                        .truncate()
                        .child(branch.to_owned()),
                )
        }))
}

pub(crate) fn strip(scroll: &ScrollHandle) -> Stateful<Div> {
    div()
        .id("tab-strip")
        .flex()
        .items_center()
        .gap(px(4.))
        .min_w_0()
        .overflow_x_scroll()
        .track_scroll(scroll)
}

pub(crate) fn tab(
    theme: Theme,
    id: EntityId,
    title: String,
    active: bool,
    attention: Option<Attention>,
    reveal: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    select: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let surface = theme.surface;
    let foreground = if active { theme.text } else { theme.muted };
    div()
        .id(("chat-tab", id))
        .flex()
        .flex_shrink_0()
        .items_center()
        .w(px(if title.is_empty() { 120. } else { 164. }))
        .h(px(34.))
        .pr(px(4.))
        .rounded(px(7.))
        .when(active, |tab| tab.bg(theme.selected))
        .when(!active, |tab| tab.hover(move |style| style.bg(surface)))
        .child(
            div()
                .id("select-tab")
                .flex()
                .items_center()
                .gap(px(6.))
                .flex_1()
                .min_w_0()
                .h_full()
                .pl(px(12.))
                .cursor_pointer()
                .child(icon(Icon::Chat, foreground))
                .when(!title.is_empty(), |tab| {
                    tab.child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .line_height(px(18.))
                            .text_size(px(12.))
                            .text_color(foreground)
                            .child(title),
                    )
                })
                .children(attention.map(|attention| {
                    let (label, detail) = match attention {
                        Attention::Question => (
                            "?",
                            "Waiting for an answer · Open this chat, then press Ctrl+Shift+A",
                        ),
                        Attention::Permission => (
                            "!",
                            "Waiting for permission · Open this chat, then press Ctrl+Shift+A",
                        ),
                    };
                    div()
                        .id("attention")
                        .flex_shrink_0()
                        .px(px(5.))
                        .rounded(px(4.))
                        .bg(theme.action)
                        .text_color(theme.action_text)
                        .text_size(px(11.))
                        .focusable()
                        .tab_stop(true)
                        .cursor_pointer()
                        .child(label)
                        .on_click(reveal)
                        .tooltip(move |_, cx| tooltip(theme, detail, cx))
                }))
                .on_click(select),
        )
        .child(
            icon_button(&theme, "close-tab", Icon::Close)
                .size(px(24.))
                .on_click(close),
        )
}

pub(crate) fn new_button(theme: &Theme) -> Stateful<Div> {
    icon_button(theme, "new-tab", Icon::Add).size(HEADER_BUTTON_SIZE)
}

pub(crate) fn menu_button(theme: &Theme) -> Stateful<Div> {
    icon_button(theme, "application-menu-button", Icon::Menu).size(HEADER_BUTTON_SIZE)
}

pub(crate) fn sidebar_button(theme: &Theme, active: bool) -> Stateful<Div> {
    let focus = theme.focus;
    icon_button(theme, "toggle-sidebar", Icon::Sidebar)
        .size(HEADER_BUTTON_SIZE)
        .focusable()
        .tab_stop(true)
        .focus(move |style| style.bg(focus))
        .when(active, |button| button.bg(theme.selected))
}

pub(crate) fn navigation_button(
    theme: Theme,
    direction: NavigationDirection,
    enabled: bool,
) -> Stateful<Div> {
    let id = match direction {
        NavigationDirection::Back => "navigate-back",
        NavigationDirection::Forward => "navigate-forward",
    };
    let glyph = Icon::Navigate(direction);
    let button = if enabled {
        icon_button(&theme, id, glyph)
            .focusable()
            .tab_stop(true)
            .focus(move |style| style.bg(theme.focus))
            .on_key_down(crate::routes::handle_tab)
    } else {
        icon_slot(id).child(icon(glyph, theme.muted.opacity(0.45)))
    };
    button.size(HEADER_BUTTON_SIZE)
}

fn icon_button(theme: &Theme, id: &'static str, glyph: Icon) -> Stateful<Div> {
    let hover = theme.hover;
    icon_slot(id)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(icon(glyph, theme.muted))
}

fn icon_slot(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .rounded(px(5.))
}

enum Icon {
    Add,
    Branch,
    Close,
    Chat,
    Menu,
    Navigate(NavigationDirection),
    Sidebar,
}

fn icon(glyph: Icon, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let mut path = PathBuilder::stroke(px(1.4));
            let at = |x, y| bounds.origin + point(px(x), px(y));
            match glyph {
                Icon::Add => {
                    path.move_to(at(3., 8.));
                    path.line_to(at(13., 8.));
                    path.move_to(at(8., 3.));
                    path.line_to(at(8., 13.));
                }
                Icon::Branch => {
                    path.move_to(at(5., 5.5));
                    path.line_to(at(5., 10.5));
                    path.move_to(at(5., 10.5));
                    path.cubic_bezier_to(at(11., 5.5), at(5., 7.), at(11., 9.));
                    let radius = point(px(1.5), px(1.5));
                    for (x, y) in [(5., 4.), (5., 12.), (11., 4.)] {
                        path.move_to(at(x - 1.5, y));
                        path.arc_to(radius, px(0.), false, true, at(x + 1.5, y));
                        path.arc_to(radius, px(0.), false, true, at(x - 1.5, y));
                        path.close();
                    }
                }
                Icon::Close => {
                    path.move_to(at(5., 5.));
                    path.line_to(at(11., 11.));
                    path.move_to(at(5., 11.));
                    path.line_to(at(11., 5.));
                }
                Icon::Chat => {
                    path.move_to(at(2., 3.));
                    path.line_to(at(14., 3.));
                    path.line_to(at(14., 11.));
                    path.line_to(at(6., 11.));
                    path.line_to(at(2., 14.));
                    path.close();
                }
                Icon::Sidebar => {
                    path.move_to(at(1.5, 3.));
                    path.line_to(at(14.5, 3.));
                    path.line_to(at(14.5, 13.));
                    path.line_to(at(1.5, 13.));
                    path.close();
                    path.move_to(at(6., 3.));
                    path.line_to(at(6., 13.));
                }
                Icon::Menu => {
                    for y in [4., 8., 12.] {
                        path.move_to(at(2., y));
                        path.line_to(at(14., y));
                    }
                }
                Icon::Navigate(direction) => {
                    let at = |x, y| {
                        at(
                            if direction == NavigationDirection::Back {
                                x
                            } else {
                                16. - x
                            },
                            y,
                        )
                    };
                    path.move_to(at(8., 3.));
                    path.line_to(at(3., 8.));
                    path.line_to(at(8., 13.));
                    path.move_to(at(3., 8.));
                    path.line_to(at(13., 8.));
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(16.))
    .flex_shrink_0()
}
