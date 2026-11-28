//! Dock for the active session's tasks, commands and subagent activity.

use gpui::{Div, Styled, Window, div, px};

use crate::theme::Theme;

pub(super) fn fits(window: &Window) -> bool {
    window.viewport_size().width >= px(800.)
}

pub(super) fn render(theme: &Theme) -> Div {
    div()
        .w(px(240.))
        .flex_shrink_0()
        .border_l_1()
        .border_color(theme.border)
        .bg(theme.panel)
}
