//! Geometry and navigation state for the floating right-click menus.
//!
//! The component is CONTENT-AGNOSTIC like its terminal counterpart: it owns
//! the box metrics, the selection and the placement rules, while the caller
//! supplies the items and decides what selecting one means. Keeping this out
//! of the explorer lets any other surface (a tab, a session row) reuse the
//! same box with its own items.
//!
//! Placement follows the editor convention: the box opens with its top-left
//! at the pointer, flips LEFT when it would overflow the right edge and UP
//! when it would overflow the bottom, so it always reads as "on top of the
//! clicked row" even in a corner.

use gpui::{Bounds, Keystroke, Modifiers, Pixels, Point, Size, px};

/// One selectable row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContextMenuItem<T> {
    pub(crate) label: &'static str,
    pub(crate) action: T,
    /// Draw a destructive action in the theme's error color.
    pub(crate) danger: bool,
    /// Rule above this row (the editor convention: destructive/separated
    /// actions sit below a divider).
    pub(crate) separator_before: bool,
}

impl<T> ContextMenuItem<T> {
    pub(crate) const fn new(label: &'static str, action: T) -> Self {
        Self {
            label,
            action,
            danger: false,
            separator_before: false,
        }
    }

    pub(crate) const fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub(crate) const fn separated(mut self) -> Self {
        self.separator_before = true;
        self
    }
}

/// What a key event meant to the owner of the open menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContextMenuOutcome<T> {
    /// The menu consumed the event (navigation).
    Consumed,
    /// Escape closed the menu.
    Dismissed,
    /// The user picked an item.
    Selected(T),
}

/// Box metrics shared by the geometry and the renderer, so a click always
/// lands on the row it looks like it lands on.
pub(crate) const WIDTH: Pixels = px(208.);
pub(crate) const PADDING: Pixels = px(4.);
pub(crate) const ITEM_HEIGHT: Pixels = px(26.);
pub(crate) const SEPARATOR_HEIGHT: Pixels = px(9.);

/// An open, positioned menu. The caller owns it (`Option<ContextMenu<T>>`)
/// and creates a fresh instance for every right-click.
#[derive(Debug, Clone)]
pub(crate) struct ContextMenu<T> {
    items: Vec<ContextMenuItem<T>>,
    selected: usize,
    /// Screen cell of the click that opened the menu.
    anchor: Point<Pixels>,
}

impl<T: Copy> ContextMenu<T> {
    pub(crate) fn new(items: Vec<ContextMenuItem<T>>, anchor: Point<Pixels>) -> Self {
        Self {
            items,
            selected: 0,
            anchor,
        }
    }

    pub(crate) fn items(&self) -> &[ContextMenuItem<T>] {
        &self.items
    }

    pub(crate) fn selected(&self) -> usize {
        self.selected
    }

    pub(crate) fn selected_action(&self) -> Option<T> {
        self.items.get(self.selected).map(|item| item.action)
    }

