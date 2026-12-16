use std::{cell::RefCell, num::NonZeroUsize, rc::Rc};

use gpui::{
    AnyElement, App, Global, RenderOnce, SharedString, StyledText, TextAlign, Window, div,
    prelude::*, px,
};
use lru::LruCache;

use super::{Node, Parsed, Presentation, Renderer, TextEnd, parse, track_end};
use crate::theme::Theme;

const CACHE_ENTRIES: usize = 128;
const CACHE_BYTES: usize = 2 * 1024 * 1024;

struct Block {
    nodes: Vec<Node>,
    presentation: RefCell<(Theme, Presentation)>,
}

impl Block {
    fn render(&self, theme: &Theme, end: &mut Option<TextEnd>) -> Option<AnyElement> {
        let mut prepared = self.presentation.borrow_mut();
        if prepared.0 != *theme {
            prepared.0 = *theme;
            prepared.1.inline.clear();
        }
        let mut renderer = Renderer {
            theme,
            next_id: 0,
            presentation: &mut prepared.1,
            end: Some(end),
        };
        if self.nodes[0].is_block() {
            renderer.block(&self.nodes[0])
        } else {
            Some(renderer.inline(&self.nodes))
        }
    }
}

#[derive(Default)]
pub(super) struct Document {
    source: SharedString,
    prefix: Vec<Rc<Block>>,
    split: usize,
    tail: Vec<Rc<Block>>,
    literal: bool,
    contextual: bool,
}

impl Document {
    fn update(&mut self, source: SharedString, theme: Theme) {
        if self.source == source {
            return;
        }

        // A reset or reference definition needs the original context.
        // Link and footnote definitions can change any earlier block.
        if self.contextual || !source.starts_with(self.source.as_str()) {
            self.split = 0;
            self.prefix.clear();
        }
        let mut parsed = parse(&source[self.split..]);
        if self.split > 0 && parsed.as_ref().is_none_or(|parsed| parsed.contextual) {
            self.split = 0;
            self.prefix.clear();
            parsed = parse(&source);
        }
        self.tail.clear();
        self.literal = parsed.is_none();
        self.contextual = parsed.as_ref().is_some_and(|parsed| parsed.contextual);
        if let Some(parsed) = parsed {
            self.update_blocks(&source, parsed, theme);
        }
        self.source = source;
    }

    fn update_blocks(&mut self, source: &str, parsed: Parsed, theme: Theme) {
        let suffix = &source[self.split..];
        let mut groups: Vec<(usize, Vec<Node>)> = Vec::new();
        for (range, node) in parsed.nodes {
            if let Some((_, previous)) = groups.last_mut()
                && !previous[0].is_block()
                && !node.is_block()
            {
                previous.push(node);
            } else {
                groups.push((range.start, vec![node]));
            }
        }

        // Keep the last two top-level blocks open. The parser supplies the
        // boundary, so a fence, list, table or blockquote stays indivisible.
        // Only restart at a line boundary and retain indentation on reparse.
        let stable = if self.contextual {
            None
        } else {
            groups
                .iter()
                .enumerate()
                .rev()
                .skip(1)
                .find_map(|(index, (offset, _))| {
                    let line_start = suffix[..*offset].rfind('\n')? + 1;
                    (index > 0 && suffix[line_start..*offset].trim().is_empty())
                        .then_some((index, line_start))
                })
        };
        let stable_count = stable.map_or(0, |(count, _)| count);
        for (index, (_, nodes)) in groups.into_iter().enumerate() {
            let block = Rc::new(Block {
                nodes,
                presentation: RefCell::new((theme, Presentation::default())),
            });
            if index < stable_count {
                self.prefix.push(block);
            } else {
                self.tail.push(block);
            }
        }
        if let Some((_, offset)) = stable {
            self.split += offset;
        }
    }

    fn render(&self, theme: &Theme, end: &mut Option<TextEnd>) -> AnyElement {
        if self.literal {
            let text = StyledText::new(self.source.clone());
            track_end(
                Some(end),
                &text,
                self.source.trim_end().len(),
                TextAlign::Left,
            );
            return div().child(text).into_any_element();
        }

        div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(px(9.))
            .children(self.prefix.iter().chain(&self.tail).enumerate().filter_map(
                |(index, block)| {
                    Some(
                        div()
                            .id(("markdown-block", index))
                            .min_w_0()
                            .child(block.render(theme, end)?),
                    )
                },
            ))
            .into_any_element()
    }
}

struct Completed {
    documents: LruCache<SharedString, Rc<RefCell<Document>>>,
    bytes: usize,
}

impl Global for Completed {}

