mod inline;

use gpui::{
    AnyElement, FontWeight, HighlightStyle, Pixels, Point, StyledText, TextAlign, TextLayout, div,
    prelude::*, px,
};
use morpheus_sdk::tree_sitter::highlight::{HighlightCategory, highlight};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag};

use crate::theme::Theme;

pub(crate) const CODE_FONT: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else if cfg!(target_os = "windows") {
    "Consolas"
} else {
    "DejaVu Sans Mono"
};

enum Node<'a> {
    Element(Tag<'a>, Vec<Node<'a>>),
    Leaf(Event<'a>),
}

impl Node<'_> {
    fn is_block(&self) -> bool {
        matches!(
            self,
            Self::Element(
                Tag::Paragraph
                    | Tag::HtmlBlock
                    | Tag::Heading { .. }
                    | Tag::BlockQuote(_)
                    | Tag::List(_)
                    | Tag::CodeBlock(_)
                    | Tag::Table(_)
                    | Tag::FootnoteDefinition(_),
                _
            ) | Self::Leaf(Event::Rule)
        )
    }
}

fn parse(markdown: &str) -> Option<Vec<Node<'_>>> {
    let options = Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let mut root = Vec::new();
    let mut stack: Vec<(Tag<'_>, Vec<Node<'_>>)> = Vec::new();
    for event in Parser::new_ext(markdown, options) {
        let node = match event {
            Event::Start(tag) => {
                // Bound the depth of both the recursive renderer and the GPUI element tree.
                if stack.len() == 64 {
                    return None;
                }
                stack.push((tag, Vec::new()));
                continue;
            }
            Event::End(_) => {
                let (tag, children) = stack.pop()?;
                Node::Element(tag, children)
            }
            leaf => Node::Leaf(leaf),
        };
        match stack.last_mut() {
            Some((_, children)) => children.push(node),
            None => root.push(node),
        }
    }
    Some(root)
}

pub(crate) fn render(theme: &Theme, markdown: &str) -> AnyElement {
    render_content(theme, markdown, None)
}

pub(crate) fn render_with_tail(
    theme: &Theme,
    markdown: &str,
    tail: impl FnOnce(TextEnd) -> AnyElement,
) -> AnyElement {
    let mut end = None;
    let content = render_content(theme, markdown, Some(&mut end));
    match end {
        Some(end) => div()
            .relative()
            .min_w_0()
            .child(content)
            .child(tail(end))
            .into_any_element(),
        None => content,
    }
}

pub(crate) struct TextEnd {
    layout: TextLayout,
    index: usize,
    alignment: TextAlign,
}

impl TextEnd {
    pub(crate) fn position(&self) -> Option<(Point<Pixels>, Pixels)> {
        let mut caret = self.layout.position_for_index(self.index)?;
        if self.alignment != TextAlign::Left
            && let Some(line_end) = self.layout.position_for_index(self.layout.len())
            && line_end.y == caret.y
        {
            let remaining = self.layout.bounds().right() - line_end.x;
            caret.x += match self.alignment {
                TextAlign::Center => remaining / 2.,
                TextAlign::Right => remaining,
                TextAlign::Left => px(0.),
            };
        }
        Some((caret, self.layout.line_height()))
    }
}

fn track_end(
    end: Option<&mut Option<TextEnd>>,
    text: &StyledText,
    index: usize,
    alignment: TextAlign,
) {
    if let Some(end) = end
        && index > 0
    {
        *end = Some(TextEnd {
            layout: text.layout().clone(),
            index,
            alignment,
        });
    }
}

fn render_content(theme: &Theme, markdown: &str, end: Option<&mut Option<TextEnd>>) -> AnyElement {
    match parse(markdown) {
        Some(nodes) => Renderer {
            theme,
            next_id: 0,
            end,
        }
        .blocks(&nodes),
        None => {
            let text = StyledText::new(markdown.to_owned());
            track_end(end, &text, markdown.trim_end().len(), TextAlign::Left);
            div().child(text).into_any_element()
        }
    }
}

