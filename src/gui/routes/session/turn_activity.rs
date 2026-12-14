use std::{
    f32::consts::TAU,
    time::{Duration, Instant},
};

use gpui::{
    App, Div, Entity, IntoElement, ObjectFit, RenderOnce, StyledImage as _, Window, canvas, div,
    img, prelude::*, px,
};
use morpheus::types::AgentActivity;

use crate::theme::Theme;

const GLYPH_STEP: Duration = Duration::from_millis(267);
const LOGO_FRAME: Duration = Duration::from_millis(45);
const LOGO_PERIOD: Duration = Duration::from_millis(1200);

pub(super) fn status(theme: &Theme, activity: AgentActivity) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .text_color(theme.muted)
        .child(activity.label())
        .child(ActivityGlyph(activity))
}

#[derive(IntoElement)]
struct ActivityGlyph(AgentActivity);

impl RenderOnce for ActivityGlyph {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let clock = Clock::state(self.0.label(), window, cx);
        let frames = self.0.glyphs();
        let elapsed = clock.read(cx).start.elapsed().as_millis();
        let step = GLYPH_STEP.as_millis();
        let frame = (elapsed / step % frames.len() as u128) as usize;
        Clock::schedule(
            &clock,
            Duration::from_millis((step - elapsed % step) as u64),
            cx,
        );
        div().w(px(12.)).child(frames[frame])
    }
}

#[derive(IntoElement)]
pub(super) struct TailLogo;

impl RenderOnce for TailLogo {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let clock = Clock::state("aidreamy-pulse", window, cx);
        let elapsed = clock.read(cx).start.elapsed().as_secs_f32();
        let phase = elapsed / LOGO_PERIOD.as_secs_f32() * TAU;
        let scale = 0.86 + 0.14 * phase.cos();
        let height = px(32.);
        let width = height * 1.5; // Native aspect ratio of the transparent PNG.

        div()
            .relative()
            .w(width)
            .h(height)
            .flex()
            .items_center()
            .justify_center()
            .child(
                img(crate::assets::AIDREAMY_LOGO.clone())
                    .object_fit(ObjectFit::Contain)
                    .w(width * scale)
                    .h(height * scale),
            )
            .child(
                canvas(
                    move |bounds, window, cx| {
                        if window.content_mask().bounds.intersects(&bounds) {
                            Clock::schedule(&clock, LOGO_FRAME, cx);
                        }
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .inset_0(),
            )
    }
}

struct Clock {
    start: Instant,
    pending: bool,
}

impl Clock {
    fn state(key: &'static str, window: &mut Window, cx: &mut App) -> Entity<Self> {
        window.use_keyed_state(key, cx, |_, _| Self {
            start: Instant::now(),
            pending: false,
        })
    }

    fn schedule(clock: &Entity<Self>, delay: Duration, cx: &mut App) {
        if clock.read(cx).pending {
            return;
        }
        clock.update(cx, |clock, cx| {
            clock.pending = true;
            cx.spawn(async move |clock, cx| {
                cx.background_executor().timer(delay).await;
                let _ = clock.update(cx, |clock, cx| {
                    clock.pending = false;
                    cx.notify();
                });
            })
            .detach();
        });
    }
}