impl Default for Completed {
    fn default() -> Self {
        Self {
            documents: LruCache::new(NonZeroUsize::new(CACHE_ENTRIES).unwrap()),
            bytes: 0,
        }
    }
}

impl Completed {
    fn document(&mut self, source: SharedString, theme: Theme) -> Rc<RefCell<Document>> {
        if let Some(document) = self.documents.get(&source) {
            return document.clone();
        }
        let mut document = Document::default();
        document.update(source.clone(), theme);
        let document = Rc::new(RefCell::new(document));
        if source.len() <= CACHE_BYTES {
            while self.bytes + source.len() > CACHE_BYTES || self.documents.len() == CACHE_ENTRIES {
                if let Some((source, _)) = self.documents.pop_lru() {
                    self.bytes -= source.len();
                }
            }
            self.bytes += source.len();
            self.documents.put(source, document.clone());
        }
        document
    }
}

#[derive(IntoElement)]
struct Markdown {
    theme: Theme,
    source: SharedString,
    tail: Option<Tail>,
}

type Tail = Box<dyn FnOnce(TextEnd) -> AnyElement>;

impl RenderOnce for Markdown {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let local = self.tail.is_some() || self.source.len() > CACHE_BYTES;
        let document = if local {
            window
                .use_keyed_state("streaming-markdown", cx, |_, _| {
                    Rc::new(RefCell::new(Document::default()))
                })
                .read(cx)
                .clone()
        } else {
            cx.default_global::<Completed>()
                .document(self.source.clone(), self.theme)
        };
        if local {
            document.borrow_mut().update(self.source, self.theme);
        }
        let mut end = None;
        let content = document.borrow().render(&self.theme, &mut end);
        if let (Some(end), Some(tail)) = (end, self.tail) {
            div()
                .relative()
                .min_w_0()
                .child(content)
                .child(tail(end))
                .into_any_element()
        } else {
            content
        }
    }
}

pub(crate) fn render(theme: &Theme, markdown: &str) -> AnyElement {
    Markdown {
        theme: *theme,
        source: SharedString::new(markdown),
        tail: None,
    }
    .into_any_element()
}

pub(crate) fn render_with_tail(
    theme: &Theme,
    markdown: &str,
    tail: impl FnOnce(TextEnd) -> AnyElement + 'static,
) -> AnyElement {
    Markdown {
        theme: *theme,
        source: SharedString::new(markdown),
        tail: Some(Box::new(tail)),
    }
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_blocks_match_full_parse_at_every_unicode_boundary() {
        let examples = [
            "# Heading\n\nFirst *line*\ncontinued.\n\nSecond\n\nThird\n\nLast – café.",
            "> quote\n> continued\n\n- list\n\n  nested\n\nNext\n\nEnd\n\n~~~rust\nfn main() {}\n~~~\n\nAfter",
            "A paragraph\n\nSecond\n\nThird\n\n| x | y |\n| -- | -- |\n| p | q |\n\nEnd",
            "[reference][id]\n\nOne\n\nTwo\n\nThree\n\n[id]: https://example.com\n\n[reference][id]",
            "Note[^x]\n\nOne\n\nTwo\n\nThree\n\n[^x]: text\n\nLast[^x]",
            "one\n\ntwo\n\nthree\n\n<div>\ncontinued\n\nEnd\n---\n\nNext",
        ];
        for example in examples {
            let mut document = Document::default();
            let theme = crate::theme::morpheus();
            for end in example
                .char_indices()
                .map(|(i, _)| i)
                .chain([example.len()])
            {
                let text = &example[..end];
                document.update(text.into(), theme);
                let actual = document
                    .prefix
                    .iter()
                    .chain(&document.tail)
                    .flat_map(|block| &block.nodes);
                let expected = parse(text).unwrap();
                assert!(
                    actual.eq(expected.nodes.iter().map(|(_, node)| node)),
                    "different tree for {text:?}"
                );
            }
        }
    }

    #[test]
    fn append_reuses_old_blocks_and_retry_replaces_them() {
        let mut document = Document::default();
        let theme = crate::theme::morpheus();
        let mut text = (0..5_000)
            .map(|index| format!("Paragraph {index}\n\n"))
            .collect::<String>();
        document.update(SharedString::new(text.as_str()), theme);
        let first = document.prefix.first().unwrap().clone();
        let split = document.split;
        assert!(text.len() - split < 128);
        text.push_str("Next paragraph");
        document.update(SharedString::new(text.as_str()), theme);
        assert!(Rc::ptr_eq(&first, &document.prefix[0]));
        assert!(document.split >= split);
        document.update("Replacement".into(), theme);
        assert!(document.prefix.is_empty());
        assert_eq!(document.split, 0);
    }
}
