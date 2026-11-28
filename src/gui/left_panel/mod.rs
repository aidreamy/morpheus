use gpui::{App, Div, ParentElement, Pixels, Styled, Window, div};

use crate::{
    theme::Theme,
    ui::panel::{self, Side},
};

pub(crate) fn render(
    theme: &Theme,
    width: Pixels,
    resize: impl Fn(&Pixels, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .relative()
        .w(width)
        .flex_shrink_0()
        .bg(theme.panel)
        .child(panel::divider(theme, Side::Left, resize))
}
