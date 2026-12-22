//! Bounded display-text cache for tool cards.
//!
//! Source data stays in `ToolPart`; cached values are only presentation copies.
//! Equality checks protect against a message part changing in place.
use std::num::NonZeroUsize;

use gpui::SharedString;
use lru::LruCache;
use morpheus::types::ToolPart;

use super::tool_details::{Kind, Output};

const CAPACITY: usize = 128;
const BYTE_BUDGET: usize = 16 * 1024 * 1024;

#[derive(Hash, PartialEq, Eq)]
struct Key {
    message: String,
    part: usize,
}

struct Entry {
    output: Option<PreparedOutput>,
    cost: usize,
    frame: u64,
}

#[derive(Clone)]
pub(super) struct PreparedOutput {
    raw: SharedString,
    kind: Kind,
    pub(super) display: Output,
}

pub(in crate::routes::session) struct Cache {
    entries: LruCache<Key, Entry>,
    bytes: usize,
    budget: usize,
    frame: u64,
}

impl Cache {
    pub(in crate::routes::session) fn new() -> Self {
        Self {
            entries: LruCache::new(NonZeroUsize::new(CAPACITY).unwrap()),
            bytes: 0,
            budget: BYTE_BUDGET,
            frame: 0,
        }
    }

    pub(in crate::routes::session) fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    pub(super) fn text(
        &mut self,
        message: &str,
        index: usize,
        part: &ToolPart,
    ) -> Option<PreparedOutput> {
        let key = Key {
            message: message.to_owned(),
            part: index,
        };
        let previous = self.entries.pop(&key);
        if let Some(entry) = &previous {
            self.bytes -= entry.cost;
        }
        let kind = Kind::of(&part.tool);
        let output = part.output.as_ref().map(|text| {
            let cached = previous.as_ref().and_then(|entry| entry.output.as_ref());
            if let Some(cached) =
                cached.filter(|cached| cached.kind == kind && cached.raw.as_str() == text)
            {
                return cached.clone();
            }
            let raw = SharedString::new(text.as_str());
            let display = kind.output(raw.clone());
            PreparedOutput { raw, kind, display }
        });
        let cost = std::mem::size_of::<Entry>()
            .saturating_add(key.message.len())
            .saturating_add(output.as_ref().map_or(0, |output| {
                output.raw.len().saturating_add(output.display.byte_len())
            }));
        // Protect the current and previous viewport. A wide scan can pass
        // the budget without repeatedly evicting entries it will use again.
        while cost <= self.budget
            && (self.bytes.saturating_add(cost) > self.budget || self.entries.len() == CAPACITY)
            && self
                .entries
                .peek_lru()
                .is_some_and(|(_, entry)| self.frame.wrapping_sub(entry.frame) > 1)
        {
            self.bytes -= self.entries.pop_lru().unwrap().1.cost;
        }
        if self.bytes.saturating_add(cost) <= self.budget && self.entries.len() < CAPACITY {
            self.entries.put(
                key,
                Entry {
                    output: output.clone(),
                    cost,
                    frame: self.frame,
                },
            );
            self.bytes += cost;
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morpheus::types::ToolStatus;

    // GPUI stores short strings inline. Use enough text to verify shared
    // allocation for the larger values the presentation cache benefits.
    const FIRST_OUTPUT: &str = "First output from the cached tool call.";

    fn raw(output: Option<PreparedOutput>) -> SharedString {
        output.unwrap().raw
    }


    fn part() -> ToolPart {
        ToolPart {
            tool: "fs_read".into(),
            tool_call_id: Some("1".into()),
            input: serde_json::json!({"path":"project/documentation/getting-started.md"}),
            output: Some(FIRST_OUTPUT.into()),
            status: ToolStatus::Running,
            is_start: true,
            is_streaming: false,
            cached_line_count: None,
            lsp_notes: None,
        }
    }

    #[test]
    fn budget_and_oversized_values_do_not_lose_output() {
        let mut cache = Cache::new();
        cache.budget = 2000;
        let mut first = part();
        first.output = Some("x".repeat(700));
        let original = cache.text("message", 0, &first);
        assert_eq!(cache.entries.len(), 1);
        let mut second = part();
        second.tool_call_id = Some("2".into());
        second.output = Some("y".repeat(700));
        cache.text("message", 1, &second);
        assert_eq!(cache.entries.len(), 1);
        assert!(cache.entries.contains(&Key {
            message: "message".into(),
            part: 0
        }));
        assert!(cache.bytes <= cache.budget);
        assert_eq!(raw(cache.text("message", 0, &first)), raw(original));
        first.output = Some("z".repeat(1025));
        assert_eq!(raw(cache.text("message", 0, &first)).len(), 1025);
        assert!(cache.bytes <= cache.budget);
    }

    #[test]
    fn full_transcript_scan_reuses_admitted_entries() {
        let mut cache = Cache::new();
        let part = part();
        let first: Vec<_> = (0..=CAPACITY)
            .map(|index| raw(cache.text("message", index, &part)))
            .collect();
        assert_eq!(cache.entries.len(), CAPACITY);
        cache.begin_frame();
        for (index, expected) in first.iter().enumerate().take(CAPACITY) {
            let output = raw(cache.text("message", index, &part));
            assert!(
                std::ptr::eq(expected.as_str(), output.as_str()),
                "entry {index} should stay cached"
            );
        }
        assert_eq!(
            raw(cache.text("message", CAPACITY, &part)).as_str(),
            FIRST_OUTPUT
        );
        assert_eq!(cache.entries.len(), CAPACITY);
    }

    #[test]
    fn newly_visible_tools_replace_entries_from_an_old_viewport() {
        let mut cache = Cache::new();
        let part = part();
        for index in 0..CAPACITY {
            cache.text("old", index, &part);
        }
        cache.begin_frame();
        cache.begin_frame();
        let output = raw(cache.text("new", 0, &part));
        cache.begin_frame();

        let reused = raw(cache.text("new", 0, &part));
        assert!(std::ptr::eq(output.as_str(), reused.as_str()));
        assert_eq!(cache.entries.len(), CAPACITY);
        assert!(cache.bytes <= cache.budget);
    }

    #[test]
    fn message_and_part_identify_entries_without_tool_call_ids() {
        let mut cache = Cache::new();
        let mut first = part();
        first.tool_call_id = None;
        let one = raw(cache.text("one", 0, &first));
        let two = raw(cache.text("one", 1, &first));
        let three = raw(cache.text("two", 0, &first));
        assert!(!std::ptr::eq(one.as_str(), two.as_str()));
        assert!(!std::ptr::eq(one.as_str(), three.as_str()));
        assert_eq!(cache.entries.len(), 3);
    }

    #[test]
    fn reuses_unchanged_output_and_refreshes_streams() {
        let mut cache = Cache::new();
        let mut part = part();
        let first_output = cache.text("message", 0, &part);
        let again_output = cache.text("message", 0, &part);
        assert!(std::ptr::eq(
            raw(first_output).as_str(),
            raw(again_output).as_str(),
        ));
        part.output = Some("second".into());
        let second_output = cache.text("message", 0, &part);
        assert_eq!(raw(second_output).as_str(), "second");
        part.input = serde_json::json!({"path":"b"});
        let after_input_change = cache.text("message", 0, &part);
        assert_eq!(raw(after_input_change).as_str(), "second");
    }
}
