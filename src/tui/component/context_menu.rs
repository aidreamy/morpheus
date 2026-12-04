//! A small floating context menu - the right-click popup every file explorer
//! (VS Code, Zed) shows over the clicked row.
//!
//! The component is deliberately CONTENT-AGNOSTIC: it owns the box geometry,
//! highlight, keyboard navigation and mouse hit-testing, while the caller
//! supplies the items and `action`s and decides what selecting one means.
//! That keeps file-specific behavior (copy path, gitignore, delete) out of the
//! generic popup and lets any future surface reuse the same box.
//!
//! Placement follows the editor convention: the box opens with its top-left
//! at the pointer, flips LEFT when it would overflow the right edge and UP
//! when it would overflow the bottom, so it always reads as "on top of the
//! clicked row" even in a corner.

use crossterm::event::KeyCode;
use morpheus_tui::core::types::{MouseButton, MouseEvent, MouseEventType};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use crate::component::list_dialog::selected_foreground;
use crate::theme::{Theme, rgba_color};
use crate::util::draw::draw_text_line_compact;

/// Horizontal padding inside the box (one cell after the border on each
/// side).
const PAD: u16 = 1;
/// Minimum box width so a short label still reads as a menu, not a tag.
const MIN_WIDTH: u16 = 16;

/// One selectable row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextMenuItem<T> {
    pub label: &'static str,
    pub action: T,
    /// Draw a destructive action in the theme's error color.
    pub danger: bool,
    /// Rule above this row (the editor convention: destructive/separated
    /// actions sit below a divider).
    pub separator_before: bool,
}

impl<T> ContextMenuItem<T> {
    #[must_use]
    pub const fn new(label: &'static str, action: T) -> Self {
        Self {
            label,
            action,
            danger: false,
            separator_before: false,
        }
    }

    #[must_use]
    pub const fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    #[must_use]
    pub const fn separated(mut self) -> Self {
        self.separator_before = true;
        self
    }
}

/// What a key/mouse event meant to the owner of the open menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMenuOutcome<T> {
    /// The event was consumed by the menu (navigation, hover, padding).
    Consumed,
    /// The menu should close without running an action.
    Dismissed,
    /// The user picked an item.
    Selected(T),
    /// The key belongs to someone else; the caller should close the menu
    /// and let the event continue.
    Unhandled,
}

/// An open, positioned menu. The caller owns it (`Option<ContextMenu<T>>`)
/// and creates a fresh instance for every right-click.
#[derive(Debug, Clone)]
pub struct ContextMenu<T> {
    items: Vec<ContextMenuItem<T>>,
    selected: usize,
    /// Screen cell of the click that opened the menu.
    anchor: (u16, u16),
}

impl<T: Copy> ContextMenu<T> {
    /// A menu opened at `anchor` (the clicked cell), with the first item
    /// selected.
    #[must_use]
    pub fn new(items: Vec<ContextMenuItem<T>>, anchor: (u16, u16)) -> Self {
        Self {
            items,
            selected: 0,
            anchor,
        }
    }

    #[must_use]
    pub fn selected_action(&self) -> Option<T> {
        self.items.get(self.selected).map(|item| item.action)
    }

    fn select_prev(&mut self) {
        if self.selected == 0 {
            self.selected = self.items.len().saturating_sub(1);
        } else {
            self.selected -= 1;
        }
    }

    fn select_next(&mut self) {
        if self.selected + 1 >= self.items.len() {
            self.selected = 0;
        } else {
            self.selected += 1;
        }
    }

    /// Keyboard navigation: Up/Down (and j/k) move, Enter picks, Esc closes.
    /// Anything else closes the menu and is handed back to the app.
    pub fn handle_key(&mut self, key: KeyCode) -> ContextMenuOutcome<T> {
        match key {
            KeyCode::Up | KeyCode::Char('k') => {
                self.select_prev();
                ContextMenuOutcome::Consumed
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.select_next();
                ContextMenuOutcome::Consumed
            }
            KeyCode::Enter => self
                .selected_action()
                .map_or(ContextMenuOutcome::Consumed, ContextMenuOutcome::Selected),
            KeyCode::Esc => ContextMenuOutcome::Dismissed,
            _ => ContextMenuOutcome::Unhandled,
        }
    }

