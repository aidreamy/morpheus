use gpui::{Div, div, prelude::*, px};

use crate::theme::Theme;

pub(crate) fn render(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .p(px(16.))
        .gap(px(9.))
        .bg(theme.surface)
        .rounded(px(10.))
        .border_1()
        .border_color(theme.border)
}
