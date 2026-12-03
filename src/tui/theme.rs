pub use morpheus::theme::*;
use morpheus_tui::core::lib::rgba::RGBA;
use ratatui::style::Color;

/// Map a theme [`RGBA`] onto a ratatui [`Color`], honoring the crate-wide
/// transparency convention (see the renderables in `morpheus-tui`, e.g.
/// `diff.rs`): alpha 0 means "no fill" and maps to [`Color::Reset`] so the
/// terminal's own default background shows through instead of an opaque
/// RGB(0,0,0) block. The `/background` toggle relies on this by zeroing the
/// active theme's background alpha.
pub fn rgba_color(rgba: RGBA) -> Color {
    let (r, g, b, a) = rgba.to_ints();
    if a == 0 {
        Color::Reset
    } else {
        Color::Rgb(r, g, b)
    }
}

/// Black or white [`Color`] with readable contrast on `bg`, for text drawn
/// directly over a theme color (colored tags, indicators, rows).
pub fn contrast_color(bg: RGBA) -> Color {
    let (r, g, b, _) = bg.to_ints();
    if luminance(r, g, b) > CONTRAST_LUMINANCE_PIVOT {
        Color::Rgb(0, 0, 0)
    } else {
        Color::Rgb(255, 255, 255)
    }
}

/// [`blend`] for the ratatui [`Color`] API: RGB-only (non-RGB inputs fall
/// back to black), `amount` = weight of `fg`. Used by logo float effects
/// and home-screen decorations that work in raw `Color`s.
pub fn blend_color(fg: Color, bg: Color, amount: f64) -> Color {
    let (r1, g1, b1) = match fg {
        Color::Rgb(r, g, b) => (r, g, b),
        _ => (0, 0, 0),
    };
    let (r2, g2, b2) = match bg {
        Color::Rgb(r, g, b) => (r, g, b),
        _ => (0, 0, 0),
    };
    Color::Rgb(
        (r1 as f64 * amount + r2 as f64 * (1.0 - amount)) as u8,
        (g1 as f64 * amount + g2 as f64 * (1.0 - amount)) as u8,
        (b1 as f64 * amount + b2 as f64 * (1.0 - amount)) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_color_maps_alpha_zero_to_reset() {
        assert_eq!(rgba_color(RGBA::from_ints(7, 7, 10, 0)), Color::Reset);
        assert_eq!(
            rgba_color(RGBA::from_ints(0x07, 0x07, 0x0a, 255)),
            Color::Rgb(0x07, 0x07, 0x0a)
        );
    }
}
