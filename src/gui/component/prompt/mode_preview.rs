use std::time::Duration;

use gpui::{
    Animation, AnimationExt, App, Bounds, ClickEvent, Context, Hsla, Pixels, Point, Window, canvas,
    div, fill, point, prelude::*, px, size,
};
use morpheus::prompt_sprites as art;

use crate::theme::{self, SpriteColors};

const HALFTONE: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

/// The composer can audition these creatures independently of the harness mode.
#[derive(Clone, Copy, Default)]
pub(super) enum Form {
    #[default]
    Build,
    Ask,
    Yolo,
    Manager,
    Command,
    Reviewer,
}

impl Form {
    pub(super) fn next(self) -> Self {
        match self {
            Self::Build => Self::Ask,
            Self::Ask => Self::Yolo,
            Self::Yolo => Self::Manager,
            Self::Manager => Self::Command,
            Self::Command => Self::Reviewer,
            Self::Reviewer => Self::Build,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Build => "Build",
            Self::Ask => "Ask",
            Self::Yolo => "Yolo",
            Self::Manager => "Manager",
            Self::Command => "Command",
            Self::Reviewer => "Reviewer",
        }
    }

    fn sprite(self) -> &'static art::Sprite {
        match self {
            Self::Build => &art::BUILD,
            Self::Ask => &art::ASK,
            Self::Yolo => &art::YOLO,
            Self::Manager => &art::MANAGER,
            Self::Command => &art::COMMAND,
            Self::Reviewer => &art::REVIEWER,
        }
    }

    fn shades(self, colors: &SpriteColors) -> &[Hsla; 5] {
        match self {
            Self::Build => &colors.build,
            Self::Ask => &colors.ask,
            Self::Yolo => &colors.yolo,
            Self::Manager => &colors.manager,
            Self::Command => &colors.command,
            Self::Reviewer => &colors.reviewer,
        }
    }

    pub(super) fn base_color(self, colors: &SpriteColors) -> Hsla {
        self.shades(colors)[3]
    }

    pub(super) fn label_color(self, colors: &SpriteColors) -> Hsla {
        match self {
            // Keep Build's dark base color legible as small text on black.
            Self::Build => self.shades(colors)[4],
            _ => self.base_color(colors),
        }
    }

    fn idle(self) -> ([u8; 12], Duration) {
        let (steps, milliseconds) = match self {
            Self::Yolo => ([0, 0, 3, 6, 5, 4, 3, 2, 1, 0, 0, 0], 2450),
            Self::Build | Self::Manager => ([0, 0, 1, 2, 3, 4, 4, 3, 2, 1, 0, 0], 3600),
            _ => ([0, 0, 2, 3, 4, 5, 5, 4, 3, 2, 0, 0], 3100),
        };
        (steps, Duration::from_millis(milliseconds))
    }
}

pub(super) fn render(
    form: Form,
    compact: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (side, pixel_size) = if compact { (62., 2.) } else { (76., 3.) };
    let (steps, duration) = form.idle();
    let float = character(form, side, pixel_size, 0, false).with_animation(
        ("mode-creature-float", form as usize),
        Animation::new(duration).repeat(),
        move |_, phase| {
            let frame = ((phase * steps.len() as f32) as usize).min(steps.len() - 1);
            character(form, side, pixel_size, steps[frame], frame == 10)
        },
    );

    div()
        .id("mode-preview")
        .flex()
        .justify_center()
        .items_center()
        .flex_shrink_0()
        .w(px(side + 2.))
        .h(px(side + 16.))
        .cursor_pointer()
        .tooltip(move |_, cx| cx.new(|_| PreviewTooltip(form)).into())
        .on_click(on_click)
        .child(float)
}

struct PreviewTooltip(Form);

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
            .child(format!("{} preview · Tab", self.0.label()))
    }
}

fn character(form: Form, side: f32, pixel_size: f32, lift: u8, blinking: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            let colors = &theme::current(cx).sprite;
            let scale = window.scale_factor();
            // Snap the origin and cell size to physical pixels, even at fractional DPI.
            let cell_pixels = (pixel_size * scale).round().max(1.) as usize;
            let physical_pixel = px(1. / scale);
            let pixel = physical_pixel * cell_pixels as f32;
            let offset_x = (bounds.size.width - pixel * art::COLUMNS as f32) / 2.;
            let offset_y = (bounds.size.height - pixel * art::ROWS as f32 - px(12.)) / 2.;
            let origin = point(
                snap(bounds.origin.x + offset_x, scale),
                snap(
                    bounds.origin.y + (offset_y - px(f32::from(lift))).max(px(0.)),
                    scale,
                ),
            );
            shadow(colors, bounds, pixel, lift, scale, window);
            draw_sprite(form, colors, origin, pixel, blinking, window);
            draw_halftone(form, colors, origin, cell_pixels, scale, window);
        },
    )
    .size(px(side))
}

