//! Transient notifications for the desktop.
//!
//! The terminal owns a toast slot in its footer; the desktop floats the same
//! notices over the bottom-right corner so an event-driven message (a retry,
//! a failed MCP server, a warning from the agent loop) never takes over the
//! inline status row above the prompt. Toasts expire on their own and can be
//! dismissed with a click.

use std::time::Duration;

use gpui::{App, ClickEvent, Div, FontWeight, Hsla, Window, div, prelude::*, px};

use crate::theme::Theme;

pub(crate) type ToastId = u64;

const MAX_VISIBLE: usize = 4;
const DEFAULT_DURATION: Duration = Duration::from_secs(6);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToastVariant {
    Info,
    Success,
    Warning,
    Error,
}

impl ToastVariant {
    pub(crate) fn color(self, theme: &Theme) -> Hsla {
        match self {
            Self::Info => theme.info,
            Self::Success => theme.success,
            Self::Warning => theme.warning,
            Self::Error => theme.error,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Toast {
    pub title: Option<String>,
    pub message: String,
    pub variant: ToastVariant,
    pub duration: Duration,
}

impl Toast {
    pub(crate) fn new(message: impl Into<String>, variant: ToastVariant) -> Self {
        Self {
            title: None,
            message: message.into(),
            variant,
            duration: DEFAULT_DURATION,
        }
    }

    pub(crate) fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub(crate) fn duration(mut self, duration: Duration) -> Self {
        self.duration = duration;
        self
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ActiveToast {
    pub id: ToastId,
    pub toast: Toast,
}

/// The visible toast stack, in display order (oldest first).
#[derive(Default)]
pub(crate) struct State {
    toasts: Vec<ActiveToast>,
    next_id: ToastId,
}

impl State {
    pub(crate) fn push(&mut self, toast: Toast) -> ToastId {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        if self.toasts.len() >= MAX_VISIBLE {
            self.toasts.remove(0);
        }
        self.toasts.push(ActiveToast { id, toast });
        id
    }

    pub(crate) fn remove(&mut self, id: ToastId) -> bool {
        let len = self.toasts.len();
        self.toasts.retain(|toast| toast.id != id);
        self.toasts.len() != len
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.toasts.is_empty()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &ActiveToast> {
        self.toasts.iter()
    }
}

/// Render the stack in the bottom-right corner. `on_dismiss` is called when
/// the user clicks a toast; each card owns its own copy of the callback.
pub(crate) fn render<F>(theme: &Theme, state: &State, on_dismiss: F) -> Option<Div>
where
    F: Fn(ToastId, &ClickEvent, &mut Window, &mut App) + Clone + 'static,
{
    if state.is_empty() {
        return None;
    }
    Some(
        div()
            .absolute()
            .top(px(58.))
            .right(px(16.))
            .flex()
            .flex_col()
            .items_end()
            .gap(px(8.))
            .children(
                state
                    .iter()
                    .map(|active| card(theme, active, on_dismiss.clone())),
            ),
    )
}

fn card<F>(theme: &Theme, active: &ActiveToast, on_dismiss: F) -> gpui::Stateful<Div>
where
    F: Fn(ToastId, &ClickEvent, &mut Window, &mut App) + 'static,
{
    let accent = active.toast.variant.color(theme);
    let id = active.id;
    div()
        .id(("toast", id))
        .w(px(360.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .p(px(12.))
        .rounded(px(8.))
        .border_1()
        .border_color(accent)
        .bg(theme.menu)
        .shadow_md()
        .occlude()
        .cursor_pointer()
        .on_click(move |event, window, cx| on_dismiss(id, event, window, cx))
        .children(active.toast.title.as_ref().map(|title| {
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .child(title.clone())
        }))
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(18.))
                .text_color(theme.text)
                .child(active.toast.message.clone()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toast(message: &str) -> Toast {
        Toast::new(message, ToastVariant::Info)
    }

    #[test]
    fn push_returns_a_new_id_for_every_toast() {
        let mut state = State::default();
        let first = state.push(toast("first"));
        let second = state.push(toast("second"));
        assert_ne!(first, second);
        assert_eq!(state.iter().count(), 2);
    }

    #[test]
    fn remove_dismisses_only_the_requested_toast() {
        let mut state = State::default();
        let first = state.push(toast("first"));
        state.push(toast("second"));

        assert!(state.remove(first));
        assert!(!state.remove(first));
        assert_eq!(
            state
                .iter()
                .map(|active| active.toast.message.as_str())
                .collect::<Vec<_>>(),
            vec!["second"]
        );
    }

    #[test]
    fn the_oldest_toast_is_dropped_when_the_stack_is_full() {
        let mut state = State::default();
        for index in 0..MAX_VISIBLE {
            state.push(toast(&format!("toast {index}")));
        }
        state.push(toast("newest"));

        assert_eq!(state.iter().count(), MAX_VISIBLE);
        assert_eq!(
            state.iter().next().unwrap().toast.message,
            "toast 1",
            "the oldest toast leaves the stack first"
        );
        assert_eq!(
            state.iter().last().unwrap().toast.message,
            "newest",
            "the newest toast is still visible"
        );
    }

    #[test]
    fn empty_state_renders_nothing() {
        let theme = crate::theme::morpheus();
        let state = State::default();
        assert!(render(&theme, &state, |_, _, _, _| {}).is_none());
    }
}
