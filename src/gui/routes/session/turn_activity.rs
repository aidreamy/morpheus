use std::{
    f32::consts::TAU,
    time::{Duration, Instant},
};

use gpui::{
    App, Bounds, BoxShadow, Corners, Div, Entity, Hsla, IntoElement, PathBuilder, Pixels, Point,
    RenderOnce, Window, canvas, div, point, prelude::*, px, rgb, size,
};
use morpheus::types::AgentActivity;

use crate::{theme::Theme, util::markdown::TextEnd};

const GLYPH_STEP: Duration = Duration::from_millis(267);
const LOGO_FRAME: Duration = Duration::from_millis(32);
const LOGO_ROTATION: Duration = Duration::from_millis(3000);
const LOGO_PULSE: Duration = Duration::from_millis(1350);
const AIDREAMY_PINK: u32 = 0xfc0373;
const INLINE_LOGO_SIZE: f32 = 20.;
const INLINE_LOGO_GAP: f32 = 3.;
pub(super) const INLINE_LOGO_GUTTER: Pixels = px(INLINE_LOGO_SIZE + INLINE_LOGO_GAP);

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
        animation(self.0.label(), Motion::Glyph(self.0), window, cx)
    }
}

#[derive(IntoElement)]
pub(super) struct TailLogo(pub(super) TextEnd);

impl RenderOnce for TailLogo {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let rim = crate::theme::current(cx).canvas;
        div().absolute().inset_0().child(animation(
            "aidreamy-shine",
            Motion::Tail(self.0, rim),
            window,
            cx,
        ))
    }
}

fn animation(
    key: &'static str,
    motion: Motion,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Animation> {
    let view = window.use_keyed_state(key, cx, |_, _| Animation {
        start: Instant::now(),
        pending: false,
        motion: None,
    });
    view.update(cx, |view, _| view.motion = Some(motion));
    view
}

enum Motion {
    Glyph(AgentActivity),
    Tail(TextEnd, Hsla),
}

struct Animation {
    start: Instant,
    pending: bool,
    motion: Option<Motion>,
}

impl Render for Animation {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let start = self.start;
        match self.motion.as_ref().expect("mounted animation") {
            Motion::Glyph(activity) => {
                let frames = activity.glyphs();
                let elapsed = start.elapsed().as_millis();
                let step = GLYPH_STEP.as_millis();
                let frame = (elapsed / step % frames.len() as u128) as usize;
                self.schedule(Duration::from_millis((step - elapsed % step) as u64), cx);
                div().w(px(12.)).child(frames[frame]).into_any_element()
            }
            Motion::Tail(end, rim) => {
                let end = end.clone();
                let rim = *rim;
                canvas(
                    move |bounds, window, cx| {
                        let (caret, line_height) = end.position()?;
                        if caret.x < bounds.left() || caret.x > bounds.right() {
                            return None;
                        }
                        let edge = line_height.min(px(INLINE_LOGO_SIZE));
                        let origin = caret + point(px(INLINE_LOGO_GAP), (line_height - edge) / 2.);
                        let marker = Bounds::new(origin, size(edge, edge));
                        if !window.content_mask().bounds.intersects(&marker) {
                            return None;
                        }
                        schedule(&view, LOGO_FRAME, cx);
                        Some((marker, start.elapsed()))
                    },
                    move |_, anchor, window, _| {
                        if let Some((bounds, elapsed)) = anchor {
                            paint_shine(bounds, elapsed, rim, window);
                        }
                    },
                )
                .absolute()
                .inset_0()
                .into_any_element()
            }
        }
    }
}

fn schedule(view: &gpui::WeakEntity<Animation>, delay: Duration, cx: &mut App) {
    let _ = view.update(cx, |view, cx| view.schedule(delay, cx));
}

impl Animation {
    fn schedule(&mut self, delay: Duration, cx: &mut gpui::Context<Self>) {
        if self.pending {
            return;
        }
        self.pending = true;
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(delay).await;
            let _ = view.update(cx, |view, cx| {
                view.pending = false;
                cx.notify();
            });
        })
        .detach();
    }
}

