pub(crate) mod command_dialog;
pub(crate) mod model_picker;
pub(crate) mod panel;
pub(crate) mod slash_menu;
use gpui::{Div, ElementId, Pixels, SharedString, Stateful, div, prelude::*, px};

use crate::theme::Theme;

pub(crate) const DIVIDER_INSET: Pixels = px(12.);

pub(crate) fn header_divider(theme: &Theme) -> Div {
    div()
        .absolute()
        .left(DIVIDER_INSET)
        .right(DIVIDER_INSET)
        .bottom_0()
        .h(px(1.))
        .bg(theme.border)
}

pub(crate) fn button(
    theme: &Theme,
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
) -> Stateful<Div> {
    let hover = theme.hover;
    div()
        .id(id)
        .flex_shrink_0()
        .px(px(10.))
        .py(px(6.))
        .rounded(px(6.))
        .bg(theme.surface)
        .hover(move |style| style.bg(hover))
        .cursor_pointer()
        .text_size(px(13.))
        .child(text.into())
}
