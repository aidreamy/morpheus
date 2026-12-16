use morpheus_tui::core::types::{MouseButton, MouseEvent, MouseEventType, Selection};
use ratatui::{
    buffer::Buffer,
    layout::{Margin, Rect},
    style::Style,
    widgets::{Clear, Widget},
};

use crate::util::text_region::{TextRegion, extract_text_in_region, text_from_cell_row};

#[derive(Default)]
pub(crate) struct DetailBox {
    pub(crate) area: Rect,
    rows: Vec<TextRegion>,
    selection: Option<Selection>,
}

impl DetailBox {
    pub(crate) const INSET: u16 = 2;
    const TOP_PADDING: u16 = 1;
    const TITLE_GAP: u16 = 1;
    const BODY_START: u16 = Self::TOP_PADDING + 1 + Self::TITLE_GAP;
    pub(crate) const FRAME_ROWS: u16 = Self::BODY_START + 1;

    pub(crate) fn draw(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        title: &str,
        surface: Style,
        heading: Style,
        footer_height: u16,
    ) -> Rect {
        let area = area.intersection(*buf.area());
        if self.area != area {
            self.cancel_selection();
        }
        self.area = area;
        self.rows.clear();
        let inner = area.inner(Margin::new(Self::INSET, 0));
        if inner.is_empty() {
            return Rect::ZERO;
        }
        Clear.render(area, buf);
        buf.set_style(area, surface);
        if inner.height <= Self::TOP_PADDING {
            return Rect::ZERO;
        }
        let title_y = inner.y + Self::TOP_PADDING;
        buf.set_stringn(inner.x, title_y, title, inner.width.into(), heading);
        self.capture(buf, Rect::new(inner.x, title_y, inner.width, 1));
        let remaining = inner.height.saturating_sub(Self::BODY_START);
        // Keep a content row when a short terminal leaves only room for the footer.
        let bottom_padding = u16::from(remaining > footer_height + 1);
        Rect::new(
            inner.x,
            inner.y.saturating_add(Self::BODY_START),
            inner.width,
            remaining - bottom_padding,
        )
    }

    pub(crate) fn capture(&mut self, buf: &Buffer, content: Rect) {
        let content = content.intersection(self.area);
        if content.is_empty() {
            return;
        }
        for y in content.top()..content.bottom() {
            let start = buf.index_of(content.x, y);
            let text = text_from_cell_row(&buf.content[start..], content.width.into());
            if !text.is_empty() {
                let end = content.x + text.chars().count() as u16;
                self.rows
                    .push(TextRegion::one_row(y.into(), content.x, end, text));
            }
        }
    }

    pub(crate) fn cancel_selection(&mut self) {
        self.selection = self
            .selection
            .take()
            .filter(|selection| selection.is_active);
        if let Some(selection) = &mut self.selection {
            // The release still belongs to the drag after a layout change.
            selection.finish();
        }
    }

    /// Returns selected text on release. A press and release alone is left to the caller.
    pub(crate) fn select(&mut self, mouse: &MouseEvent) -> Option<String> {
        if mouse.button != MouseButton::Left {
            return None;
        }
        let (x, y) = (mouse.x, i32::from(mouse.y));
        match mouse.event_type {
            MouseEventType::Down => {
                self.selection = self
                    .rows
                    .iter()
                    .any(|row| row.y1 == y && (row.x1..row.x2).contains(&x))
                    .then(|| Selection::new(x.into(), y));
            }
            MouseEventType::Drag => {
                if let Some(selection) = self
                    .selection
                    .as_mut()
                    .filter(|selection| selection.is_dragging)
                {
                    selection.update(x.into(), y);
                }
            }
            MouseEventType::Up => {
                let mut selection = self
                    .selection
                    .take()
                    .filter(|selection| selection.is_active)?;
                if !selection.is_dragging {
                    return Some(String::new());
                }
                selection.update(x.into(), y);
                let (start_y, end_y, start_x, end_x) = flow_bounds(&selection);
                return Some(extract_text_in_region(
                    &self.rows, start_y, end_y, start_x, end_x,
                ));
            }
            _ => {}
        }
        None
    }

    pub(crate) fn highlight(&self, buf: &mut Buffer, style: Style) {
        let Some(selection) = self
            .selection
            .as_ref()
            .filter(|selection| selection.is_active && selection.is_dragging)
        else {
            return;
        };
        let (start_y, end_y, start_x, end_x) = flow_bounds(selection);
        for row in &self.rows {
            if let Some(columns) = row.selection_columns(start_y, end_y, start_x, end_x) {
                buf.set_style(
                    Rect::new(columns.start, row.y1 as u16, columns.end - columns.start, 1),
                    style,
                );
            }
        }
    }
}

fn flow_bounds(selection: &Selection) -> (i32, i32, u16, u16) {
    let anchor = (selection.anchor_y, selection.anchor_x as u16);
    let focus = (selection.focus_y, selection.focus_x as u16);
    let (start_y, start_x) = anchor.min(focus);
    let (end_y, end_x) = anchor.max(focus);
    (start_y, end_y, start_x, end_x)
}
