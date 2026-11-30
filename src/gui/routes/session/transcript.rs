use gpui::{Div, ScrollHandle, SharedString, Stateful, div, prelude::*, px, relative};
use morpheus::types::{Message, MessageRole, Part};

use super::{CONTENT_PADDING, CONTENT_WIDTH, tool_render};
use crate::{theme::Theme, util::markdown};

pub(super) fn render(
    theme: &Theme,
    messages: &[Message],
    scroll: &ScrollHandle,
    #[cfg(feature = "speak")] audio: &std::collections::HashMap<String, super::speech::Audio>,
    #[cfg(feature = "speak")] chat: &gpui::WeakEntity<super::Chat>,
) -> Stateful<Div> {
    // Use the previous layout to tell whether the reader is following the end.
    // GPUI then resolves the new bottom after laying out the text and footer.
    if scroll.offset().y + scroll.max_offset().height <= px(1.) {
        scroll.scroll_to_bottom();
    }

    frame(
        theme,
        scroll,
        messages.iter().filter_map(|entry| {
            let body = message(theme, entry)?;
            #[cfg(feature = "speak")]
            let body = body.children(audio.get(&entry.id).map(|audio| {
                let chat = chat.clone();
                let id = entry.id.clone();
                super::speech::control(theme, audio, move |_, _, cx| {
                    let _ = chat.update(cx, |chat, cx| chat.use_audio(&id, cx));
                })
            }));
            Some(body)
        }),
    )
}

pub(super) fn frame(
    theme: &Theme,
    scroll: &ScrollHandle,
    entries: impl IntoIterator<Item = impl gpui::IntoElement>,
) -> Stateful<Div> {
    div()
        .id("transcript")
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .child(
            div().flex().justify_center().p(px(CONTENT_PADDING)).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(20.))
                    .w_full()
                    .max_w(px(CONTENT_WIDTH))
                    .min_w_0()
                    .text_size(px(15.))
                    .line_height(px(23.))
                    .text_color(theme.text)
                    .children(entries),
            ),
        )
}

fn message(theme: &Theme, message: &Message) -> Option<Stateful<Div>> {
    let mut blocks = Vec::new();
    let mut text = String::new();
    for (part_index, part) in message.parts.iter().enumerate() {
        match part {
            Part::Text(part) if !part.synthetic && !part.text.trim().is_empty() => {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(&part.text);
            }
            Part::Tool(part) => {
                if let Some(tool) =
                    tool_render::render(theme, part, &format!("{}-{part_index}", message.id))
                {
                    if !text.is_empty() {
                        blocks.push(text_block(theme, message, std::mem::take(&mut text)));
                    }
                    blocks.push(tool);
                }
            }
            part
            @ (Part::Reasoning(_) | Part::File(_) | Part::Compaction(_) | Part::Install(_)) => {
                if let Some(label) = auxiliary_part_label(part) {
                    if !text.is_empty() {
                        blocks.push(text_block(theme, message, std::mem::take(&mut text)));
                    }
                    blocks.push(
                        div()
                            .text_color(theme.muted)
                            .child(label)
                            .into_any_element(),
                    );
                }
            }
            _ => {}
        }
    }
    if !text.is_empty() {
        blocks.push(text_block(theme, message, text));
    }
    (!blocks.is_empty()).then(|| {
        div()
            .id(SharedString::from(message.id.clone()))
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .children(blocks)
    })
}

