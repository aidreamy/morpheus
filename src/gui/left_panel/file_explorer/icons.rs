use gpui::{Hsla, PathBuilder, Pixels, Point, Styled, canvas, point, prelude::*, px, rgb};

use crate::theme::{self, Theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Glyph {
    Folder,
    OpenFolder,
    Document,
    Book,
    Checklist,
    Markdown,
    Rust,
    Manifest,
    Lock,
    Git,
    Terminal,
    Config,
    Code,
    Image,
}

impl Glyph {
    pub(super) fn file(name: &str) -> Self {
        let name = name.to_ascii_lowercase();
        match name.as_str() {
            "cargo.toml" | "package.json" | "pyproject.toml" | "go.mod" | "gemfile" => {
                return Self::Manifest;
            }
            ".git" | ".gitignore" | ".gitattributes" | ".gitmodules" => return Self::Git,
            "dockerfile" | "makefile" | ".env" | ".env.example" => return Self::Config,
            "go.sum" | "package-lock.json" | "pnpm-lock.yaml" | "npm-shrinkwrap.json" => {
                return Self::Lock;
            }
            _ => {}
        }
        let extension = name.rsplit_once('.').map(|(_, extension)| extension);
        if matches!(
            extension,
            None | Some("md" | "mdx" | "rst" | "adoc" | "txt")
        ) {
            let stem = name.split('.').next().unwrap_or_default();
            match stem {
                "readme" | "license" | "licence" | "copying" | "notice" | "changelog"
                | "contributing" => return Self::Book,
                "todo" | "tasks" | "issues" | "roadmap" => return Self::Checklist,
                _ => {}
            }
        }

        match extension {
            Some("md" | "mdx" | "rst" | "adoc") => Self::Markdown,
            Some("rs") => Self::Rust,
            Some("lock") => Self::Lock,
            Some("sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd") => Self::Terminal,
            Some("toml" | "json" | "jsonc" | "yaml" | "yml" | "ini" | "conf" | "xml") => {
                Self::Config
            }
            Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "ico") => Self::Image,
            Some(
                "js" | "jsx" | "ts" | "tsx" | "py" | "go" | "c" | "h" | "cpp" | "java" | "kt"
                | "rb" | "lua" | "html" | "css" | "sql",
            ) => Self::Code,
            _ => Self::Document,
        }
    }

    fn color(self, theme: Theme) -> Hsla {
        let color = match self {
            Self::Folder => rgb(0xa5a9bc).into(),
            Self::OpenFolder => rgb(0xbbbed1).into(),
            Self::Book | Self::Markdown => rgb(0x91b4d9).into(),
            Self::Checklist => rgb(0xd2af76).into(),
            Self::Rust | Self::Git => rgb(0xd99376).into(),
            Self::Manifest => rgb(0xc1a5d6).into(),
            Self::Terminal => rgb(0x8cbd9e).into(),
            Self::Code => rgb(0x90bbc0).into(),
            Self::Image => rgb(0xc4a5cf).into(),
            Self::Config | Self::Document | Self::Lock => theme.muted,
        };
        theme::semantic_color(color, &theme)
    }

    pub(super) fn render(self, theme: Theme) -> impl IntoElement {
        let color = self.color(theme);
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let origin = bounds.origin;
                let mut path = PathBuilder::stroke(px(1.15));
                let mut line = |points: &[(f32, f32)]| trace(&mut path, origin, points);
                match self {
                    Self::Folder | Self::OpenFolder => {
                        line(&[
                            (2., 6.),
                            (2., 4.),
                            (6.2, 4.),
                            (8., 6.),
                            (13.5, 6.),
                            (13.5, 8.),
                        ]);
                        if self == Self::OpenFolder {
                            line(&[
                                (2., 6.),
                                (2., 13.),
                                (12.5, 13.),
                                (15., 8.),
                                (4.5, 8.),
                                (2., 13.),
                            ]);
                        } else {
                            line(&[(2., 6.), (2., 13.), (13.5, 13.), (13.5, 6.)]);
                        }
                    }
                    Self::Book => {
                        line(&[
                            (8., 4.5),
                            (5.5, 3.5),
                            (2., 3.5),
                            (2., 12.),
                            (5.5, 12.),
                            (8., 13.),
                        ]);
                        line(&[
                            (8., 4.5),
                            (10.5, 3.5),
                            (14., 3.5),
                            (14., 12.),
                            (10.5, 12.),
                            (8., 13.),
                            (8., 4.5),
                        ]);
                    }
                    Self::Checklist => {
                        line(&[(13., 8.), (13., 13.5), (3., 13.5), (3., 3.5), (9., 3.5)]);
                        line(&[(6.2, 6.7), (8.4, 9.), (13.5, 4.)]);
                    }
                    Self::Markdown => {
                        line(&[(2., 11.), (2., 5.), (4.5, 8.), (7., 5.), (7., 11.)]);
                        line(&[(11.8, 5.), (11.8, 11.)]);
                        line(&[(9.5, 8.8), (11.8, 11.), (14., 8.8)]);
                    }
                    Self::Rust => {
                        line(&[
                            (3.5, 4.5),
                            (8., 2.),
                            (12.5, 4.5),
                            (12.5, 11.5),
                            (8., 14.),
                            (3.5, 11.5),
                            (3.5, 4.5),
                        ]);
                        line(&[
                            (6.6, 10.6),
                            (6.6, 5.6),
                            (9., 5.6),
                            (9.8, 6.4),
                            (9., 8.),
                            (6.6, 8.),
                        ]);
                        line(&[(8.4, 8.), (10., 10.6)]);
                    }
                    Self::Manifest => {
                        line(&[
                            (2.5, 5.2),
                            (8., 2.4),
                            (13.5, 5.2),
                            (13.5, 11.),
                            (8., 13.8),
                            (2.5, 11.),
                            (2.5, 5.2),
                        ]);
                        line(&[(2.5, 5.2), (8., 8.), (13.5, 5.2)]);
                        line(&[(8., 8.), (8., 13.8)]);
                        line(&[(5.2, 3.8), (10.7, 6.6)]);
                    }
                    Self::Lock => {
                        line(&[(4., 7.2), (12., 7.2), (12., 13.), (4., 13.), (4., 7.2)]);
                        line(&[
                            (5.7, 7.2),
                            (5.7, 4.7),
                            (7., 3.4),
                            (9., 3.4),
                            (10.3, 4.7),
                            (10.3, 7.2),
                        ]);
                        line(&[(8., 9.5), (8., 10.8)]);
                    }
                    Self::Git => {
                        line(&[(8., 2.), (14., 8.), (8., 14.), (2., 8.), (8., 2.)]);
                        line(&[(5.9, 4.2), (8., 6.4), (8., 11.5)]);
                        line(&[(8., 6.4), (11., 9.4)]);
                    }
                    Self::Terminal => {
                        line(&[(2., 3.8), (14., 3.8), (14., 12.6), (2., 12.6), (2., 3.8)]);
                        line(&[(4.6, 6.2), (6.6, 8.2), (4.6, 10.2)]);
                        line(&[(8.6, 10.2), (11.5, 10.2)]);
                    }
                    Self::Config => {
                        for (y, x) in [(4.5, 6.1), (8., 10.), (11.5, 6.8)] {
                            line(&[(2.5, y), (13.5, y)]);
                            line(&[(x, y - 1.3), (x, y + 1.3)]);
                        }
                    }
                    Self::Code => {
                        line(&[(5.4, 5.1), (2.1, 8.), (5.4, 10.9)]);
                        line(&[(10.6, 5.1), (13.9, 8.), (10.6, 10.9)]);
                        line(&[(9.3, 3.7), (6.7, 12.3)]);
                    }
                    Self::Image => {
                        line(&[
                            (2.5, 3.5),
                            (13.5, 3.5),
                            (13.5, 12.5),
                            (2.5, 12.5),
                            (2.5, 3.5),
                        ]);
                        line(&[
                            (2.5, 11.),
                            (6.5, 7.5),
                            (9.7, 10.2),
                            (11.4, 8.6),
                            (13.5, 10.4),
                        ]);
                        line(&[(9.9, 6.), (11.1, 6.)]);
                    }
                    Self::Document => {
                        line(&[
                            (3.7, 2.5),
                            (9.6, 2.5),
                            (12.6, 5.5),
                            (12.6, 13.5),
                            (3.7, 13.5),
                            (3.7, 2.5),
                        ]);
                        line(&[(9.5, 2.5), (9.5, 5.6), (12.6, 5.6)]);
                        line(&[(6.1, 8.4), (10.1, 8.4)]);
                        line(&[(6.1, 10.6), (9., 10.6)]);
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            },
        )
        .size(px(16.))
        .flex_shrink_0()
    }
}

