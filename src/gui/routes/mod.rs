pub(crate) mod preferences;
pub(crate) mod providers;
pub(crate) mod router;
pub(crate) mod session;
pub(crate) mod settings;

use gpui::{Div, Stateful, div, prelude::*, px};

use crate::{theme::Theme, ui::button};

#[derive(Default)]
pub(crate) struct Saved {
    pub(crate) model: Option<morpheus::ModelEntry>,
    pub(crate) provider_change: Option<ProviderChange>,
}

pub(crate) struct ProviderChange {
    pub(crate) previous: String,
    pub(crate) replacement: Option<String>,
}

pub(super) fn content() -> Stateful<Div> {
    div()
        .id("route-content")
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_y_scroll()
}

pub(super) fn section() -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .w_full()
        .max_w(px(760.))
        .min_w_0()
        .mx(gpui::auto())
        .p(px(20.))
}

pub(super) fn row(theme: &Theme, label: impl Into<gpui::SharedString>) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .min_w_0()
        .p(px(9.))
        .rounded(px(8.))
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(14.))
                .child(label.into()),
        )
}

pub(super) fn message(theme: &Theme, text: impl Into<gpui::SharedString>) -> Div {
    div()
        .text_size(px(13.))
        .text_color(theme.muted)
        .child(text.into())
}
