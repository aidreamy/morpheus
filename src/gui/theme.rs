use gpui::{App, Global, Hsla, rgb, rgba};
use morpheus::{
    harness::Mode,
    theme::{MORPHEUS_ISSUE_FLAG, contrast_ratio as contrast, contrasting_ink as opposite_ink},
};
use morpheus_tui::core::lib::rgba::RGBA;

/// Blend amounts for the quiet border colors. The panel border derives
/// from the surface and the menu border from the menu, both by blending
/// toward the theme's muted ink; the prompt borders are soft tints over
/// the muted ink. The amounts stay subtle: these are separations from
/// the background, not loud brand colors.
const BORDER_BLEND: f32 = 0.20;
const MENU_BORDER_BLEND: f32 = 0.25;
const PROMPT_BORDER_BLEND: f32 = 0.20;
const PROMPT_FOCUSED_BORDER_BLEND: f32 = 0.35;
const MODE_BADGE_BACKGROUND: f32 = 0.16;

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Theme {
    pub(crate) canvas: Hsla,
    pub(crate) panel: Hsla,
    pub(crate) surface: Hsla,
    pub(crate) menu: Hsla,
    pub(crate) border: Hsla,
    pub(crate) menu_border: Hsla,
    pub(crate) focus: Hsla,
    pub(crate) hover: Hsla,
    pub(crate) selected: Hsla,
    pub(crate) selection: Hsla,
    pub(crate) text: Hsla,
    pub(crate) muted: Hsla,
    pub(crate) action: Hsla,
    pub(crate) action_hover: Hsla,
    pub(crate) action_text: Hsla,
    pub(crate) info: Hsla,
    pub(crate) success: Hsla,
    pub(crate) warning: Hsla,
    pub(crate) error: Hsla,
    pub(crate) error_surface: Hsla,
    pub(crate) issue_flag: Hsla,
    pub(crate) scrim: Hsla,
    pub(crate) prompt: PromptColors,
    pub(crate) markdown: MarkdownColors,
    pub(crate) syntax: SyntaxColors,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct PromptColors {
    pub(crate) fill: Hsla,
    border: Hsla,
    focused_border: Hsla,
}

impl PromptColors {
    pub(crate) fn border(self, focused: bool) -> Hsla {
        if focused {
            self.focused_border
        } else {
            self.border
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct MarkdownColors {
    pub(crate) heading: Hsla,
    pub(crate) link: Hsla,
    pub(crate) quote: Hsla,
    pub(crate) rule: Hsla,
    pub(crate) code: Hsla,
    pub(crate) code_block: Hsla,
    pub(crate) table_border: Hsla,
    pub(crate) table_header: Hsla,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct SyntaxColors {
    pub(crate) comment: Hsla,
    pub(crate) keyword: Hsla,
    pub(crate) function: Hsla,
    pub(crate) string: Hsla,
    pub(crate) number: Hsla,
    pub(crate) data_type: Hsla,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct ModeBadge {
    pub(crate) background: Hsla,
    pub(crate) text: Hsla,
}

pub(crate) fn mode_accent(mode: Mode, theme: &Theme) -> Hsla {
    if mode == Mode::Yolo && *theme == morpheus() {
        return rgb(0x19100d).into();
    }
    let color = match mode {
        Mode::Build => 0x9698ae,
        Mode::Ask => 0x5fd4cb,
        Mode::Yolo => 0xd4a742,
        Mode::Manager => 0x9999b4,
        Mode::Command => 0x5cb87a,
    };
    let preferred = RGBA::from_ints((color >> 16) as u8, (color >> 8) as u8, color as u8, 255);
    let background = composite(rgba_of(theme.prompt.fill), rgba_of(theme.canvas));
    hsla_of(readable_accent(
        preferred,
        rgba_of(theme.text),
        &[background],
    ))
}

pub(crate) fn mode_badge(mode: Mode, theme: &Theme) -> ModeBadge {
    let accent = mode_accent(mode, theme);
    let background = if mode == Mode::Yolo && *theme == morpheus() {
        rgb(0x19100d).into()
    } else {
        accent.opacity(MODE_BADGE_BACKGROUND)
    };
    let prompt = composite(rgba_of(theme.prompt.fill), rgba_of(theme.canvas));
    let backgrounds = [theme.prompt.fill, theme.surface, theme.hover, theme.selected]
        .map(|surface| composite(rgba_of(background), composite(rgba_of(surface), prompt)));
    ModeBadge {
        background,
        text: hsla_of(readable_ink(rgba_of(theme.text), &backgrounds)),
    }
}

impl Global for Theme {}

pub(crate) fn current(cx: &App) -> &Theme {
    cx.global::<Theme>()
}

/// The desktop Morpheus palette pairs black surfaces with neutral controls.
pub(crate) fn morpheus() -> Theme {
    let canvas = gray(0x00);
    let panel = gray(0x00);
    let surface = gray(0x08);
    let menu = gray(0x0e);
    let muted = gray(0xa3);
    let text = gray(0xe7);
    let border = surface.blend(muted.opacity(BORDER_BLEND));

    Theme {
        canvas,
        panel,
        surface,
        menu,
        border,
        menu_border: menu.blend(muted.opacity(MENU_BORDER_BLEND)),
        focus: border.blend(muted.opacity(0.10)),
        hover: menu.blend(muted.opacity(0.08)),
        selected: menu.blend(muted.opacity(0.15)),
        selection: surface.blend(muted.opacity(0.28)),
        text,
        muted,
        action: gray(0x23),
        action_hover: gray(0x32),
        action_text: text,
        info: rgb(0x5fd4cb).into(),
        success: rgb(0x5cb87a).into(),
        warning: rgb(0xd4a742).into(),
        error: rgb(0xe06c75).into(),
        error_surface: rgb(0x1a0a0a).into(),
        issue_flag: hsla_of(MORPHEUS_ISSUE_FLAG),
        scrim: rgba(0x00000066).into(),
        prompt: PromptColors {
            fill: canvas.opacity(0.90),
            border: muted.opacity(PROMPT_BORDER_BLEND),
            focused_border: muted.opacity(PROMPT_FOCUSED_BORDER_BLEND),
        },
        markdown: MarkdownColors {
            heading: gray(0xe0),
            link: gray(0xd0),
            quote: gray(0xaa),
            rule: gray(0x1c),
            code: gray(0xc8),
            code_block: gray(0xd8),
            table_border: gray(0x22),
            table_header: gray(0xde),
        },
        syntax: SyntaxColors {
            comment: gray(0x90),
            keyword: gray(0xe0),
            function: gray(0xc6),
            string: gray(0xb3),
            number: gray(0xce),
            data_type: gray(0xbf),
        },
    }
}

fn gray(level: u8) -> Hsla {
    rgb(u32::from(level) * 0x010101).into()
}

/// Adapt the shared terminal palette to desktop surfaces and controls.
pub(crate) fn named(name: &str) -> Option<Theme> {
    if name == "morpheus" || name.is_empty() {
        return Some(morpheus());
    }
    let registry = morpheus::theme::ThemeRegistry::new();
    let source = registry.get(name)?;
    let color = hsla_of;
    // Terminal transparency means "use the terminal background". Desktop
    // windows have no such backdrop, so composite transparent palette layers
    // over the desktop's black canvas before deriving controls.
    let canvas_rgba = composite(source.background, RGBA::from_ints(0, 0, 0, 255));
    let panel_rgba = composite(source.background_panel, canvas_rgba);
    let surface_rgba = composite(source.background_element, panel_rgba);
    let menu_rgba = composite(source.background_menu, canvas_rgba);
    let backgrounds = [canvas_rgba, panel_rgba, surface_rgba, menu_rgba];
    let text_rgba = readable_ink(source.text, &backgrounds);
    let selected_rgba = tint_with_contrast(menu_rgba, text_rgba, 0.12);
    let hover_rgba = tint_with_contrast(surface_rgba, text_rgba, 0.06);
    let mut muted_backgrounds = backgrounds.to_vec();
    muted_backgrounds.extend([selected_rgba, hover_rgba]);
    let muted_rgba = (55..=100)
        .map(|step| morpheus::theme::blend(menu_rgba, text_rgba, step as f32 / 100.))
        .find(|color| {
            muted_backgrounds
                .iter()
                .all(|bg| contrast(*color, *bg) >= 4.5)
        })
        .unwrap_or(text_rgba);
    // Syntax and Markdown appear on both the chat canvas and code surfaces.
    // Keep each palette's hue whenever possible, lifting only low-contrast
    // colors toward the palette's readable foreground.
    let content_backgrounds = [canvas_rgba, surface_rgba, hover_rgba];
    let accent = |value| color(readable_accent(value, text_rgba, &content_backgrounds));
    let error_surface_rgba = composite(source.diff_removed_bg, canvas_rgba);
    let error_backgrounds = [
        canvas_rgba,
        panel_rgba,
        surface_rgba,
        menu_rgba,
        hover_rgba,
        selected_rgba,
        error_surface_rgba,
    ];
    let error_rgba = readable_accent(source.error, text_rgba, &error_backgrounds);
    let action_rgba = composite(source.primary, canvas_rgba);
    let action_ink = readable_ink(text_rgba, &[action_rgba]);
    // Move the hover color away from its foreground so the same icon remains legible.
    let action_hover_rgba = morpheus::theme::blend(action_rgba, opposite_ink(action_ink), 0.12);
    let canvas = color(canvas_rgba);
    let surface = color(surface_rgba);
    let menu = color(menu_rgba);
    let text = color(text_rgba);
    let muted = color(muted_rgba);
    // Borders derive from the component backgrounds (the surface for
    // the panel border, the menu for the menu border) instead of
    // reusing the terminal palette's loud border colors; the prompt
    // borders are soft tints over the muted ink.
    let border_rgba = morpheus::theme::blend(surface_rgba, muted_rgba, BORDER_BLEND);
    let menu_border_rgba = morpheus::theme::blend(menu_rgba, muted_rgba, MENU_BORDER_BLEND);
    Some(Theme {
        canvas,
        panel: color(panel_rgba),
        surface,
        menu,
        border: hsla_of(border_rgba),
        menu_border: hsla_of(menu_border_rgba),
        focus: color(selected_rgba),
        hover: color(hover_rgba),
        selected: color(selected_rgba),
        selection: color(tint_with_contrast(surface_rgba, text_rgba, 0.18)),
        text,
        muted,
        action: color(action_rgba),
        action_hover: color(action_hover_rgba),
        action_text: color(action_ink),
        info: accent(source.info),
        success: accent(source.success),
        warning: accent(source.warning),
        error: color(error_rgba),
        error_surface: color(error_surface_rgba),
        issue_flag: color(source.issue_flag),
        scrim: rgba(0x00000066).into(),
        prompt: PromptColors {
            fill: canvas,
            border: muted.opacity(PROMPT_BORDER_BLEND),
            focused_border: muted.opacity(PROMPT_FOCUSED_BORDER_BLEND),
        },
        markdown: MarkdownColors {
            heading: accent(source.markdown_heading),
            link: accent(source.markdown_link),
            quote: accent(source.markdown_block_quote),
            rule: color(source.markdown_horizontal_rule),
            code: accent(source.markdown_code),
            code_block: accent(source.markdown_code_block),
            table_border: color(source.markdown_table_border),
            table_header: accent(source.markdown_table_header),
        },
        syntax: SyntaxColors {
            comment: accent(source.syntax_comment),
            keyword: accent(source.syntax_keyword),
            function: accent(source.syntax_function),
            string: accent(source.syntax_string),
            number: accent(source.syntax_number),
            data_type: accent(source.syntax_type),
        },
    })
}

fn hsla_of(value: RGBA) -> Hsla {
    let (r, g, b, a) = value.to_ints();
    rgba((u32::from(r) << 24) | (u32::from(g) << 16) | (u32::from(b) << 8) | u32::from(a)).into()
}

fn rgba_of(value: Hsla) -> RGBA {
    let value: gpui::Rgba = value.into();
    RGBA::from_ints(
        (value.r * 255.).round() as u8,
        (value.g * 255.).round() as u8,
        (value.b * 255.).round() as u8,
        (value.a * 255.).round() as u8,
    )
}

/// Composite a terminal palette layer onto an opaque desktop background.
fn composite(foreground: RGBA, background: RGBA) -> RGBA {
    let (r, g, b, a) = foreground.to_ints();
    let (br, bg, bb, _) = background.to_ints();
    let mix = |fg: u8, bg: u8| {
        ((u32::from(fg) * u32::from(a) + u32::from(bg) * (255 - u32::from(a)) + 127) / 255) as u8
    };
    RGBA::from_ints(mix(r, br), mix(g, bg), mix(b, bb), 255)
}

/// Keep arbitrary image pixels quiet enough for the chat's foreground colors.
pub(crate) fn wallpaper_opacity(theme: &Theme) -> f32 {
    let canvas = rgba_of(theme.canvas);
    let inks = [(rgba_of(theme.text), 4.5), (rgba_of(theme.muted), 3.)];
    (0_u16..=20)
        .rev()
        .find(|&alpha| {
            [0, 255].iter().all(|&edge| {
                let background = composite(
                    RGBA::from_ints(edge, edge, edge, (alpha * 255 / 100) as u8),
                    canvas,
                );
                inks.iter()
                    .all(|&(ink, minimum)| contrast(ink, background) >= minimum)
            })
        })
        .unwrap_or(0) as f32
        / 100.
}

fn readable_ink(preferred: RGBA, backgrounds: &[RGBA]) -> RGBA {
    if backgrounds.iter().all(|bg| contrast(preferred, *bg) >= 4.5) {
        return preferred;
    }
    let black = RGBA::from_ints(0, 0, 0, 255);
    let white = RGBA::from_ints(255, 255, 255, 255);
    let minimum = |ink| {
        backgrounds
            .iter()
            .map(|bg| contrast(ink, *bg))
            .fold(f64::INFINITY, f64::min)
    };
    if minimum(black) > minimum(white) {
        black
    } else {
        white
    }
}

/// Preserve the palette color unless it needs a lift to remain legible.
fn readable_accent(preferred: RGBA, fallback: RGBA, backgrounds: &[RGBA]) -> RGBA {
    let preferred = composite(preferred, backgrounds[0]);
    let readable = |candidate| backgrounds.iter().all(|bg| contrast(candidate, *bg) >= 4.5);
    if readable(preferred) {
        return preferred;
    }
    if !readable(fallback) {
        return fallback;
    }
    // Find the smallest lift toward the foreground without walking every
    // possible color step for each visible explorer row.
    let (mut low, mut high) = (0., 1.);
    for _ in 0..10 {
        let middle = (low + high) / 2.;
        if readable(morpheus::theme::blend(preferred, fallback, middle)) {
            high = middle;
        } else {
            low = middle;
        }
    }
    let candidate = morpheus::theme::blend(preferred, fallback, high);
    if readable(candidate) {
        candidate
    } else {
        fallback
    }
}

/// Adjust semantic colors for the desktop's normal, hovered and focused surfaces.
pub(crate) fn semantic_color(preferred: Hsla, theme: &Theme) -> Hsla {
    let backgrounds = [
        theme.canvas,
        theme.panel,
        theme.surface,
        theme.menu,
        theme.hover,
        theme.selected,
    ]
    .map(rgba_of);
    hsla_of(readable_accent(
        rgba_of(preferred),
        rgba_of(theme.text),
        &backgrounds,
    ))
}

#[cfg(test)]
pub(crate) fn contrast_hsla(ink: Hsla, background: Hsla) -> f64 {
    contrast(rgba_of(ink), rgba_of(background))
}

pub(crate) fn contrast_text(background: Hsla) -> Hsla {
    hsla_of(opposite_ink(rgba_of(background)))
}

fn tint_with_contrast(background: RGBA, text: RGBA, amount: f32) -> RGBA {
    (0..=100)
        .rev()
        .map(|step| morpheus::theme::blend(background, text, amount * step as f32 / 100.))
        .find(|color| contrast(text, *color) >= 4.5)
        .unwrap_or(background)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_issue_flags_use_the_shared_palette_and_readable_ink() {
        for def in morpheus::theme::ThemeRegistry::new().themes {
            let theme = named(def.name).unwrap();
            assert_eq!(
                theme.issue_flag,
                hsla_of(def.theme.issue_flag),
                "{}",
                def.name
            );
            assert!(contrast_hsla(contrast_text(theme.issue_flag), theme.issue_flag) >= 4.49);
        }
    }

    #[test]
    fn mode_badges_are_readable_in_each_theme() {
        for name in morpheus::theme::ThemeRegistry::new().names() {
            let theme = named(name).unwrap();
            let background = composite(rgba_of(theme.prompt.fill), rgba_of(theme.canvas));
            for mode in [
                Mode::Build,
                Mode::Ask,
                Mode::Yolo,
                Mode::Manager,
                Mode::Command,
            ] {
                let badge = mode_badge(mode, &theme);
                let badge_background = composite(rgba_of(badge.background), background);
                assert!(
                    contrast(rgba_of(badge.text), badge_background) >= 4.49,
                    "{name}: {mode:?} badge text on {badge_background:?}"
                );
            }
        }
    }

    #[test]
    fn desktop_palettes_keep_text_readable_on_surfaces_and_selection() {
        for name in morpheus::theme::ThemeRegistry::new().names() {
            let theme = named(name).unwrap();
            let text = rgba_of(theme.text);
            let muted = rgba_of(theme.muted);
            for bg in [
                theme.canvas,
                theme.panel,
                theme.surface,
                theme.menu,
                theme.selected,
                theme.hover,
            ] {
                let bg = rgba_of(bg);
                assert_eq!(
                    bg.to_ints().3,
                    255,
                    "{name} has a transparent desktop surface"
                );
                assert!(contrast(text, bg) >= 4.49, "{name}: text on {bg:?}");
                assert!(contrast(muted, bg) >= 4.49, "{name}: muted text on {bg:?}");
            }
            assert!(
                contrast(text, rgba_of(theme.selection)) >= 4.49,
                "{name}: selected text"
            );
            for bg in [theme.action, theme.action_hover] {
                assert!(
                    contrast(rgba_of(theme.action_text), rgba_of(bg)) >= 4.49,
                    "{name}: action icon"
                );
            }
        }
    }

    #[test]
    fn markdown_and_syntax_stay_readable_for_every_theme() {
        for name in morpheus::theme::ThemeRegistry::new().names() {
            let theme = named(name).unwrap();
            for ink in [
                theme.markdown.heading,
                theme.markdown.link,
                theme.markdown.quote,
                theme.markdown.code,
                theme.markdown.code_block,
                theme.markdown.table_header,
                theme.syntax.comment,
                theme.syntax.keyword,
                theme.syntax.function,
                theme.syntax.string,
                theme.syntax.number,
                theme.syntax.data_type,
            ] {
                for bg in [theme.canvas, theme.surface, theme.hover] {
                    assert!(
                        contrast(rgba_of(ink), rgba_of(bg)) >= 4.49,
                        "{name}: content color {:?} on {:?}",
                        rgba_of(ink),
                        rgba_of(bg)
                    );
                }
            }
        }
    }

    #[test]
    fn errors_remain_readable_on_chat_cards_and_controls() {
        for name in morpheus::theme::ThemeRegistry::new().names() {
            let theme = named(name).unwrap();
            for bg in [
                theme.canvas,
                theme.panel,
                theme.surface,
                theme.menu,
                theme.hover,
                theme.selected,
                theme.error_surface,
            ] {
                assert!(
                    contrast(rgba_of(theme.error), rgba_of(bg)) >= 4.49,
                    "{name}: error text on {:?}",
                    rgba_of(bg)
                );
            }
        }
    }

    #[test]
    fn readable_accents_keep_hues_that_already_have_contrast() {
        let black = RGBA::from_ints(0, 0, 0, 255);
        let white = RGBA::from_ints(255, 255, 255, 255);
        let blue = RGBA::from_ints(100, 190, 255, 255);
        assert_eq!(readable_accent(blue, white, &[black]), blue);
    }

    #[test]
    fn every_shared_theme_has_a_desktop_palette() {
        for name in morpheus::theme::ThemeRegistry::new().names() {
            assert!(named(name).is_some(), "missing desktop theme: {name}");
        }
        assert!(named("nonexistent").is_none());
    }
}