    /// Mouse dispatch against the same geometry [`Self::render`] paints.
    /// A left press/release outside dismisses; a right press outside is
    /// reported as [`ContextMenuOutcome::Dismissed`] too (the explorer
    /// reopens the menu at the new row).
    pub fn handle_mouse(
        &mut self,
        mouse: &MouseEvent,
        screen: Rect,
    ) -> ContextMenuOutcome<T> {
        let rect = self.rect(screen);
        let inside = rect.contains((mouse.x, mouse.y).into());
        match mouse.event_type {
            MouseEventType::ScrollUp => {
                self.select_prev();
                ContextMenuOutcome::Consumed
            }
            MouseEventType::ScrollDown => {
                self.select_next();
                ContextMenuOutcome::Consumed
            }
            MouseEventType::Move => {
                if let Some(index) = self.row_at(rect, mouse.y) {
                    self.selected = index;
                }
                ContextMenuOutcome::Consumed
            }
            MouseEventType::Down => {
                if !inside {
                    return ContextMenuOutcome::Dismissed;
                }
                if let Some(index) = self.row_at(rect, mouse.y) {
                    self.selected = index;
                }
                ContextMenuOutcome::Consumed
            }
            MouseEventType::Up if mouse.button == MouseButton::Left => {
                if !inside {
                    return ContextMenuOutcome::Dismissed;
                }
                match self.row_at(rect, mouse.y) {
                    Some(index) => {
                        self.selected = index;
                        ContextMenuOutcome::Selected(self.items[index].action)
                    }
                    None => ContextMenuOutcome::Consumed,
                }
            }
            MouseEventType::Up | MouseEventType::Drag => ContextMenuOutcome::Consumed,
        }
    }

    /// The visual row (item index) whose line covers screen row `y`, if any.
    fn row_at(&self, rect: Rect, y: u16) -> Option<usize> {
        self.rows()
            .into_iter()
            .find(|(_, row_y)| rect.y + *row_y == y)
            .map(|(index, _)| index)
    }

    /// `(item index, screen offset from the box top)` for every drawn row.
    /// Separator rows are skipped - they are lines, not items.
    fn rows(&self) -> Vec<(usize, u16)> {
        let mut offset = 1;
        let mut rows = Vec::with_capacity(self.items.len());
        for (index, item) in self.items.iter().enumerate() {
            if item.separator_before {
                offset += 1;
            }
            rows.push((index, offset));
            offset += 1;
        }
        rows
    }

    fn box_height(&self) -> u16 {
        let separators = self
            .items
            .iter()
            .filter(|item| item.separator_before)
            .count() as u16;
        2 + self.items.len() as u16 + separators
    }

    fn box_width(&self) -> u16 {
        let label_width = self
            .items
            .iter()
            .map(|item| item.label.chars().count())
            .max()
            .unwrap_or(0) as u16;
        (label_width + 2 + PAD * 2).max(MIN_WIDTH)
    }

    /// The box rectangle for the current screen, anchored at the click and
    /// flipped/clamped to stay fully visible.
    fn rect(&self, screen: Rect) -> Rect {
        let width = self.box_width().min(screen.width);
        let height = self.box_height().min(screen.height);

        let mut x = self.anchor.0;
        if x + width > screen.right() {
            x = self.anchor.0.saturating_sub(width);
        }
        let x = x.max(screen.x).min(screen.right().saturating_sub(width));

        // VS Code/Zed flip the box ABOVE the cursor when the rows below do
        // not fit; the box's bottom then aligns with the clicked row.
        let mut y = self.anchor.1;
        if y + height > screen.bottom() {
            y = self.anchor.1.saturating_sub(height.saturating_sub(1));
        }
        let y = y.max(screen.y).min(screen.bottom().saturating_sub(height));

        Rect::new(x, y, width, height)
    }

    /// Paint the floating box, border, separator rules and rows.
    pub fn render(&self, buf: &mut Buffer, screen: Rect, theme: &Theme) {
        if self.items.is_empty() || screen.width == 0 || screen.height == 0 {
            return;
        }
        let rect = self.rect(screen);
        if rect.width < 3 || rect.height < 3 {
            return;
        }

        let bg = rgba_color(theme.background_element);
        let border = Style::default().fg(rgba_color(theme.border));
        for y in rect.y..rect.bottom() {
            for x in rect.x..rect.right() {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_char(' ');
                    cell.set_style(Style::default().bg(bg));
                }
            }
        }

        // Rounded border. Every edge cell clears the underlying glyph.
        for x in rect.x..rect.right() {
            Self::paint(buf, x, rect.y, '\u{2500}', border, bg);
            Self::paint(buf, x, rect.bottom() - 1, '\u{2500}', border, bg);
        }
        for y in rect.y..rect.bottom() {
            Self::paint(buf, rect.x, y, '\u{2502}', border, bg);
            Self::paint(buf, rect.right() - 1, y, '\u{2502}', border, bg);
        }
        Self::paint(buf, rect.x, rect.y, '\u{256d}', border, bg);
        Self::paint(buf, rect.right() - 1, rect.y, '\u{256e}', border, bg);
        Self::paint(buf, rect.x, rect.bottom() - 1, '\u{2570}', border, bg);
        Self::paint(
            buf,
            rect.right() - 1,
            rect.bottom() - 1,
            '\u{256f}',
            border,
            bg,
        );

        let sel_bg = rgba_color(theme.primary);
        let inner_x = rect.x + 1;
        let inner_w = rect.width.saturating_sub(2);

