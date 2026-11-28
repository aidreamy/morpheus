use gpui::{
    App, ClickEvent, Div, PathBuilder, Stateful, Window, canvas, div, point, prelude::*, px,
};

use crate::theme::Theme;

pub(super) fn render(
    theme: &Theme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let hover = theme.action_hover;
    let foreground = theme.action_text;
    div()
        .id("send-prompt")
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
                move |bounds, (), window, _| {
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
            .size(px(20.)),
        )
}
