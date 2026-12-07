use ratatui::style::Color;

use crate::theme::{CONTRAST_LUMINANCE_PIVOT, Theme, blend, blend_color, luminance, rgba_color};

/// Amount of the theme's foreground/background separation used to lift cards.
const CARD_SURFACE_BLEND: f32 = 0.10;
/// Weight of the primary ink that keeps captions and chart marks legible on the card surface.
const CARD_INK_BLEND: f64 = 0.15;

/// Colors for the metric cards, the route, and its overlays. The route and
/// its overlays follow the terminal theme.
#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub text: Color,
    pub caption: Color,
    pub panel_heading: Color,
    pub track: Color,
    pub selected: Option<Color>,
    pub selected_text: Color,
    pub surface: Color,
    pub notice: Color,
    pub metrics: [Color; 4],
    pub clarification: [Color; 4],
}

impl Palette {
    const DARK: Self = Self {
        text: Color::Rgb(225, 234, 237),
        caption: Color::Rgb(164, 181, 191),
        panel_heading: Color::Rgb(27, 39, 48),
        track: Color::Rgb(113, 139, 152),
        selected: Some(Color::Rgb(40, 63, 78)),
        selected_text: Color::Rgb(238, 247, 251),
        surface: Color::Rgb(25, 33, 40),
        notice: Color::Rgb(243, 164, 121),
        metrics: [
            Color::Rgb(232, 188, 110),
            Color::Rgb(185, 169, 248),
            Color::Rgb(111, 204, 221),
            Color::Rgb(128, 211, 172),
        ],
        clarification: [
            Color::Rgb(128, 211, 172),
            Color::Rgb(232, 188, 110),
            Color::Rgb(185, 169, 248),
            Color::Rgb(239, 148, 184),
        ],
    };

    pub fn flat_actions(self) -> Self {
        Self {
            selected: None,
            ..self
        }
    }

    pub fn cards(self, theme: &Theme) -> Self {
        let surface = rgba_color(blend(theme.background, theme.text, CARD_SURFACE_BLEND));
        let card_ink = |color| blend_color(self.text, color, CARD_INK_BLEND);
        Self {
            surface,
            panel_heading: surface,
            caption: card_ink(self.caption),
            track: card_ink(self.track),
            metrics: self.metrics.map(card_ink),
            clarification: self.clarification.map(card_ink),
            ..self.flat_actions()
        }
    }

    pub fn for_theme(theme: &Theme) -> Self {
        let (r, g, b, a) = theme.background.to_ints();
        let light = if a == 0 {
            let (r, g, b, _) = theme.text.to_ints();
            luminance(r, g, b) < CONTRAST_LUMINANCE_PIVOT
        } else {
            luminance(r, g, b) > CONTRAST_LUMINANCE_PIVOT
        };
        if light {
            Self {
                text: Color::Rgb(31, 45, 54),
                caption: Color::Rgb(76, 92, 103),
                panel_heading: Color::Rgb(217, 231, 238),
                track: Color::Rgb(106, 128, 143),
                selected: Some(Color::Rgb(210, 230, 238)),
                selected_text: Color::Rgb(22, 50, 64),
                surface: Color::Rgb(242, 247, 249),
                notice: Color::Rgb(139, 63, 29),
                metrics: [
                    Color::Rgb(126, 83, 17),
                    Color::Rgb(83, 58, 151),
                    Color::Rgb(18, 105, 123),
                    Color::Rgb(22, 108, 75),
                ],
                clarification: [
                    Color::Rgb(22, 108, 75),
                    Color::Rgb(132, 84, 14),
                    Color::Rgb(83, 58, 151),
                    Color::Rgb(150, 57, 88),
                ],
            }
        } else {
            Self::DARK
        }
    }
}
