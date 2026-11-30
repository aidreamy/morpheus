use std::{
    cell::RefCell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    App, Bounds, ClickEvent, Context, DispatchPhase, MouseExitEvent, MouseMoveEvent, RenderImage,
    Window, canvas, div, point, prelude::*, px,
};
use image::{Frame, Rgba, RgbaImage};
use morpheus::{
    harness::Mode,
    prompt_eye::{Eye, EyeMotion, pupil_color},
};

use crate::theme;

const RESOLUTION: u32 = 80;
const FRAME_INTERVAL: Duration = Duration::from_millis(30);

#[derive(Default)]
pub(super) struct PreviewState {
    motion: EyeMotion,
    pointer_inside: Option<bool>,
    frame: Option<(Instant, Mode, Arc<RenderImage>)>,
}

impl PreviewState {
    pub(super) fn release(&mut self, cx: &mut App) {
        if let Some((_, _, image)) = self.frame.take() {
            cx.drop_image(image, None);
        }
    }

    fn image(
        &mut self,
        mode: Mode,
        bounds: Bounds<gpui::Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Arc<RenderImage> {
        let now = Instant::now();
        if let Some((at, previous_mode, image)) = &self.frame
            && mode == *previous_mode
            && now.duration_since(*at) < FRAME_INTERVAL
        {
            return image.clone();
        }
        let mouse = window.mouse_position();
        let viewport = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
        let pointer = (self.pointer_inside.unwrap_or(true)
            && window.is_window_hovered()
            && viewport.contains(&mouse))
        .then(|| {
            let half = bounds.size.width / 2.;
            let center = bounds.center();
            (
                f32::from(mouse.x - center.x) / f32::from(half),
                f32::from(mouse.y - center.y) / f32::from(half),
            )
        });
        let eye = self.motion.frame(now, pointer, mode == Mode::Command);
        let image = texture(&eye, pupil_color(mode));
        if let Some((_, _, previous)) = self.frame.replace((now, mode, image.clone())) {
            cx.drop_image(previous, Some(window));
        }
        image
    }
}

pub(super) fn next(mode: Mode) -> Mode {
    match mode {
        Mode::Build => Mode::Ask,
        Mode::Ask | Mode::Yolo | Mode::Command => Mode::Manager,
        Mode::Manager => Mode::Build,
    }
}

pub(super) fn safe_initial(mode: Mode) -> Mode {
    match mode {
        Mode::Command | Mode::Yolo => Mode::Build,
        mode => mode,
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
    state: Rc<RefCell<PreviewState>>,
    mode: Mode,
    compact: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let side = px(if compact { 62. } else { 80. });
    let painting = painting(state, mode, side);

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

fn painting(state: Rc<RefCell<PreviewState>>, mode: Mode, side: gpui::Pixels) -> impl IntoElement {
    let paint_state = state.clone();
    canvas(
        move |bounds, window, cx| state.borrow_mut().image(mode, bounds, window, cx),
        move |bounds, image, window, _| {
            let moved = paint_state.clone();
            window.on_mouse_event(move |_: &MouseMoveEvent, phase, _, _| {
                if phase == DispatchPhase::Capture {
                    moved.borrow_mut().pointer_inside = Some(true);
                }
            });
            window.on_mouse_event(move |_: &MouseExitEvent, phase, _, _| {
                if phase == DispatchPhase::Capture {
                    paint_state.borrow_mut().pointer_inside = Some(false);
                }
            });
            if let Err(err) = window.paint_image(bounds, Default::default(), image, 0, false) {
                log::debug!("could not paint prompt eye: {err:#}");
            }
            window.request_animation_frame();
        },
    )
    .size(side)
}

fn texture(eye: &Eye, pupil: u32) -> Arc<RenderImage> {
    let pixel = 2. / RESOLUTION as f32;
    let image = RgbaImage::from_fn(RESOLUTION, RESOLUTION, |x, y| {
        let x = (x as f32 + 0.5) * pixel - 1.;
        let y = (y as f32 + 0.5) * pixel - 1.;
        let paint = eye.sample(x, y, pixel);
        let [r, g, b] = paint.color(pupil);
        Rgba([b, g, r, (paint.opacity * 255.).round() as u8])
    });
    Arc::new(RenderImage::new(vec![Frame::new(image)]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_mode_cycle_excludes_unattended_modes() {
        assert_eq!(next(Mode::Build), Mode::Ask);
        assert_eq!(next(Mode::Ask), Mode::Manager);
        assert_eq!(next(Mode::Manager), Mode::Build);
        assert_eq!(safe_initial(Mode::Yolo), Mode::Build);
        assert_eq!(safe_initial(Mode::Command), Mode::Build);
    }
}