fn snap(value: Pixels, scale: f32) -> Pixels {
    px((f32::from(value) * scale).round() / scale)
}

fn draw_sprite(
    form: Form,
    colors: &SpriteColors,
    origin: Point<Pixels>,
    pixel: Pixels,
    blinking: bool,
    window: &mut Window,
) {
    let shades = form.shades(colors);
    let color = |symbol| shade(shades, colors.outline, symbol, blinking);
    for (row, pixels) in form.sprite().iter().enumerate() {
        let row_origin = point(origin.x, origin.y + pixel * row as f32);
        draw_row(pixels.as_slice(), row_origin, pixel, color, window);
    }
}

fn draw_halftone(
    form: Form,
    colors: &SpriteColors,
    origin: Point<Pixels>,
    cell_pixels: usize,
    scale: f32,
    window: &mut Window,
) {
    let sprite = form.sprite();
    let shades = form.shades(colors);
    let pixel = px(1. / scale);
    let dot_size = scale.round().max(1.) as usize;
    let width = art::COLUMNS * cell_pixels;
    let mut dots = Vec::with_capacity(width);

    // Measure the screen from the sprite so it moves with the artwork.
    for y in 0..art::ROWS * cell_pixels {
        let row = sprite[y / cell_pixels];
        let screen = HALFTONE[y / dot_size % HALFTONE.len()];
        dots.clear();
        dots.extend((0..width).map(|x| {
            let threshold = screen[x / dot_size % screen.len()];
            halftone_ink(row[x / cell_pixels], threshold)
        }));
        let row_origin = point(origin.x, origin.y + pixel * y as f32);
        draw_row(
            &dots,
            row_origin,
            pixel,
            |symbol| shade(shades, colors.outline, symbol, false),
            window,
        );
    }
}

fn halftone_ink(symbol: u8, threshold: u8) -> u8 {
    match symbol {
        b'1' if threshold < 12 => b'0',
        b'2' if threshold < 8 => b'0',
        b'3' if threshold < 5 => b'1',
        b'4' if threshold < 2 => b'3',
        _ => b'.',
    }
}

fn draw_row(
    row: &[u8],
    origin: Point<Pixels>,
    pixel: Pixels,
    color: impl Fn(u8) -> Option<Hsla>,
    window: &mut Window,
) {
    let mut x = origin.x;
    for span in row.chunk_by(|left, right| left == right) {
        let width = pixel * span.len() as f32;
        if let Some(ink) = color(span[0]) {
            window.paint_quad(fill(
                Bounds::new(point(x, origin.y), size(width, pixel)),
                ink,
            ));
        }
        x += width;
    }
}

fn shade(shades: &[Hsla; 5], outline: Hsla, symbol: u8, blinking: bool) -> Option<Hsla> {
    match symbol {
        b'#' => Some(outline),
        b'0'..=b'4' => Some(shades[(symbol - b'0') as usize]),
        b'e' => Some(shades[if blinking { 3 } else { 0 }]),
        _ => None,
    }
}

fn shadow(
    colors: &SpriteColors,
    bounds: Bounds<Pixels>,
    pixel: Pixels,
    lift: u8,
    scale: f32,
    window: &mut Window,
) {
    let center = bounds.origin.x + bounds.size.width / 2.;
    let floor = snap(bounds.origin.y + bounds.size.height - pixel * 3., scale);
    let shadow_width = if lift >= 3 { 9. } else { 11. };
    for (row, columns, ink) in [
        (0., shadow_width - 4., colors.shadow_edge),
        (1., shadow_width, colors.shadow_center),
        (2., shadow_width - 4., colors.shadow_edge),
    ] {
        let width = pixel * columns;
        let x = snap(center - width / 2., scale);
        window.paint_quad(fill(
            Bounds::new(point(x, floor + pixel * row), size(width, pixel)),
            ink,
        ));
    }
}
