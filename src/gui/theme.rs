use gpui::{App, Global, Hsla, rgb, rgba};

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
    pub(crate) sprite: SpriteColors,
}

#[derive(Clone, Copy)]
pub(crate) struct PromptColors {
    pub(crate) fill: Hsla,
    border: Hsla,
    focused_border: Hsla,
    composer_border_opacity: f32,
    focused_composer_border_opacity: f32,
}

impl PromptColors {
    pub(crate) fn border(self, focused: bool) -> Hsla {
        if focused {
            self.focused_border
        } else {
            self.border
        }
    }

    pub(crate) fn composer_border(self, avatar_color: Hsla, focused: bool) -> Hsla {
        avatar_color.opacity(if focused {
            self.focused_composer_border_opacity
        } else {
            self.composer_border_opacity
        })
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

#[derive(Clone, Copy)]
pub(crate) struct SpriteColors {
    pub(crate) build: [Hsla; 5],
    pub(crate) ask: [Hsla; 5],
    pub(crate) yolo: [Hsla; 5],
    pub(crate) command: [Hsla; 5],
    pub(crate) manager: [Hsla; 5],
    pub(crate) reviewer: [Hsla; 5],
    pub(crate) outline: Hsla,
    pub(crate) shadow_edge: Hsla,
    pub(crate) shadow_center: Hsla,
}

impl Global for Theme {}

pub(crate) fn current(cx: &App) -> &Theme {
    cx.global::<Theme>()
}

/// The desktop Morpheus palette pairs black surfaces with mode-colored sprites.
pub(crate) fn morpheus() -> Theme {
    let canvas = gray(0x00);
    let panel = gray(0x00);
    let surface = gray(0x08);
    let menu = gray(0x0e);
    let muted = gray(0xa3);
    let text = gray(0xe7);
    let border = surface.blend(muted.opacity(0.085));
    let sprite_ink = gray(0x20);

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
            composer_border_opacity: 0.24,
            focused_composer_border_opacity: 0.42,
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
        sprite: SpriteColors {
            build: sprite_shades(0x474955, sprite_ink, text),
            ask: sprite_shades(0x5fd4cb, sprite_ink, text),
            yolo: sprite_shades(0xd4a742, sprite_ink, text),
            command: sprite_shades(0x5cb87a, sprite_ink, text),
            manager: sprite_shades(0x9999b4, sprite_ink, text),
            reviewer: [sprite_ink, gray(0x52), gray(0x82), gray(0xb0), gray(0xe0)],
            outline: gray(0x0e),
            shadow_edge: rgba(0x00000032).into(),
            shadow_center: rgba(0x00000046).into(),
        },
    }
}

fn sprite_shades(mode: u32, ink: Hsla, light: Hsla) -> [Hsla; 5] {
    let mode: Hsla = rgb(mode).into();
    [
        ink,
        ink.blend(mode.opacity(0.52)),
        ink.blend(mode.opacity(0.78)),
        mode,
        mode.blend(light.opacity(0.42)),
    ]
}

fn gray(level: u8) -> Hsla {
    rgb(u32::from(level) * 0x010101).into()
}