fn paint_shine(bounds: Bounds<Pixels>, elapsed: Duration, rim: Hsla, window: &mut Window) {
    let pink: Hsla = rgb(AIDREAMY_PINK).into();
    let phase = |period: Duration| TAU * (elapsed.as_secs_f32() / period.as_secs_f32()).fract();
    let (sin, cos) = phase(LOGO_ROTATION).sin_cos();
    let pulse = (1. + phase(LOGO_PULSE).cos()) * 0.5;
    let radius = bounds.size.width.min(bounds.size.height) * (0.35 + 0.07 * pulse);
    let center = bounds.center();
    let at = |x: f32, y: f32| {
        let x = (x - 768.) / 455.;
        let y = (y - 512.) / 455.;
        center + point(radius * (x * cos - y * sin), radius * (x * sin + y * cos))
    };

    let glow_radius = radius * 0.40;
    let glow_size = size(glow_radius * 2., glow_radius * 2.);
    window.paint_drop_shadows(
        Bounds::new(center - point(glow_radius, glow_radius), glow_size),
        Corners::all(glow_radius),
        &[BoxShadow {
            color: pink.opacity(0.23 + 0.25 * pulse),
            offset: point(px(0.), px(0.)),
            blur_radius: radius * 0.58,
            spread_radius: px(0.),
            inset: false,
        }],
    );
    paint_contour(PathBuilder::stroke(radius * 0.055), &at, rim, window);
    paint_contour(PathBuilder::fill(), &at, pink, window);
}

// The pink contour of assets/aidreamy.png, in the original image coordinates.
fn paint_contour(
    mut path: PathBuilder,
    at: &impl Fn(f32, f32) -> Point<Pixels>,
    color: Hsla,
    window: &mut Window,
) {
    path.move_to(at(918.0, 69.0));
    path.cubic_bezier_to(at(931.0, 78.0), at(926.9, 67.4), at(930.2, 71.2));
    path.cubic_bezier_to(at(911.0, 143.0), at(932.2, 88.9), at(914.1, 131.0));
    path.cubic_bezier_to(at(850.0, 350.0), at(892.6, 212.8), at(868.6, 279.1));
    path.cubic_bezier_to(at(830.0, 445.0), at(844.1, 372.5), at(825.8, 415.8));
    path.cubic_bezier_to(at(859.0, 474.0), at(832.2, 460.2), at(845.7, 469.6));
    path.cubic_bezier_to(at(1137.0, 465.0), at(906.9, 490.0), at(1130.8, 448.9));
    path.cubic_bezier_to(at(1111.0, 482.0), at(1141.0, 475.4), at(1117.7, 480.7));
    path.cubic_bezier_to(at(808.0, 553.0), at(1035.5, 497.1), at(851.3, 516.3));
    path.cubic_bezier_to(at(730.0, 699.0), at(777.7, 578.6), at(747.3, 657.1));
    path.cubic_bezier_to(at(640.0, 894.0), at(703.3, 764.0), at(666.7, 829.1));
    path.cubic_bezier_to(at(612.0, 956.0), at(635.7, 904.4), at(617.1, 950.9));
    path.cubic_bezier_to(at(605.0, 960.0), at(611.5, 956.5), at(605.4, 960.0));
    path.cubic_bezier_to(at(599.0, 956.0), at(600.1, 960.0), at(600.5, 958.8));
    path.cubic_bezier_to(at(697.0, 660.0), at(596.2, 950.7), at(688.0, 694.3));
    path.cubic_bezier_to(at(716.0, 575.0), at(701.8, 641.7), at(721.0, 599.8));
    path.cubic_bezier_to(at(690.0, 548.0), at(713.7, 563.4), at(700.5, 551.5));
    path.cubic_bezier_to(at(399.0, 552.0), at(641.4, 531.8), at(404.2, 567.6));
    path.cubic_bezier_to(at(399.0, 550.0), at(399.0, 551.3), at(399.0, 550.7));
    path.cubic_bezier_to(at(400.0, 545.0), at(398.9, 548.6), at(399.6, 546.0));
    path.cubic_bezier_to(at(401.0, 544.0), at(400.3, 544.7), at(400.7, 544.3));
    path.cubic_bezier_to(at(698.0, 491.0), at(408.7, 532.9), at(660.5, 500.9));
    path.cubic_bezier_to(at(738.0, 472.0), at(710.2, 487.8), at(728.7, 478.6));
    path.cubic_bezier_to(at(798.0, 349.0), at(764.8, 452.8), at(783.5, 384.2));
    path.cubic_bezier_to(at(879.0, 149.0), at(825.2, 282.9), at(852.0, 214.7));
    path.cubic_bezier_to(at(907.0, 79.0), at(887.5, 128.3), at(896.3, 96.9));
    path.cubic_bezier_to(at(918.0, 69.0), at(908.1, 77.2), at(916.0, 69.4));
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}
