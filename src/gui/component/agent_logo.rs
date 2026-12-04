use gpui::{Context, Div, Hsla, Stateful, Window, div, prelude::*, px, rgb, svg};
use morpheus_agents::palette::palette_for;

use crate::theme::{self, Theme};

pub(crate) fn display(theme: &Theme, name: &str, size: gpui::Pixels) -> Div {
    let Some(path) = logo_path(name) else {
        return div().child(name.to_owned());
    };

    div()
        .size(size)
        .flex()
        .items_center()
        .justify_center()
        .child(
            svg()
                .path(path)
                .size(size)
                .text_color(logo_color(theme, name)),
        )
}

fn logo_color(theme: &Theme, name: &str) -> Hsla {
    let Some(palette) = palette_for(name) else {
        return theme.text;
    };
    let brand = palette.primary;
    let preferred =
        rgb(u32::from(brand.r) << 16 | u32::from(brand.g) << 8 | u32::from(brand.b)).into();
    theme::semantic_color(preferred, theme)
}

pub(crate) fn with_tooltip(name: &str, element: Stateful<Div>) -> Stateful<Div> {
    if logo_path(name).is_some() {
        let label = name.to_owned();
        element.tooltip(move |_, cx| cx.new(|_| AgentTooltip(label.clone())).into())
    } else {
        element
    }
}

fn logo_path(name: &str) -> Option<&'static str> {
    if !morpheus_agents::acp::ACP_AGENTS
        .iter()
        .any(|agent| agent.name.eq_ignore_ascii_case(name))
    {
        return None;
    }

    match name.to_ascii_lowercase().as_str() {
        "gemini" => Some("agent-logos/gemini.svg"),
        "goose" => Some("agent-logos/goose.svg"),
        "opencode" => Some("agent-logos/opencode.svg"),
        "kilo" => Some("agent-logos/kilo.svg"),
        "cline" => Some("agent-logos/cline.svg"),
        "devin" => Some("agent-logos/devin.svg"),
        "claude" => Some("agent-logos/claude.svg"),
        "codex" => Some("agent-logos/codex.svg"),
        "copilot" => Some("agent-logos/copilot.svg"),
        "qwen" => Some("agent-logos/qwen.svg"),
        _ => None,
    }
}

struct AgentTooltip(String);

impl Render for AgentTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        div()
            .px(px(8.))
            .py(px(5.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.menu)
            .text_color(theme.text)
            .text_size(px(12.))
            .child(self.0.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_logos_are_visible_in_every_theme() {
        for name in morpheus::theme::ThemeRegistry::new().names() {
            let theme = theme::named(name).unwrap();
            for agent in [
                "gemini", "goose", "opencode", "kilo", "cline", "devin", "claude", "codex",
                "copilot", "qwen",
            ] {
                let color = logo_color(&theme, agent);
                for bg in [
                    theme.canvas,
                    theme.panel,
                    theme.surface,
                    theme.menu,
                    theme.hover,
                    theme.selected,
                ] {
                    assert!(
                        theme::contrast_hsla(color, bg) >= 4.49,
                        "{name}: {agent} on {bg:?}"
                    );
                }
            }
        }
    }
}
