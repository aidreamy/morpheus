use std::{
    cell::RefCell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    App, Bounds, ClickEvent, Context, DispatchPhase, MouseExitEvent, MouseMoveEvent, Pixels,
    RenderImage, WeakEntity, Window, canvas, div, point, prelude::*, px,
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
    frame: Option<(Mode, Arc<RenderImage>)>,
}

impl PreviewState {
    pub(super) fn release(&mut self, cx: &mut App) {
        if let Some((_, image)) = self.frame.take() {
            cx.drop_image(image, None);
        }
    }

    fn sample(
        &mut self,
        mode: Mode,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let now = Instant::now();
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
        let pixels = texture(&eye, pupil_color(mode));
        if self
            .frame
            .as_ref()
            .is_some_and(|(_, image)| image.as_bytes(0) == Some(pixels.as_raw().as_slice()))
        {
            if let Some((current_mode, _)) = &mut self.frame {
                *current_mode = mode;
            }
            return false;
        }
        let image = Arc::new(RenderImage::new(vec![Frame::new(pixels)]));
        if let Some((_, previous)) = self.frame.replace((mode, image)) {
            cx.drop_image(previous, Some(window));
        }
        true
    }
}

pub(super) const PANE_MODES: &[Mode] = &[Mode::Build, Mode::Ask, Mode::Yolo];

pub(super) fn pane_mode(mode: Mode) -> Mode {
    match mode {
        Mode::Build | Mode::Ask | Mode::Yolo => mode,
        Mode::Manager | Mode::Command => Mode::Yolo,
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
    window: &mut Window,
    cx: &mut App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let side = px(if compact { 62. } else { 80. });
    let eye = window.use_keyed_state("mode-eye", cx, |_, _| EyeView {
        state,
        mode,
        side,
        bounds: Bounds::default(),
        pending: false,
    });
    eye.update(cx, |eye, _| {
        eye.mode = mode;
        eye.side = side;
    });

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
        .child(eye)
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

struct EyeView {
    state: Rc<RefCell<PreviewState>>,
    mode: Mode,
    side: Pixels,
    bounds: Bounds<Pixels>,
    pending: bool,
}

impl Render for EyeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let state = self.state.clone();
        let pointer = self.state.clone();
        let mode = self.mode;
        canvas(
            move |bounds, window, cx| {
                let mut state = state.borrow_mut();
                if state
                    .frame
                    .as_ref()
                    .is_none_or(|(previous, _)| *previous != mode)
                {
                    state.sample(mode, bounds, window, cx);
                }
                state.frame.as_ref().map(|(_, image)| image.clone())
            },
            move |bounds, image, window, cx| {
                let entered = pointer.clone();
                window.on_mouse_event(move |_: &MouseMoveEvent, phase, _, _| {
                    if phase == DispatchPhase::Capture {
                        entered.borrow_mut().pointer_inside = Some(true);
                    }
                });
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, _| {
                    if phase == DispatchPhase::Capture {
                        pointer.borrow_mut().pointer_inside = Some(false);
                    }
                });
                if let Some(image) = image
                    && let Err(err) =
                        window.paint_image(bounds, bounds, Default::default(), image, 0, false)
                {
                    log::debug!("could not paint prompt eye: {err:#}");
                }
                if window.content_mask().bounds.intersects(&bounds) {
                    schedule_eye(&view, bounds, window, cx);
                }
            },
        )
        .size(self.side)
    }
}

fn schedule_eye(view: &WeakEntity<EyeView>, bounds: Bounds<Pixels>, window: &Window, cx: &mut App) {
    let should_start = view
        .update(cx, |eye, _| {
            eye.bounds = bounds;
            !std::mem::replace(&mut eye.pending, true)
        })
        .unwrap_or(false);
    if !should_start {
        return;
    }
    let view = view.clone();
    window
        .spawn(cx, async move |cx| {
            loop {
                cx.background_executor().timer(FRAME_INTERVAL).await;
                let keep_sampling = cx
                    .update(|window, cx| {
                        view.update(cx, |eye, cx| {
                            if eye
                                .state
                                .borrow_mut()
                                .sample(eye.mode, eye.bounds, window, cx)
                            {
                                eye.pending = false;
                                cx.notify();
                                false
                            } else {
                                true
                            }
                        })
                        .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if !keep_sampling {
                    break;
                }
            }
        })
        .detach();
}

fn texture(eye: &Eye, pupil: u32) -> RgbaImage {
    let pixel = 2. / RESOLUTION as f32;
    RgbaImage::from_fn(RESOLUTION, RESOLUTION, |x, y| {
        let x = (x as f32 + 0.5) * pixel - 1.;
        let y = (y as f32 + 0.5) * pixel - 1.;
        let paint = eye.sample(x, y, pixel);
        let [r, g, b] = paint.color(pupil);
        Rgba([b, g, r, (paint.opacity * 255.).round() as u8])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_modes_exclude_primary_only_modes() {
        assert_eq!(pane_mode(Mode::Manager), Mode::Yolo);
        assert_eq!(pane_mode(Mode::Command), Mode::Yolo);
        assert!(!PANE_MODES.contains(&Mode::Manager));
    }
}