pub(super) fn disclosure(expanded: bool, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let mut path = PathBuilder::stroke(px(1.15));
            let points = if expanded {
                [(3., 6.5), (6., 9.5), (9., 6.5)]
            } else {
                [(4.5, 5.), (7.5, 8.), (4.5, 11.)]
            };
            trace(&mut path, bounds.origin, &points);
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .w(px(12.))
    .h(px(16.))
    .flex_shrink_0()
}

fn trace(path: &mut PathBuilder, origin: Point<Pixels>, points: &[(f32, f32)]) {
    if let Some((&(x, y), rest)) = points.split_first() {
        path.move_to(origin + point(px(x), px(y)));
        for &(x, y) in rest {
            path.line_to(origin + point(px(x), px(y)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Glyph;

    #[test]
    fn glyph_colors_are_visible_in_every_theme() {
        for name in morpheus::theme::ThemeRegistry::new().names() {
            let theme = crate::theme::named(name).unwrap();
            for glyph in [
                Glyph::Folder,
                Glyph::OpenFolder,
                Glyph::Document,
                Glyph::Book,
                Glyph::Checklist,
                Glyph::Markdown,
                Glyph::Rust,
                Glyph::Manifest,
                Glyph::Lock,
                Glyph::Git,
                Glyph::Terminal,
                Glyph::Config,
                Glyph::Code,
                Glyph::Image,
            ] {
                for background in [theme.panel, theme.surface, theme.hover, theme.selected] {
                    assert!(
                        crate::theme::contrast_hsla(glyph.color(theme), background) >= 4.49,
                        "{name}: {glyph:?} on {background:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn conventional_names_take_precedence_over_extensions() {
        for (name, glyph) in [
            ("README.en.md", Glyph::Book),
            ("TODO.md", Glyph::Checklist),
            ("todo.rs", Glyph::Rust),
            ("CHANGELOG.md", Glyph::Book),
            ("Cargo.toml", Glyph::Manifest),
            ("Cargo.lock", Glyph::Lock),
            (".gitignore", Glyph::Git),
            ("download.ps1", Glyph::Terminal),
            ("main.RS", Glyph::Rust),
            ("notes.md", Glyph::Markdown),
            ("unknown", Glyph::Document),
        ] {
            assert_eq!(Glyph::file(name), glyph, "{name}");
        }
    }
}
