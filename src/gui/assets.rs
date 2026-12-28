use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

pub(crate) struct Source;

impl AssetSource for Source {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let bytes: Option<&'static [u8]> = match path {
            "tool-spinner.svg" => Some(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 13 13"><path d="M11.5 6.5 A5 5 0 1 1 6.5 1.5" fill="none" stroke="black" stroke-width="1.5"/></svg>"#),
            "todo-check.svg" => Some(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 12"><path d="M2.5 6.5 L5 9 L9.5 3.5" fill="none" stroke="black" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"#),
            "todo-dash.svg" => Some(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 12"><path d="M3 6 H9" fill="none" stroke="black" stroke-width="1.8" stroke-linecap="round"/></svg>"#),
            "chevron-down.svg" => Some(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 12"><path d="M2.5 4.5 L6 8 L9.5 4.5" fill="none" stroke="black" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"#),
            "chevron-up.svg" => Some(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 12"><path d="M2.5 7.5 L6 4 L9.5 7.5" fill="none" stroke="black" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"#),
            "agent-logos/gemini.svg" => Some(include_bytes!("../../assets/agent-logos/gemini.svg")),
            "agent-logos/goose.svg" => Some(include_bytes!("../../assets/agent-logos/goose.svg")),
            "agent-logos/opencode.svg" => {
                Some(include_bytes!("../../assets/agent-logos/opencode.svg"))
            }
            "agent-logos/kilo.svg" => Some(include_bytes!("../../assets/agent-logos/kilo.svg")),
            "agent-logos/cline.svg" => Some(include_bytes!("../../assets/agent-logos/cline.svg")),
            "agent-logos/devin.svg" => Some(include_bytes!("../../assets/agent-logos/devin.svg")),
            "agent-logos/claude.svg" => Some(include_bytes!("../../assets/agent-logos/claude.svg")),
            "agent-logos/codex.svg" => Some(include_bytes!("../../assets/agent-logos/codex.svg")),
            "agent-logos/copilot.svg" => {
                Some(include_bytes!("../../assets/agent-logos/copilot.svg"))
            }
            "agent-logos/qwen.svg" => Some(include_bytes!("../../assets/agent-logos/qwen.svg")),
            _ => None,
        };
        Ok(bytes.map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(if path == "agent-logos" {
            [
                "gemini.svg",
                "goose.svg",
                "opencode.svg",
                "kilo.svg",
                "cline.svg",
                "devin.svg",
                "claude.svg",
                "codex.svg",
                "copilot.svg",
                "qwen.svg",
            ]
            .into_iter()
            .map(SharedString::from)
            .collect()
        } else {
            Vec::new()
        })
    }
}
