use morpheus::harness::Mode;
use morpheus::prompt_sprites::{self as art, Sprite};
use morpheus_tui::core::lib::rgba::RGBA;
use ratatui::{buffer::Buffer, layout::Rect};

use crate::theme::{Theme, blend, contrast_fg, rgba_color};

const PIXEL_ROWS: usize = art::ROWS.div_ceil(2);
const OUTLINE: usize = 5;
pub(crate) const WIDTH: u16 = art::COLUMNS.div_ceil(2) as u16;
pub(crate) const HEIGHT: u16 = PIXEL_ROWS.div_ceil(2) as u16;
pub(crate) const BOTTOM_GAP: u16 = 1;

pub(crate) fn render(buf: &mut Buffer, area: Rect, mode: Mode, accent: RGBA, theme: &Theme) {
    let sprite = match mode {
        Mode::Build => &art::BUILD,
        Mode::Ask => &art::ASK,
        Mode::Yolo => &art::YOLO,
        Mode::Command => &art::COMMAND,
        Mode::Manager => &art::MANAGER,
    };
    let ink = blend(theme.background, contrast_fg(theme.background), 0.13);
    let palette = [
        ink,
        blend(ink, accent, 0.52),
        blend(ink, accent, 0.78),
        accent,
        blend(accent, theme.text, 0.42),
        blend(theme.background, accent, 0.44),
    ]
    .map(rgba_color);
    let top = area.bottom().saturating_sub(HEIGHT + BOTTOM_GAP);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let (upper, lower) = halves(sprite, x, y);
            let Some(cell) = buf.cell_mut((area.x + x, top + y)) else {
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

fn halves(sprite: &Sprite, x: u16, y: u16) -> (Option<usize>, Option<usize>) {
    let x = usize::from(x) * 2;
    let y = usize::from(y) * 4;
    (sample(sprite, x, y), sample(sprite, x, y + 2))
}

// Half blocks are nearly square. Each one represents a 2×2 region
// of the original sprite, with dark pixels retained for facial details.
fn sample(sprite: &Sprite, x: usize, y: usize) -> Option<usize> {
    let mut outline = false;
    let mut eyes = 0;
    let mut shades = 0;
    let mut sum = 0;
    for row in sprite.iter().skip(y).take(2) {
        for &pixel in row.iter().skip(x).take(2) {
            match pixel {
                b'#' => outline = true,
                b'e' | b'0' => eyes += if pixel == b'e' { 2 } else { 1 },
                b'1'..=b'4' => {
                    shades += 1;
                    sum += usize::from(pixel - b'0');
                }
                _ => {}
            }
        }
    }
    if eyes >= 2 || (eyes > 0 && shades == 0) {
        Some(0)
    } else if shades != 0 {
        Some((sum + shades / 2) / shades)
    } else {
        outline.then_some(OUTLINE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_avatar_preserves_the_silhouettes_and_eyes() {
        let mut silhouettes = std::collections::HashSet::new();
        for sprite in [
            &art::BUILD,
            &art::ASK,
            &art::YOLO,
            &art::MANAGER,
            &art::COMMAND,
            &art::REVIEWER,
        ] {
            let cells: Vec<_> = (0..HEIGHT)
                .flat_map(|y| (0..WIDTH).map(move |x| halves(sprite, x, y)))
                .collect();
            assert!(cells.iter().any(|&(a, b)| a == Some(0) || b == Some(0)));
            assert!(cells.iter().any(|&(a, b)| a.is_some() != b.is_some()));
            let silhouette: Vec<_> = cells
                .into_iter()
                .map(|(a, b)| (a.is_some(), b.is_some()))
                .collect();
            assert!(silhouettes.insert(silhouette));
        }
    }
}
