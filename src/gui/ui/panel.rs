use gpui::{App, CursorStyle, Div, EmptyView, Pixels, Stateful, Window, div, prelude::*, px};

use crate::{theme::Theme, ui::DIVIDER_INSET};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Left,
    Right,
}

impl Side {
    pub(crate) fn clamp_width(self, width: Pixels, window: &Window) -> Pixels {
        let maximum = (window.viewport_size().width * 0.32).min(px(480.));
        let minimum = px(match self {
            Self::Left => 144.,
            Self::Right => 190.,
        });
        width.clamp(minimum.min(maximum), maximum)
    }
}

pub(crate) fn divider(
    theme: &Theme,
    side: Side,
    resize: impl Fn(&Pixels, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let line = div()
        .absolute()
        .top_0()
        .bottom_0()
        .w(px(1.))
        .bg(theme.border);
    let hover = theme.focus;
    let handle = div()
        .id("panel-divider")
        .absolute()
        .top(DIVIDER_INSET)
        .bottom(DIVIDER_INSET)
        .w(px(8.))
        .cursor(CursorStyle::ResizeLeftRight)
        .hover(move |style| style.bg(hover.opacity(0.25)))
        .on_drag(side, |_, _, _, cx| cx.new(|_| EmptyView))
        .on_drag_move::<Side>(move |event, window, cx| {
            if *event.drag(cx) != side {
                return;
            }
            let x = event.event.position.x;
            let width = match side {
                Side::Left => x,
                Side::Right => window.viewport_size().width - x,
            };
            resize(&side.clamp_width(width, window), window, cx);
        });
    match side {
        Side::Left => handle.right_0().child(line.right_0()),
        Side::Right => handle.left_0().child(line.left_0()),
    }
}
