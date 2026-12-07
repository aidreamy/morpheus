use ratatui::style::Color;

use crate::theme::{CONTRAST_LUMINANCE_PIVOT, Theme, luminance};

/// Dashboard colors follow the terminal's light/dark theme while keeping
/// the chart series, tracks and navigation roles specific to this screen.
#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub text: Color,
    pub caption: Color,
    pub panel: Color,
    pub panel_heading: Color,
    pub button: Color,
    pub track: Color,
    pub selected: Color,
    pub selected_text: Color,
    pub overlay: Color,
    pub notice: Color,
    pub metrics: [Color; 4],
    pub clarification: [Color; 4],
}

impl Palette {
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
                panel: Color::Rgb(232, 241, 245),
                panel_heading: Color::Rgb(217, 231, 238),
                button: Color::Rgb(213, 229, 237),
                track: Color::Rgb(106, 128, 143),
                selected: Color::Rgb(210, 230, 238),
                selected_text: Color::Rgb(22, 50, 64),
                overlay: Color::Rgb(242, 247, 249),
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
            Self {
                text: Color::Rgb(225, 234, 237),
                caption: Color::Rgb(164, 181, 191),
                panel: Color::Rgb(17, 25, 31),
                panel_heading: Color::Rgb(27, 39, 48),
                button: Color::Rgb(30, 46, 57),
                track: Color::Rgb(113, 139, 152),
                selected: Color::Rgb(40, 63, 78),
                selected_text: Color::Rgb(238, 247, 251),
                overlay: Color::Rgb(25, 33, 40),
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
            }
        }
    }
}