fn auxiliary_part_label(part: &Part) -> Option<String> {
    match part {
        Part::Reasoning(part) => Some(format!("Thinking\n{}", bounded_auxiliary_text(&part.text))),
        Part::File(part) => {
            let kind = if part.mime == "application/x-directory" {
                "Directory"
            } else {
                "File"
            };
            Some(format!("{kind}: {}", part.filename))
        }
        Part::Compaction(part) => Some(if part.text.is_empty() {
            "Summarizing context…".into()
        } else {
            format!(
                "Summarizing context…\n{}",
                bounded_auxiliary_text(&part.text)
            )
        }),
        Part::Install(part) => {
            let label = if part.failed == Some(true) {
                "Model installation failed"
            } else if part.elapsed_ms.is_some() {
                "Model installed"
            } else {
                "Installing model"
            };
            let progress = if part.bytes_total > 0 {
                format!(
                    " · {}%",
                    part
                        .bytes_done
                        .saturating_mul(100)
                        .checked_div(part.bytes_total)
                        .unwrap_or(0)
                )
            } else {
                String::new()
            };
            Some(
                format!("{label} {}{progress}", part.model)
                    .trim()
                    .to_owned(),
            )
        }
        _ => None,
    }
}

fn bounded_auxiliary_text(text: &str) -> String {
    let mut text = text.to_owned();
    tool_render::trim_output(&mut text);
    text
}

fn text_block(theme: &Theme, message: &Message, text: String) -> gpui::AnyElement {
    match message.role {
        MessageRole::User => sent(theme, text).into_any_element(),
        // Stored sessions represent errors as assistant messages with this ID prefix.
        MessageRole::Assistant if message.id.starts_with("msg-err-") => {
            error(theme, text).into_any_element()
        }
        MessageRole::Assistant => markdown::render(theme, &text),
    }
}

pub(super) fn sent(theme: &Theme, text: String) -> Div {
    div().flex().justify_end().child(
        div()
            .min_w_0()
            .max_w(relative(0.84))
            .px(px(14.))
            .py(px(10.))
            .rounded(px(12.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .child(text),
    )
}

fn error(theme: &Theme, text: String) -> Div {
    div()
        .min_w_0()
        .px(px(14.))
        .py(px(10.))
        .rounded(px(9.))
        .border_1()
        .border_l_2()
        .border_color(theme.error)
        .bg(theme.error_surface)
        .text_color(theme.error)
        .child(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use morpheus::types::{CompactionPart, CompactionPhase, FilePart, InstallPart, ReasoningPart};

    #[test]
    fn auxiliary_transcript_parts_have_visible_labels() {
        let parts = [
            Part::Reasoning(ReasoningPart {
                text: "considering".into(),
                collapsed: true,
            }),
            Part::File(FilePart {
                filename: "src/main.rs".into(),
                mime: "text/rust".into(),
            }),
            Part::Compaction(CompactionPart {
                phase: CompactionPhase::Llm,
                started_at: 0,
                elapsed_ms: Some(1),
                text: "summary".into(),
            }),
            Part::Install(InstallPart {
                model: "Laya".into(),
                bytes_done: 50,
                bytes_total: 100,
                elapsed_ms: None,
                failed: None,
                started_at: 0,
            }),
        ];
        let labels: Vec<_> = parts
            .iter()
            .map(|part| auxiliary_part_label(part).unwrap())
            .collect();

        assert!(labels[0].contains("considering"));
        assert!(labels[1].contains("src/main.rs"));
        assert!(labels[2].contains("summary"));
        assert!(labels[3].contains("50%"));
    }

    #[test]
    fn large_reasoning_and_compaction_text_is_bounded() {
        let text = "reasoning".repeat(tool_render::MAX_OUTPUT);
        let reasoning = Part::Reasoning(ReasoningPart {
            text: text.clone(),
            collapsed: false,
        });
        let compaction = Part::Compaction(CompactionPart {
            phase: CompactionPhase::Llm,
            started_at: 0,
            elapsed_ms: None,
            text,
        });
        assert!(
            auxiliary_part_label(&reasoning).unwrap().len()
                <= tool_render::MAX_OUTPUT + "Thinking\n".len()
        );
        assert!(
            auxiliary_part_label(&compaction).unwrap().len()
                <= tool_render::MAX_OUTPUT + "Summarizing context…\n".len()
        );
    }
}
