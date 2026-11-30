use gpui::{App, ClickEvent, FontWeight, Window, div, prelude::*, px};
use morpheus::harness::PermissionAction;

use super::agent_loop::Approval;
use crate::theme::Theme;

fn actions() -> [(&'static str, PermissionAction); 3] {
    [
        ("Allow", PermissionAction::Allow),
        ("Allow once", PermissionAction::AllowOnce),
        ("Deny", PermissionAction::Deny),
    ]
}

pub(super) fn render<F>(theme: Theme, approval: &Approval, on_answer: F) -> impl IntoElement
where
    F: Fn(PermissionAction, &ClickEvent, &mut Window, &mut App) + Clone + 'static,
{
    let mut card = div()
        .flex()
        .flex_col()
        .min_h(px(91.))
        .w_full()
        .mb(px(8.))
        .p(px(10.))
        .rounded(px(12.))
        .border_1()
        .border_color(theme.menu_border)
        .bg(theme.menu)
        .text_color(theme.text);
    // Let the scrollable details give up space to the composer controls.
    card.style().flex_shrink = Some(2.);
    card.child(
        div()
            .flex_shrink_0()
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(px(14.))
            .line_height(px(18.))
            .child(format!("Allow {}?", approval.tool)),
    )
    .child(
        div()
            .id("permission-details")
            .mt(px(5.))
            .min_h(px(14.))
            .max_h(px(64.))
            .overflow_y_scroll()
            .text_size(px(12.))
            .line_height(px(14.))
            .text_color(theme.muted)
            .child(approval.description.clone())
            .child(approval.args.clone()),
    )
    .child(
        div()
            .flex()
            .flex_shrink_0()
            .justify_end()
            .gap(px(6.))
            .mt(px(8.))
            .children(actions().into_iter().map(|(label, action)| {
                let on_answer = on_answer.clone();
                div()
                    .id(label)
                    .px(px(9.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .bg(theme.surface)
                    // Reachable with Tab; GPUI turns Enter/Space on the
                    // focused element into a click, so approval works from
                    // the keyboard too (same request-id check downstream).
                    .focusable()
                    .tab_stop(true)
                    .hover(move |style| style.bg(theme.hover))
                    .focus(move |style| style.bg(theme.focus))
                    .child(label)
                    .on_click(move |event, window, cx| on_answer(action, event, window, cx))
            })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_card_offers_an_allow_action() {
        assert!(actions().contains(&("Allow", PermissionAction::Allow)));
    }
}