    /// Point the highlight at `index` (mouse hover).
    pub(crate) fn select(&mut self, index: usize) -> bool {
        if index >= self.items.len() || index == self.selected {
            return false;
        }
        self.selected = index;
        true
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

    /// Keyboard navigation: Up/Down (and k/j) move, Enter picks, Esc closes.
    /// Returns `None` for a key the menu does not use.
    pub(crate) fn handle_key(&mut self, key: &Keystroke) -> Option<ContextMenuOutcome<T>> {
        if key.modifiers != Modifiers::none() {
            return None;
        }
        match key.key.as_str() {
            "up" | "k" => {
                self.select_prev();
                Some(ContextMenuOutcome::Consumed)
            }
            "down" | "j" => {
                self.select_next();
                Some(ContextMenuOutcome::Consumed)
            }
            "enter" => self
                .selected_action()
                .map_or(Some(ContextMenuOutcome::Consumed), |action| {
                    Some(ContextMenuOutcome::Selected(action))
                }),
            "escape" => Some(ContextMenuOutcome::Dismissed),
            _ => None,
        }
    }

    /// The height of the box for the current items, separators included.
    pub(crate) fn height(&self) -> Pixels {
        let separators = self
            .items
            .iter()
            .filter(|item| item.separator_before)
            .count() as f32;
        PADDING * 2. + ITEM_HEIGHT * self.items.len() + SEPARATOR_HEIGHT * separators
    }

    /// The box rectangle for the current viewport, anchored at the click and
    /// flipped/clamped to stay fully visible.
    pub(crate) fn bounds(&self, viewport: Size<Pixels>) -> Bounds<Pixels> {
        let width = WIDTH.min(viewport.width);
        let height = self.height().min(viewport.height);

        let mut x = self.anchor.x;
        if x + width > viewport.width {
            x = self.anchor.x - width;
        }
        let x = x.max(px(0.)).min(viewport.width - width);

        // VS Code/Zed flip the box ABOVE the cursor when the rows below do
        // not fit; the box's bottom then aligns with the clicked row.
        let mut y = self.anchor.y;
        if y + height > viewport.height {
            y = self.anchor.y - height + ITEM_HEIGHT;
        }
        let y = y.max(px(0.)).min(viewport.height - height);

        Bounds {
            origin: Point { x, y },
            size: Size { width, height },
        }
    }

    /// Top offset (inside the box) of item `index`, or `None` when it is not
    /// drawn (empty menu).
    #[cfg(test)]
    pub(crate) fn row_offset(&self, index: usize) -> Option<Pixels> {
        if index >= self.items.len() {
            return None;
        }
        let mut offset = PADDING;
        for item in &self.items[..index] {
            offset += ITEM_HEIGHT;
            if item.separator_before {
                offset += SEPARATOR_HEIGHT;
            }
        }
        if self.items[index].separator_before {
            offset += SEPARATOR_HEIGHT;
        }
        Some(offset)
    }

    /// The item whose row covers `y`, expressed in window coordinates.
    #[cfg(test)]
    pub(crate) fn row_at(&self, bounds: Bounds<Pixels>, y: Pixels) -> Option<usize> {
        (0..self.items.len()).find(|&index| {
            let top = bounds.origin.y + self.row_offset(index).unwrap_or_default();
            y >= top && y < top + ITEM_HEIGHT
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum TestAction {
        A,
        B,
        C,
    }

    fn test_menu(anchor: Point<Pixels>) -> ContextMenu<TestAction> {
        ContextMenu::new(
            vec![
                ContextMenuItem::new("Alpha", TestAction::A),
                ContextMenuItem::new("Beta beta", TestAction::B),
                ContextMenuItem::new("Delete", TestAction::C)
                    .danger()
                    .separated(),
            ],
            anchor,
        )
    }

    fn key(key: &str) -> Keystroke {
        Keystroke {
            modifiers: Modifiers::none(),
            key: key.into(),
            key_char: None,
        }
    }

    #[test]
    fn keyboard_navigation_wraps_and_enter_selects() {
        let mut menu = test_menu(Point {
            x: px(10.),
            y: px(10.),
        });
        assert_eq!(
            menu.handle_key(&key("up")),
            Some(ContextMenuOutcome::Consumed)
        );
        assert_eq!(menu.selected_action(), Some(TestAction::C));
        assert_eq!(
            menu.handle_key(&key("enter")),
            Some(ContextMenuOutcome::Selected(TestAction::C))
        );
        menu.handle_key(&key("down"));
        assert_eq!(menu.selected_action(), Some(TestAction::A));
        assert_eq!(
            menu.handle_key(&key("escape")),
            Some(ContextMenuOutcome::Dismissed)
        );
        assert_eq!(menu.handle_key(&key("x")), None);
    }

    #[test]
    fn the_box_flips_left_and_up_near_the_screen_edges() {
        let viewport = Size {
            width: px(320.),
            height: px(240.),
        };
        let far = Point {
            x: px(319.),
            y: px(239.),
        };
        let bounds = test_menu(far).bounds(viewport);
        assert!(bounds.origin.x >= px(0.));
        assert!(bounds.origin.x + bounds.size.width <= viewport.width);
        assert!(bounds.origin.y >= px(0.));
        assert!(bounds.origin.y + bounds.size.height <= viewport.height);

        let near = Point {
            x: px(20.),
            y: px(20.),
        };
        let bounds = test_menu(near).bounds(viewport);
        assert_eq!(bounds.origin.x, px(20.));
        assert_eq!(bounds.origin.y, px(20.));
    }

    #[test]
    fn rows_account_for_the_separator() {
        let menu = test_menu(Point {
            x: px(0.),
            y: px(0.),
        });
        assert_eq!(menu.row_offset(0), Some(PADDING));
        assert_eq!(menu.row_offset(1), Some(PADDING + ITEM_HEIGHT));
        assert_eq!(
            menu.row_offset(2),
            Some(PADDING + ITEM_HEIGHT * 2. + SEPARATOR_HEIGHT)
        );
        assert_eq!(menu.row_offset(3), None);
        let viewport = Size {
            width: px(320.),
            height: px(240.),
        };
        let bounds = menu.bounds(viewport);
        let row = bounds.origin.y + PADDING + ITEM_HEIGHT * 2. + SEPARATOR_HEIGHT;
        assert_eq!(menu.row_at(bounds, row + px(2.)), Some(2));
        assert_eq!(
            menu.row_at(bounds, bounds.origin.y + PADDING + ITEM_HEIGHT * 2.),
            None,
            "the separator is inert"
        );
    }
}