        for (index, item) in self.items.iter().enumerate() {
            let Some(offset) = self
                .rows()
                .into_iter()
                .find(|(row_index, _)| *row_index == index)
                .map(|(_, offset)| offset)
            else {
                continue;
            };
            let y = rect.y + offset;
            if y >= rect.bottom().saturating_sub(1) {
                // Screen too short for every row: never paint past the box.
                break;
            }

            if item.separator_before {
                let rule_y = y - 1;
                Self::paint(buf, rect.x, rule_y, '\u{251c}', border, bg);
                for x in rect.x + 1..rect.right() - 1 {
                    Self::paint(buf, x, rule_y, '\u{2500}', border, bg);
                }
                Self::paint(
                    buf,
                    rect.right() - 1,
                    rule_y,
                    '\u{2524}',
                    border,
                    bg,
                );
            }

            let is_selected = index == self.selected;
            let row_bg = if is_selected { sel_bg } else { bg };
            for x in inner_x..inner_x + inner_w {
                Self::paint(buf, x, y, ' ', Style::default(), row_bg);
            }

            let fg = if is_selected {
                selected_foreground(theme.primary)
            } else if item.danger {
                rgba_color(theme.error)
            } else {
                rgba_color(theme.text)
            };
            let style = Style::default()
                .fg(fg)
                .bg(row_bg)
                .add_modifier(if is_selected {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                });
            draw_text_line_compact(
                buf,
                item.label,
                inner_x + PAD,
                y,
                inner_w.saturating_sub(PAD * 2),
                style,
            );
        }
    }

    fn paint(
        buf: &mut Buffer,
        x: u16,
        y: u16,
        ch: char,
        style: Style,
        bg: ratatui::style::Color,
    ) {
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_char(ch);
            cell.set_style(style.bg(bg));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morpheus_tui::core::types::MouseModifiers;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum TestAction {
        A,
        B,
        C,
    }

    fn test_menu(anchor: (u16, u16)) -> ContextMenu<TestAction> {
        ContextMenu::new(
            vec![
                ContextMenuItem::new("Alpha", TestAction::A),
                ContextMenuItem::new("Beta beta", TestAction::B),
                ContextMenuItem::new("Delete", TestAction::C).danger().separated(),
            ],
            anchor,
        )
    }

    fn mouse(event_type: MouseEventType, x: u16, y: u16) -> MouseEvent {
        MouseEvent::new(event_type, MouseButton::Left, x, y, MouseModifiers::none())
    }

    #[test]
    fn keyboard_navigation_wraps_and_enter_selects() {
        let mut menu = test_menu((10, 10));
        assert_eq!(menu.handle_key(KeyCode::Up), ContextMenuOutcome::Consumed);
        assert_eq!(menu.selected_action(), Some(TestAction::C));
        assert_eq!(
            menu.handle_key(KeyCode::Enter),
            ContextMenuOutcome::Selected(TestAction::C)
        );
        menu.handle_key(KeyCode::Down);
        assert_eq!(menu.selected_action(), Some(TestAction::A));
        assert_eq!(menu.handle_key(KeyCode::Esc), ContextMenuOutcome::Dismissed);
        assert_eq!(
            menu.handle_key(KeyCode::Char('x')),
            ContextMenuOutcome::Unhandled
        );
    }

    #[test]
    fn the_box_flips_left_and_up_near_the_screen_edges() {
        let screen = Rect::new(0, 0, 40, 12);
        // Bottom-right click: the box must sit fully on screen.
        let menu = test_menu((39, 11));
        let rect = menu.rect(screen);
        assert!(rect.right() <= screen.right());
        assert!(rect.bottom() <= screen.bottom());
        assert_eq!(rect.bottom(), 12, "flipped up, bottom aligns with the row");

        // Top-left click opens downward/rightward from the pointer.
        let menu = test_menu((2, 2));
        let rect = menu.rect(screen);
        assert_eq!((rect.x, rect.y), (2, 2));
    }

    #[test]
    fn mouse_rows_match_the_painted_layout_with_separators() {
        let screen = Rect::new(0, 0, 60, 20);
        let mut menu = test_menu((5, 5));
        let rect = menu.rect(screen);
        // Rows: A at +1, B at +2, separator at +3, Delete at +4.
        assert_eq!(
            menu.handle_mouse(&mouse(MouseEventType::Move, rect.x + 2, rect.y + 4), screen),
            ContextMenuOutcome::Consumed
        );
        assert_eq!(menu.selected_action(), Some(TestAction::C));
        // The separator line is inert.
        menu.handle_mouse(&mouse(MouseEventType::Move, rect.x + 2, rect.y + 3), screen);
        assert_eq!(menu.selected_action(), Some(TestAction::C));
        // A click outside dismisses without selecting.
        assert_eq!(
            menu.handle_mouse(&mouse(MouseEventType::Down, 0, 19), screen),
            ContextMenuOutcome::Dismissed
        );
        // A release on a row selects it.
        assert_eq!(
            menu.handle_mouse(&mouse(MouseEventType::Up, rect.x + 2, rect.y + 2), screen),
            ContextMenuOutcome::Selected(TestAction::B)
        );
    }
}
