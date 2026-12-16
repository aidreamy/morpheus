use morpheus_tui::core::lib::rgba::RGBA;
use ratatui::style::Color;

use crate::theme::{Theme, blend, contrast_ratio, contrasting_ink, rgba_color};

const CARD_SURFACE_BLEND: f32 = 0.10;

#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub text: Color,
    pub caption: Color,
    pub track: Color,
    pub selected: Option<Color>,
    pub selected_text: Color,
    pub surface: Color,
    pub notice: Color,
    pub help_bg: Color,
    pub help_fg: Color,
    pub metrics: [Color; 4],
    pub clarification: [Color; 4],
}

impl Palette {
    pub fn flat_actions(self) -> Self {
        Self {
            selected: None,
            selected_text: self.text,
            ..self
        }
    }

    pub fn cards(self, theme: &Theme) -> Self {
        Self::on(
            theme,
            blend(theme.background, theme.text, CARD_SURFACE_BLEND),
        )
        .flat_actions()
    }

    pub fn for_theme(theme: &Theme) -> Self {
        Self::on(theme, theme.background_panel)
    }

    fn on(theme: &Theme, background: RGBA) -> Self {
        let text = readable(theme.text, background, 4.5);
        let ink = |color| readable(color, background, 4.5);
        let help = theme.warning;
        Self {
            text,
            caption: ink(theme.text_muted),
            track: readable(theme.border, background, 3.0),
            selected: Some(rgba_color(theme.primary)),
            selected_text: rgba_color(contrasting_ink(theme.primary)),
            surface: rgba_color(background),
            notice: ink(theme.warning),
            help_bg: rgba_color(help),
            help_fg: rgba_color(contrasting_ink(help)),
            metrics: [theme.warning, theme.secondary, theme.info, theme.success].map(ink),
            clarification: [theme.success, theme.warning, theme.secondary, theme.error].map(ink),
        }
    }
}

fn readable(color: RGBA, background: RGBA, minimum: f64) -> Color {
    let ink = contrasting_ink(background);
    rgba_color(
        (0..10)
            .map(|step| blend(color, ink, step as f32 / 10.0))
            .find(|color| contrast_ratio(*color, background) >= minimum)
            .unwrap_or(ink),
    )
}
