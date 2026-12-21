pub(crate) mod download;
pub(crate) mod issues;
pub(crate) mod preferences;
pub(crate) mod providers;
pub(crate) mod router;
pub(crate) mod session;
pub(crate) mod settings;

use gpui::{
    App, ClickEvent, Context, Div, FontWeight, KeyDownEvent, Modifiers, Pixels, Stateful,
    WeakEntity, Window, div, prelude::*, px,
};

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

/// Move focus between the route's controls on Tab/Shift+Tab. The prompt
/// fields do not consume Tab in single-line mode, so the route container
/// handles it for every focusable control below.
pub(super) fn handle_tab(event: &KeyDownEvent, window: &mut Window, cx: &mut App) {
    if event.keystroke.key != "tab" {
        return;
    }
    let modifiers = event.keystroke.modifiers;
    if modifiers == Modifiers::none() {
        window.focus_next(cx);
        cx.stop_propagation();
    } else if modifiers
        == (Modifiers {
            shift: true,
            ..Modifiers::none()
        })
    {
        window.focus_prev(cx);
        cx.stop_propagation();
    }
}

/// Attach a route action to a button. The shared button is focusable and a
/// tab stop, and GPUI turns Enter/Space on a focused element with a click
/// listener into a click, so the keyboard and mouse paths run this same
/// closure.
pub(super) fn activate<T: 'static>(
    cx: &mut Context<T>,
    button: Stateful<Div>,
    action: impl Fn(&mut T, &mut Context<T>) + 'static,
) -> Stateful<Div> {
    button.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| action(this, cx)))
}

/// [`activate`] for rows built inside a list whose render closure gets the
/// view as a weak entity instead of a `Context`.
pub(super) fn activate_weak<T: 'static>(
    view: WeakEntity<T>,
    button: Stateful<Div>,
    action: impl Fn(&mut T, &mut Context<T>) + 'static,
) -> Stateful<Div> {
    button.on_click(move |_: &ClickEvent, _, cx: &mut App| {
        let _ = view.update(cx, |this, cx| action(this, cx));
    })
}

pub(super) fn content() -> Stateful<Div> {
    div()
        .id("route-content")
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_y_scroll()
}

pub(super) const ROUTE_INSET: Pixels = px(20.);

pub(super) fn route_title(title: &'static str) -> Div {
    div()
        .absolute()
        .top_0()
        .left(ROUTE_INSET)
        .h(ROUTE_INSET)
        .flex()
        .items_center()
        .whitespace_nowrap()
        .line_height(px(16.))
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title)
}

pub(super) fn titled_section(title: &'static str, section: Div) -> Div {
    div().relative().child(section).child(route_title(title))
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
        .p(ROUTE_INSET)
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
