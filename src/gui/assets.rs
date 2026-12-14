use std::{
    borrow::Cow,
    sync::{Arc, LazyLock},
};

use gpui::{AssetSource, Image, ImageFormat, Result, SharedString};

pub(crate) static AIDREAMY_LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../../assets/aidreamy.png").to_vec(),
    ))
});

pub(crate) struct Source;

impl AssetSource for Source {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let bytes: Option<&'static [u8]> = match path {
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
