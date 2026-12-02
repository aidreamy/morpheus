use gpui::{App, Global, Hsla, rgb, rgba};
use morpheus::harness::Mode;

#[derive(Clone, Copy)]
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
    pub(crate) error: Hsla,
    pub(crate) error_surface: Hsla,
    pub(crate) scrim: Hsla,
    pub(crate) prompt: PromptColors,
    pub(crate) markdown: MarkdownColors,
    pub(crate) syntax: SyntaxColors,
}

#[derive(Clone, Copy)]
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

#[derive(Clone, Copy)]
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

#[derive(Clone, Copy)]
pub(crate) struct SyntaxColors {
    pub(crate) comment: Hsla,
    pub(crate) keyword: Hsla,
    pub(crate) function: Hsla,
    pub(crate) string: Hsla,
    pub(crate) number: Hsla,
    pub(crate) data_type: Hsla,
}

pub(crate) fn mode_label(mode: Mode) -> Hsla {
    rgb(match mode {
        Mode::Build => 0x9698ae,
        Mode::Ask => 0x5fd4cb,
        Mode::Yolo => 0xd4a742,
        Mode::Manager => 0x9999b4,
        Mode::Command => 0x5cb87a,
    })
    .into()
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
    let border = surface.blend(muted.opacity(0.085));

    Theme {
        canvas,
        panel,
        surface,
        menu,
        border,
        menu_border: menu.blend(muted.opacity(0.14)),
        focus: border.blend(muted.opacity(0.10)),
        hover: menu.blend(muted.opacity(0.08)),
        selected: menu.blend(muted.opacity(0.15)),
        selection: surface.blend(muted.opacity(0.28)),
        text,
        muted,
        action: gray(0x23),
        action_hover: gray(0x32),
        action_text: text,
        error: gray(0xd0),
        error_surface: gray(0x14),
        scrim: rgba(0x00000066).into(),
        prompt: PromptColors {
            fill: canvas.opacity(0.90),
            border: muted.opacity(0.075),
            focused_border: muted.opacity(0.15),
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
    let color = |value: morpheus_tui::core::lib::rgba::RGBA| -> Hsla {
        let (r, g, b, a) = value.to_ints();
        rgba((u32::from(r) << 24) | (u32::from(g) << 16) | (u32::from(b) << 8) | u32::from(a))
            .into()
    };
    let canvas = color(source.background);
    let surface = color(source.background_element);
    let menu = color(source.background_menu);
    let text = color(source.text);
    let muted = color(source.text_muted);
    Some(Theme {
        canvas,
        panel: color(source.background_panel),
        surface,
        menu,
        border: color(source.border),
        menu_border: color(source.border),
        focus: color(source.border_active),
        hover: color(source.border_subtle),
        selected: color(source.border_active),
        selection: color(source.border_active),
        text,
        muted,
        action: color(source.primary),
        action_hover: color(source.secondary),
        action_text: color(morpheus::theme::contrast_fg(source.primary)),
        error: color(source.error),
        error_surface: color(source.diff_removed_bg),
        scrim: rgba(0x00000066).into(),
        prompt: PromptColors {
            fill: canvas,
            border: color(source.border),
            focused_border: color(source.border_active),
        },
        markdown: MarkdownColors {
            heading: color(source.markdown_heading),
            link: color(source.markdown_link),
            quote: color(source.markdown_block_quote),
            rule: color(source.markdown_horizontal_rule),
            code: color(source.markdown_code),
            code_block: color(source.markdown_code_block),
            table_border: color(source.markdown_table_border),
            table_header: color(source.markdown_table_header),
        },
        syntax: SyntaxColors {
            comment: color(source.syntax_comment),
            keyword: color(source.syntax_keyword),
            function: color(source.syntax_function),
            string: color(source.syntax_string),
            number: color(source.syntax_number),
            data_type: color(source.syntax_type),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shared_theme_has_a_desktop_palette() {
        for name in morpheus::theme::ThemeRegistry::new().names() {
            assert!(named(name).is_some(), "missing desktop theme: {name}");
        }
        assert!(named("nonexistent").is_none());
    }
}
