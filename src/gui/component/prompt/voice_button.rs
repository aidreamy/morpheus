use gpui::{App, ClickEvent, Div, Hsla, PathBuilder, Window, canvas, div, point, prelude::*, px};

use crate::theme::{self, Theme};

/// Microphone toggle placed beside the send button.
///
/// Inactive shows a muted icon on the prompt surface; active fills the button
/// with the mode accent and contrasts the icon, matching the TUI voice button.
pub(crate) fn render(
    theme: &Theme,
    active: bool,
    processing: bool,
    accent: Hsla,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let foreground = if active {
        theme::contrast_text(accent)
    } else {
        theme.muted
    };
    let hover = theme.hover;
    let button = div()
        .id("toggle-voice")
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(36.))
        .rounded(px(11.))
        .block_mouse_except_scroll()
        .cursor_pointer()
        .on_click(on_click);
    let button = if active {
        button.bg(accent)
    } else {
        button.hover(move |style| style.bg(hover))
    };
    let button = button.child(
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let at = |x, y| bounds.origin + point(px(x), px(y));
                let mut path = PathBuilder::stroke(px(1.7));
                // Capsule.
                path.move_to(at(10., 3.2));
                path.cubic_bezier_to(at(11.8, 3.2), at(12.8, 4.5), at(12.8, 6.3));
                path.line_to(at(12.8, 8.));
                path.cubic_bezier_to(at(12.8, 9.8), at(11.8, 11.2), at(10., 11.2));
                path.cubic_bezier_to(at(8.2, 11.2), at(7.2, 9.8), at(7.2, 8.));
                path.line_to(at(7.2, 6.3));
                path.cubic_bezier_to(at(7.2, 4.5), at(8.2, 3.2), at(10., 3.2));
                path.close();
                // Cradle, stem and base.
                path.move_to(at(4.8, 8.));
                path.cubic_bezier_to(at(4.8, 11.5), at(7., 13.3), at(10., 13.3));
                path.cubic_bezier_to(at(13., 13.3), at(15.2, 11.5), at(15.2, 8.));
                path.move_to(at(10., 13.3));
                path.line_to(at(10., 16.8));
                path.move_to(at(7.2, 16.8));
                path.line_to(at(12.8, 16.8));
                if let Ok(path) = path.build() {
                    window.paint_path(path, foreground);
                }
            },
        )
        .size(px(20.)),
    );
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .flex_shrink_0()
        .when(processing, |row| {
            row.child(crate::component::spinner::spinner(accent, 14.))
        })
        .child(button)
}
