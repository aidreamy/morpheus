//! Shared loading spinner for the desktop UI.
//!
//! The desktop already draws a smooth rotating arc for running tool calls
//! (`tool-spinner.svg`). This component reuses that visual language so every
//! loading state has the same polished look instead of using a toast.

use std::time::Duration;

use gpui::{Hsla, TimedTransformation, Transformation, prelude::*, px, svg};

/// A smooth rotating arc spinner in `color` at `size` pixels.
pub(crate) fn spinner(color: Hsla, size: f32) -> impl IntoElement {
    svg()
        .path("tool-spinner.svg")
        .size(px(size))
        .text_color(color)
        .flex_shrink_0()
        .with_timed_transformation(
            TimedTransformation::rotation(Duration::from_millis(850), Transformation::default())
                .with_max_fps(1000. / 60.),
        )
}