struct Renderer<'a> {
    theme: &'a Theme,
    next_id: usize,
    end: Option<&'a mut Option<TextEnd>>,
}

impl Renderer<'_> {
    fn id(&mut self) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn blocks(&mut self, nodes: &[Node<'_>]) -> AnyElement {
        let blocks = nodes
            .chunk_by(|left, right| !left.is_block() && !right.is_block())
            .filter_map(|group| {
                if group[0].is_block() {
                    self.block(&group[0])
                } else {
                    Some(self.inline(group))
                }
            });
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(px(9.))
            .children(blocks)
            .into_any_element()
    }

    fn block(&mut self, node: &Node<'_>) -> Option<AnyElement> {
        let (tag, children) = match node {
            Node::Element(tag, children) => (tag, children),
            Node::Leaf(Event::Rule) => {
                return Some(
                    div()
                        .h(px(1.))
                        .w_full()
                        .bg(self.theme.markdown.rule)
                        .into_any_element(),
                );
            }
            Node::Leaf(_) => return None,
        };

        Some(match tag {
            Tag::Paragraph | Tag::HtmlBlock => self.inline(children),
            Tag::Heading { level, .. } => {
                let font_size = match level {
                    HeadingLevel::H1 => 25.,
                    HeadingLevel::H2 => 22.,
                    HeadingLevel::H3 => 19.,
                    _ => 16.,
                };
                div()
                    .text_size(px(font_size))
                    .line_height(px(font_size + 8.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(self.theme.markdown.heading)
                    .mt(px(4.))
                    .child(self.inline(children))
                    .into_any_element()
            }
            Tag::BlockQuote(_) => div()
                .border_l_2()
                .border_color(self.theme.focus)
                .pl(px(12.))
                .py(px(2.))
                .text_color(self.theme.markdown.quote)
                .child(self.blocks(children))
                .into_any_element(),
            Tag::List(start) => self.list(*start, children),
            Tag::CodeBlock(kind) => self.code(kind, children),
            Tag::Table(alignments) => self.table(alignments, children),
            Tag::FootnoteDefinition(label) => self.marked_block(format!("[{label}]"), children),
            _ => return None,
        })
    }

    fn inline(&mut self, nodes: &[Node<'_>]) -> AnyElement {
        self.aligned_inline(nodes, TextAlign::Left)
    }

    fn aligned_inline(&mut self, nodes: &[Node<'_>], alignment: TextAlign) -> AnyElement {
        inline::Text::from_nodes(self.theme, nodes).render(
            self.id(),
            self.end.as_deref_mut(),
            alignment,
        )
    }

    fn list(&mut self, start: Option<u64>, items: &[Node<'_>]) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(3.))
            .children(items.iter().enumerate().filter_map(|(index, item)| {
                let Node::Element(Tag::Item, children) = item else {
                    return None;
                };
                let marker = match task_marker(children) {
                    Some(true) => "☑".into(),
                    Some(false) => "☐".into(),
                    None => start.map_or_else(
                        || "•".into(),
                        |n| format!("{}.", n.saturating_add(index as u64)),
                    ),
                };
                Some(self.marked_block(marker, children))
            }))
            .into_any_element()
    }

    fn marked_block(&mut self, marker: String, children: &[Node<'_>]) -> AnyElement {
        div()
            .flex()
            .gap(px(8.))
            .child(
                div()
                    .min_w(px(14.))
                    .flex_shrink_0()
                    .text_color(self.theme.muted)
                    .child(marker),
            )
            .child(div().flex_1().min_w_0().child(self.blocks(children)))
            .into_any_element()
    }

    fn code(&mut self, kind: &CodeBlockKind<'_>, children: &[Node<'_>]) -> AnyElement {
        let theme = self.theme;
        let language = match kind {
            CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or_default(),
            CodeBlockKind::Indented => "",
        };
        let source = inline::Text::from_nodes(theme, children).text;
        let source = source.strip_suffix('\n').unwrap_or(&source);
        let spans = highlight(source, &language.to_ascii_lowercase()).unwrap_or_default();
        let mut last_end = 0;
        let highlights = spans.into_iter().filter_map(|span| {
            let start = span.start.max(last_end);
            if start >= span.end {
                return None;
            }
            last_end = span.end;
            let color = match span.category {
                HighlightCategory::Keyword => theme.syntax.keyword,
                HighlightCategory::String => theme.syntax.string,
                HighlightCategory::Comment => theme.syntax.comment,
                HighlightCategory::Type | HighlightCategory::Builtin => theme.syntax.data_type,
                HighlightCategory::Function => theme.syntax.function,
                HighlightCategory::Number => theme.syntax.number,
            };
            Some((
                start..span.end,
                HighlightStyle {
                    color: Some(color),
                    ..Default::default()
                },
            ))
        });
        let code = StyledText::new(source.to_owned()).with_highlights(highlights);
        track_end(
            self.end.as_deref_mut(),
            &code,
            source.trim_end().len(),
            TextAlign::Left,
        );

        div()
            .flex()
            .flex_col()
            .min_w_0()
            .rounded(px(9.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .text_color(theme.markdown.code_block)
            .when(!language.is_empty(), |block| {
                block.child(
                    div()
                        .px(px(12.))
                        .pt(px(6.))
                        .text_size(px(12.))
                        .text_color(theme.muted)
                        .child(language.to_owned()),
                )
            })
            .child(
                div()
                    .id(("code-block", self.id()))
                    .overflow_x_scroll()
                    .p(px(12.))
                    .font_family(CODE_FONT)
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .whitespace_nowrap()
                    .child(code),
            )
            .into_any_element()
    }

    fn table(&mut self, alignments: &[Alignment], children: &[Node<'_>]) -> AnyElement {
        let theme = self.theme;
        let rows = children.iter().enumerate().filter_map(|(index, row)| {
            let Node::Element(tag @ (Tag::TableHead | Tag::TableRow), cells) = row else {
                return None;
            };
            Some(
                div()
                    .flex()
                    .when(index > 0, |row| {
                        row.border_t_1().border_color(theme.markdown.table_border)
                    })
                    .when(matches!(tag, Tag::TableHead), |row| {
                        row.bg(theme.surface)
                            .text_color(theme.markdown.table_header)
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .children(cells.iter().zip(alignments).enumerate().filter_map(
                        |(column, (cell, alignment))| {
                            let Node::Element(Tag::TableCell, content) = cell else {
                                return None;
                            };
                            let alignment = match alignment {
                                Alignment::Center => TextAlign::Center,
                                Alignment::Right => TextAlign::Right,
                                _ => TextAlign::Left,
                            };
                            Some(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .px(px(10.))
                                    .py(px(6.))
                                    .when(column > 0, |cell| {
                                        cell.border_l_1().border_color(theme.markdown.table_border)
                                    })
                                    .text_align(alignment)
                                    .child(self.aligned_inline(content, alignment)),
                            )
                        },
                    )),
            )
        });
        let body = div()
            .flex()
            .flex_col()
            .min_w(px(132. * alignments.len() as f32))
            .w_full()
            .children(rows);
        div()
            .id(("markdown-table", self.id()))
            .min_w_0()
            .rounded(px(9.))
            .border_1()
            .border_color(theme.markdown.table_border)
            .overflow_x_scroll()
            .child(body)
            .into_any_element()
    }
}

fn task_marker(children: &[Node<'_>]) -> Option<bool> {
    let first = match children.first()? {
        Node::Element(Tag::Paragraph, nodes) => nodes.first()?,
        node => node,
    };
    match first {
        Node::Leaf(Event::TaskListMarker(checked)) => Some(*checked),
        _ => None,
    }
}
