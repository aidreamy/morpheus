use std::time::Duration;

use morpheus::{
    harness::Mode,
    prompt_eye::{Eye, Paint, pupil_color},
};
use morpheus_tui::core::lib::rgba::RGBA;
use ratatui::{buffer::Buffer, layout::Rect, style::Color};

use crate::theme::{blend, contrast_fg, rgba_color};

pub(crate) const WIDTH: u16 = 14;
pub(crate) const HEIGHT: u16 = 6;
pub(crate) const BOTTOM_GAP: u16 = 1;
pub(crate) const FRAME_INTERVAL: Duration = Duration::from_millis(150);
pub(crate) const INTERACTIVE_INTERVAL: Duration = Duration::from_millis(72);
const TONES: usize = 8;
const SHADOW_TONES: usize = 3;
const DUST_INDEX: usize = TONES * 2 + SHADOW_TONES;
const LID_INDEX: usize = DUST_INDEX + 2;

pub(crate) fn bounds(prompt: Rect, space: u16) -> Rect {
    Rect::new(
        prompt.x.saturating_sub(space),
        prompt.bottom().saturating_sub(HEIGHT + BOTTOM_GAP),
        WIDTH,
        HEIGHT,
    )
}

pub(crate) fn pointer_delta(area: Rect, x: u16, y: u16) -> (f32, f32) {
    let half_width = f32::from(area.width) / 2.;
    let mid_x = f32::from(area.x) + half_width;
    let mid_y = f32::from(area.y) + f32::from(area.height) / 2.;
    (
        (f32::from(x) + 0.5 - mid_x) / half_width,
        (f32::from(y) + 0.5 - mid_y) * 2. / half_width,
    )
}

pub(crate) fn render(buf: &mut Buffer, area: Rect, mode: Mode, background: RGBA, eye: &Eye) {
    let pupil = pupil_color(mode);
    let palette: [Color; LID_INDEX + TONES] = std::array::from_fn(|index| {
        if index >= LID_INDEX {
            let paint = Paint {
                tone: (index - LID_INDEX) as f32 / (TONES - 1) as f32,
                eyelid: 1.,
                ..Paint::default()
            };
            let [r, g, b] = paint.color(pupil);
            return Color::Rgb(r, g, b);
        }
        if index >= DUST_INDEX {
            let paint = Paint {
                tone: 0.18,
                dust: [0.61, 1.][index - DUST_INDEX],
                ..Paint::default()
            };
            let [r, g, b] = paint.color(pupil);
            return Color::Rgb(r, g, b);
        }
        if index >= TONES * 2 {
            let weight = [0.055, 0.082, 0.112][index - TONES * 2];
            return rgba_color(blend(background, contrast_fg(background), weight));
        }
        let paint = Paint {
            tone: (index % TONES) as f32 / (TONES - 1) as f32,
            pigment: f32::from(index >= TONES),
            ..Paint::default()
        };
        let [r, g, b] = paint.color(pupil);
        Color::Rgb(r, g, b)
    });
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let (upper, lower) = halves(eye, x, y);
            let Some(cell) = buf.cell_mut((area.x + x, area.y + y)) else {
                continue;
            };
            match (upper, lower) {
                (Some(upper), Some(lower)) if upper == lower => {
                    cell.set_char('█').set_fg(palette[upper]);
                }
                (Some(upper), Some(lower)) => {
                    cell.set_char('▀')
                        .set_fg(palette[upper])
                        .set_bg(palette[lower]);
                }
                (Some(upper), None) => {
                    cell.set_char('▀').set_fg(palette[upper]);
                }
                (None, Some(lower)) => {
                    cell.set_char('▄').set_fg(palette[lower]);
                }
                (None, None) => {}
            }
        }
    }
}

fn halves(eye: &Eye, x: u16, y: u16) -> (Option<usize>, Option<usize>) {
    (sample(eye, x, y * 2), sample(eye, x, y * 2 + 1))
}

fn sample(eye: &Eye, x: u16, y: u16) -> Option<usize> {
    // Sample coverage and pigment separately to preserve the moving pupil.
    let pixel = 2. / f32::from(WIDTH);
    let x = (f32::from(x) + 0.5 - f32::from(WIDTH) / 2.) * pixel;
    let y = (f32::from(y) + 0.5 - f32::from(HEIGHT)) * pixel;
    let mut opacity = 0.;
    let mut energy = 0.;
    let mut pigment = 0.;
    let mut eyelid = 0.;
    let mut ground_shadow = 0.;
    let mut dust = 0.;
    for (offset_x, offset_y) in [(-0.26, -0.26), (0.26, -0.26), (-0.26, 0.26), (0.26, 0.26)] {
        let paint = eye.sample(x + offset_x * pixel, y + offset_y * pixel, pixel * 0.45);
        dust += paint.opacity * paint.dust * 0.25;
        if paint.shadow {
            ground_shadow += paint.opacity * 0.25;
            continue;
        }
        opacity += paint.opacity * 0.25;
        energy += paint.opacity * paint.tone * 0.25;
        pigment += paint.opacity * paint.pigment * 0.25;
        eyelid += paint.opacity * paint.eyelid * 0.25;
    }
    if dust > 0.14 {
        return Some(DUST_INDEX + usize::from(dust > 0.31));
    }
    if opacity < 0.46 {
        return (ground_shadow > 0.045).then(|| {
            TONES * 2 + usize::from(ground_shadow > 0.12) + usize::from(ground_shadow > 0.23)
        });
    }
    let tone = (energy / opacity) * opacity.sqrt();
    let material = if eyelid > opacity * 0.43 {
        LID_INDEX
    } else {
        usize::from(pigment > opacity * 0.32) * TONES
    };
    Some(material + (tone * (TONES - 1) as f32).round() as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_avatar_eye_moves_its_pupil_between_holds() {
        let frame = |phase| {
            let eye = &Eye::new(phase);
            (0..HEIGHT)
                .flat_map(|y| (0..WIDTH).map(move |x| halves(eye, x, y)))
                .collect::<Vec<_>>()
        };
        let pigment_positions = |frame: Vec<(Option<usize>, Option<usize>)>| {
            frame
                .into_iter()
                .enumerate()
                .filter(|(_, (top, bottom))| {
                    [*top, *bottom]
                        .into_iter()
                        .flatten()
                        .any(|value| (TONES..TONES * 2).contains(&value))
                })
                .map(|(index, _)| index)
                .collect::<Vec<_>>()
        };
        let left = pigment_positions(frame(0.));
        let right = pigment_positions(frame(0.42));
        let down = pigment_positions(frame(0.65));
        assert!(!left.is_empty() && !right.is_empty() && !down.is_empty());
        assert_ne!(left, right);
        assert_ne!(right, down);
        assert_eq!(left, pigment_positions(frame(1.)));
    }
}
