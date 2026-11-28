use gpui::{Div, Styled, div, px};

use crate::theme::Theme;

pub(crate) fn render(theme: &Theme) -> Div {
    div()
        .w(px(208.))
        .flex_shrink_0()
        .border_r_1()
        .border_color(theme.border)
        .bg(theme.panel)
}
