//! Backend-agnostic cleanup of recognition output.
//!
//! Models can emit control characters, punctuation-only noise, or degenerate
//! repetition loops on unclear audio. Rejecting those keeps empty or useless
//! results out of the prompt without depending on any model family.

use std::collections::HashSet;

/// Normalize whitespace and reject text that carries no usable speech.
pub(crate) fn clean_text(text: &str) -> String {
    let normalized: String = text
        .chars()
        .filter(|&ch| ch != '\u{FFFD}')
        .filter_map(|ch| {
            if ch.is_whitespace() {
                Some(' ')
            } else if ch.is_control() {
                None
            } else {
                Some(ch)
            }
        })
        .collect();
    let text = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() || !text.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    if is_annotation_only(&text) || is_repetition_loop(&text) {
        return String::new();
    }
    text
}

/// Reject outputs made only of bracketed annotations or music markers, such
/// as `[BLANK_AUDIO]`, `(music)` or `♪ music ♪`. Real speech alongside an
/// annotation keeps the text because it has letters outside those markers.
fn is_annotation_only(text: &str) -> bool {
    let mut depth = 0usize;
    let mut in_music = false;
    for ch in text.chars() {
        match ch {
            '[' | '(' | '{' | '<' | '（' | '［' | '｛' => depth += 1,
            ']' | ')' | '}' | '>' | '）' | '］' | '｝' => depth = depth.saturating_sub(1),
            '♪' | '♫' | '♬' | '♩' | '♭' | '♯' => in_music = !in_music,
            _ if depth == 0 && !in_music && ch.is_alphanumeric() => return false,
            _ => {}
        }
    }
    true
}

/// Detect a long output that cycles through the same few adjacent word pairs,
/// the text-level analogue of Whisper's compression-ratio failure check.
fn is_repetition_loop(text: &str) -> bool {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() < 12 {
        return false;
    }
    let bigrams: HashSet<(&str, &str)> = words.windows(2).map(|pair| (pair[0], pair[1])).collect();
    bigrams.len() * 4 <= words.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_and_collapses_whitespace() {
        assert_eq!(clean_text("  olá   mundo \n"), "olá mundo");
        assert_eq!(clean_text("olá\nmundo"), "olá mundo");
    }

    #[test]
    fn drops_control_and_replacement_characters() {
        assert_eq!(clean_text("\u{FFFD}olá\u{0007} mundo"), "olá mundo");
    }

    #[test]
    fn rejects_punctuation_only_output() {
        assert_eq!(clean_text("... ♪ ..."), "");
        assert_eq!(clean_text("   "), "");
    }

    #[test]
    fn rejects_annotation_only_output() {
        for text in [
            "[BLANK_AUDIO]",
            "(music)",
            "[Music] ♪",
            "(inaudible)",
            "[silence] [BLANK_AUDIO]",
            "♪ music ♪",
        ] {
            assert_eq!(clean_text(text), "", "should reject {text:?}");
        }
    }

    #[test]
    fn keeps_speech_next_to_annotations() {
        let text = "Hello (laughs) [Music]";
        assert_eq!(clean_text(text), text);
    }

    #[test]
    fn rejects_degenerate_repetition() {
        assert_eq!(clean_text(&"Thank you. ".repeat(8)), "");
        assert_eq!(clean_text(&"não ".repeat(16)), "");
    }

    #[test]
    fn keeps_normal_speech() {
        let text = "olá, tudo bem com você? preciso de ajuda com este código";
        assert_eq!(clean_text(text), text);
    }
}
