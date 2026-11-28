use std::{cell::RefCell, collections::HashMap, sync::Arc};

use gpui::{
    Animation, AnimationExt, App, ClickEvent, Context, RenderImage, Window, canvas, div,
    prelude::*, px,
};
use image::{Frame, Rgba, RgbaImage};
use morpheus::{
    harness::Mode,
    prompt_eye::{Eye, PERIOD, pupil_color},
};

use crate::theme;

const RESOLUTION: u32 = 80;
const FRAMES: usize = 120;

type TextureKey = (u32, usize);

thread_local! {
    // Upload each phase only once. The same painted frame can be reused across tabs.
    static TEXTURES: RefCell<HashMap<TextureKey, Arc<RenderImage>>> = RefCell::default();
}

pub(super) fn next(mode: Mode) -> Mode {
    match mode {
        Mode::Build => Mode::Ask,
        Mode::Ask => Mode::Yolo,
        Mode::Yolo => Mode::Manager,
        Mode::Manager => Mode::Command,
        Mode::Command => Mode::Build,
    }
}

pub(super) fn label(mode: Mode) -> &'static str {
    match mode {
        Mode::Build => "Build",
        Mode::Ask => "Ask",
        Mode::Yolo => "Yolo",
        Mode::Manager => "Manager",
        Mode::Command => "Command",
    }
}

pub(super) fn render(
    mode: Mode,
    compact: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let side = px(if compact { 62. } else { 80. });
    let painting = painting(mode, side, 0).with_animation(
        ("mode-eye", mode as usize),
        Animation::new(PERIOD).repeat(),
        move |_, phase| painting(mode, side, (phase * FRAMES as f32) as usize % FRAMES),
    );

    div()
        .id("mode-preview")
        .flex()
        .justify_center()
        .items_center()
        .flex_shrink_0()
        .w(side + px(4.))
        .h(side + px(12.))
        .cursor_pointer()
        .tooltip(move |_, cx| cx.new(|_| PreviewTooltip(mode)).into())
        .on_click(on_click)
        .child(painting)
}

struct PreviewTooltip(Mode);

impl Render for PreviewTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        div()
            .rounded(px(7.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.menu)
            .px(px(9.))
            .py(px(5.))
            .text_size(px(12.))
            .text_color(theme.text)
            .child(format!("{} preview · Tab", label(self.0)))
    }
}

fn painting(mode: Mode, side: gpui::Pixels, frame: usize) -> impl IntoElement {
    canvas(
        move |_, _, _| texture(frame, pupil_color(mode)),
        |bounds, image, window, _| {
            if let Err(err) = window.paint_image(bounds, Default::default(), image, 0, false) {
                log::debug!("could not paint prompt eye: {err:#}");
            }
        },
    )
    .size(side)
}

fn texture(frame: usize, pupil: u32) -> Arc<RenderImage> {
    TEXTURES.with_borrow_mut(|textures| {
        textures
            .entry((pupil, frame))
            .or_insert_with(|| {
                let eye = Eye::new(frame as f32 / FRAMES as f32);
                let pixel = 2. / RESOLUTION as f32;
                let image = RgbaImage::from_fn(RESOLUTION, RESOLUTION, |x, y| {
                    let x = (x as f32 + 0.5) * pixel - 1.;
                    let y = (y as f32 + 0.5) * pixel - 1.;
                    let paint = eye.sample(x, y, pixel);
                    let [r, g, b] = paint.color(pupil);
                    Rgba([b, g, r, (paint.opacity * 255.).round() as u8])
                });
                Arc::new(RenderImage::new(vec![Frame::new(image)]))
            })
            .clone()
    })
}
