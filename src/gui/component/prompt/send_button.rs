use gpui::{
    App, Bounds, ClickEvent, Div, Hsla, PathBuilder, Pixels, Stateful, Window, canvas, div, point,
    prelude::*, px,
};

use crate::theme::Theme;

pub(super) fn render(
    theme: &Theme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    icon_button(
        theme,
        "send-prompt",
        on_click,
        |bounds, foreground, window| {
            let mut path = PathBuilder::fill();
            let at = |x, y| bounds.origin + point(px(x), px(y));
            path.move_to(at(15.5, 2.5));
            path.line_to(at(8., 12.5));
            path.line_to(at(2.5, 9.5));
            path.close();
            path.move_to(at(16.75, 3.25));
            path.line_to(at(14.5, 17.));
            path.line_to(at(9.5, 13.5));
            path.close();
            path.move_to(at(5.5, 13.75));
            path.line_to(at(6.5, 14.5));
            path.line_to(at(3.5, 17.5));
            path.line_to(at(2.5, 16.75));
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, foreground);
            }
        },
    )
}

pub(super) fn render_stop(
    theme: &Theme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    icon_button(
        theme,
        "stop-prompt",
        on_click,
        |bounds, foreground, window| {
            let mut path = PathBuilder::fill();
            let at = |x, y| bounds.origin + point(px(x), px(y));
            path.move_to(at(6.5, 5.));
            path.line_to(at(13.5, 5.));
            path.curve_to(at(15., 6.5), at(15., 5.));
            path.line_to(at(15., 13.5));
            path.curve_to(at(13.5, 15.), at(15., 15.));
            path.line_to(at(6.5, 15.));
            path.curve_to(at(5., 13.5), at(5., 15.));
            path.line_to(at(5., 6.5));
            path.curve_to(at(6.5, 5.), at(5., 5.));
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, foreground);
            }
        },
    )
}

fn icon_button(
    theme: &Theme,
    id: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    draw: impl Fn(Bounds<Pixels>, Hsla, &mut Window) + 'static,
) -> Stateful<Div> {
    let hover = theme.action_hover;
    let foreground = theme.action_text;
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(36.))
        .rounded(px(11.))
        .bg(theme.action)
        .hover(move |style| style.bg(hover))
        .block_mouse_except_scroll()
        .cursor_pointer()
        .on_click(on_click)
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _| draw(bounds, foreground, window),
            )
            .size(px(20.)),
        )
}
