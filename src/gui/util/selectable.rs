use std::{cell::Cell, ops::Range, rc::Rc};

use gpui::{
    App, Bounds, CursorStyle, Element, ElementId, GlobalElementId, HighlightStyle, Hitbox,
    HitboxBehavior, Hsla, InspectorElementId, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, SharedString, StyledText, Subscription,
    TextLayout, Window, fill, point,
};
use gpui_base::{TextSelection, TextSelectionHandle, TextSelectionRegistration, TextSelectionRun};

use crate::theme::Theme;

mod list;
pub(crate) use list::ListSelection;

pub(crate) type Links = Rc<Vec<(Range<usize>, String)>>;

/// A styled run that uses the same layout for drawing, selection and links.
pub(crate) struct Text {
    id: ElementId,
    source: SharedString,
    styled: StyledText,
    color: Hsla,
    links: Links,
}

impl Text {
    pub(crate) fn new(
        theme: &Theme,
        id: impl Into<ElementId>,
        source: impl Into<SharedString>,
    ) -> Self {
        let source = source.into();
        Self {
            id: id.into(),
            styled: StyledText::new(source.clone()),
            source,
            color: theme.selection,
            links: Rc::default(),
        }
    }

    pub(crate) fn highlights(
        mut self,
        highlights: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    ) -> Self {
        self.styled = self.styled.with_highlights(highlights);
        self
    }

    pub(crate) fn links(mut self, links: Links) -> Self {
        self.links = links;
        self
    }

    pub(crate) fn layout(&self) -> &TextLayout {
        self.styled.layout()
    }
}

pub(crate) struct State {
    selection: TextSelectionHandle,
    _refresh: Subscription,
    link_press: Rc<Cell<Option<(usize, Point<Pixels>)>>>,
    copy_text: Rc<std::cell::RefCell<String>>,
    copies_offscreen: Cell<bool>,
}

impl Element for Text {
    type RequestLayoutState = Rc<State>;
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let retained = list::retained_state(id.unwrap());
        let state = window.with_element_state(id.unwrap(), |state, window| {
            let state = retained.or(state);
            let state: Rc<State> = state.unwrap_or_else(|| {
                let selection = TextSelectionHandle::new("", cx);
                Rc::new(State {
                    _refresh: selection.refresh_window_on_change(window, cx),
                    selection,
                    link_press: Rc::default(),
                    copy_text: Rc::default(),
                    copies_offscreen: Cell::default(),
                })
            });
            (state.clone(), state)
        });
        let (layout, ()) = self.styled.request_layout(id, inspector, window, cx);
        (layout, state)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        self.styled
            .prepaint(id, inspector, bounds, &mut (), window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let visible = bounds.intersect(&window.content_mask().bounds);
        let managed_hitbox = list::record(
            id.unwrap(),
            state,
            self.layout(),
            self.displayed_text(),
            &hitbox,
            cx,
        );
        let registration = TextSelectionRegistration::new(managed_hitbox, bounds)
            .with_text_bounds(vec![visible])
            .with_document_order(reading_order(visible.origin))
            .with_rendered_element(&state.selection, window, cx);
        state.selection.register(registration, window, cx);
        hitbox
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.layout();
        let text = self.displayed_text();
        let run = TextSelectionRun::new(text.clone(), layout.clone(), bounds);
        let selection = state.selection.update_runs(&[run], cx);
        if state.copies_offscreen.get() {
            let mut copy = state.copy_text.borrow_mut();
            copy.clear();
            if let Some(range) = selection.ranges()[0].as_ref() {
                copy.push_str(&text[range.clone()]);
            }
        }
        if let Some(range) = selection.ranges()[0].as_ref() {
            let _ = layout.paint_background(window, cx);
            paint_selection(layout, range.clone(), self.color, window);
            let _ = layout.paint_foreground(window, cx);
        } else {
            self.styled
                .paint(id, inspector, bounds, &mut (), &mut (), window, cx);
        }

        if self.links.is_empty() {
            window.set_cursor_style(CursorStyle::IBeam, hitbox);
        } else {
            self.paint_links(state, hitbox, window);
        }
    }
}

impl Text {
    fn displayed_text(&self) -> SharedString {
        if self.layout().len() == self.source.len() {
            self.source.clone()
        } else {
            // A truncated preview must project offsets onto its displayed text.
            self.layout().text().into()
        }
    }

    fn paint_links(&self, state: &State, hitbox: &Hitbox, window: &mut Window) {
        let layout = self.layout().clone();
        let links = self.links.clone();
        let link_at = move |position| {
            let index = layout.index_for_position(position).ok()?;
            links.iter().position(|(range, _)| range.contains(&index))
        };
        let link_hovered = link_at(window.mouse_position()).is_some();
        let cursor = if link_hovered {
            CursorStyle::PointingHand
        } else {
            CursorStyle::IBeam
        };
        window.set_cursor_style(cursor, hitbox);

        let press = state.link_press.clone();
        let hit = hitbox.clone();
        let down_link = link_at.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, _| {
            if phase.bubble() && event.button == MouseButton::Left {
                press.set(
                    (event.click_count == 1 && !event.modifiers.shift && hit.is_hovered(window))
                        .then(|| down_link(event.position).map(|index| (index, event.position)))
                        .flatten(),
                );
            }
        });

        let press = state.link_press.clone();
        let hit = hitbox.clone();
        let hover_link = link_at.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
            // Match GPUI's drag threshold for clickable elements.
            if phase.capture()
                && press.get().is_some_and(|(_, start)| {
                    event.pressed_button != Some(MouseButton::Left)
                        || (event.position - start).magnitude() > 2.
                })
            {
                press.set(None);
            }
            if phase.bubble()
                && hit.is_hovered(window)
                && hover_link(event.position).is_some() != link_hovered
            {
                window.refresh();
            }
        });

        let press = state.link_press.clone();
        let hit = hitbox.clone();
        let links = self.links.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase.bubble()
                && event.button == MouseButton::Left
                && let Some((index, _)) = press.take()
                && hit.is_hovered(window)
                && link_at(event.position) == Some(index)
                && !TextSelection::has_selection(window, cx)
            {
                cx.open_url(&links[index].1);
            }
        });
    }
}

// Selection spans separate GPUI elements. Use their rendered reading order
// so a single copy across cards and nested scroll areas keeps the line order.
fn reading_order(origin: Point<Pixels>) -> u64 {
    fn ordered_bits(value: Pixels) -> u64 {
        let bits = f32::from(value).to_bits();
        u64::from(if bits >> 31 == 0 {
            bits ^ (1 << 31)
        } else {
            !bits
        })
    }
    (ordered_bits(origin.y) << 32) | ordered_bits(origin.x)
}

fn paint_selection(layout: &TextLayout, range: Range<usize>, color: Hsla, window: &mut Window) {
    let (Some(start), Some(end)) = (
        layout.position_for_index(range.start),
        layout.position_for_index(range.end),
    ) else {
        return;
    };
    let height = layout.line_height();
    let bounds = layout.bounds();
    let mut paint = |origin, corner| {
        let bounds = Bounds::from_corners(origin, corner);
        if !bounds.is_empty() {
            window.paint_quad(fill(bounds, color));
        }
    };
    if start.y == end.y {
        paint(start, point(end.x, end.y + height));
    } else {
        paint(start, point(bounds.right(), start.y + height));
        if end.y > start.y + height {
            paint(
                point(bounds.left(), start.y + height),
                point(bounds.right(), end.y),
            );
        }
        paint(point(bounds.left(), end.y), point(end.x, end.y + height));
    }
}
