use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui::{
    AnyElement, App, Bounds, Element, GlobalElementId, Hitbox, HitboxBehavior, InputEvent,
    InspectorElementId, IntoElement, LayoutId, ListState, MouseButton, MouseDownEvent,
    MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels, SharedString, TextLayout, Window, px,
};
use gpui_base::{AutoScroll, TextSelection, TextSelectionRegistration};

use super::{State, reading_order};

type Runs = HashMap<GlobalElementId, Run>;

thread_local! {
    // GPUI lays out and prepaints the visible rows synchronously.
    static CURRENT: RefCell<Option<ListSelection>> = const { RefCell::new(None) };
}

#[derive(Clone, Default)]
pub(crate) struct ListSelection(Rc<RefCell<Selection>>);

#[derive(Default)]
struct Selection {
    runs: Runs,
    seen: Runs,
    offset: Pixels,
    viewport: Bounds<Pixels>,
    pressed: bool,
    movement: Option<MouseMoveEvent>,
    retarget: bool,
}

struct Run {
    state: Rc<State>,
    bounds: Bounds<Pixels>,
    layout: TextLayout,
    text: SharedString,
}

pub(super) fn retained_state(id: &GlobalElementId) -> Option<Rc<State>> {
    CURRENT.with_borrow(|active| Some(active.as_ref()?.0.borrow().runs.get(id)?.state.clone()))
}

pub(super) fn record(
    id: &GlobalElementId,
    state: &Rc<State>,
    layout: &TextLayout,
    text: SharedString,
    hitbox: &Hitbox,
    cx: &mut App,
) -> Hitbox {
    let mut hitbox = hitbox.clone();
    CURRENT.with_borrow(|active| {
        let Some(active) = active else { return };
        if !state.copies_offscreen.replace(true) {
            let text = state.copy_text.clone();
            state
                .selection
                .copy_with(move |_| text.borrow().clone(), cx);
        }
        let mut selection = active.0.borrow_mut();
        selection.seen.insert(
            id.clone(),
            Run {
                state: state.clone(),
                bounds: hitbox.bounds,
                layout: layout.clone(),
                text,
            },
        );
        // The list owns vertical drag scrolling. Leave any inner scroll
        // container's own edges available to the selection layer.
        let mask = &mut hitbox.content_mask.bounds;
        let mut top = mask.origin;
        let mut bottom = mask.bottom_right();
        if top.y <= selection.viewport.top() {
            top.y = px(-1e7);
        }
        if bottom.y >= selection.viewport.bottom() {
            bottom.y = px(1e7);
        }
        *mask = Bounds::from_corners(top, bottom);
    });
    hitbox
}

impl ListSelection {
    pub(crate) fn wrap(&self, list: ListState, child: impl IntoElement) -> impl IntoElement {
        ListElement {
            child: child.into_any_element(),
            selection: self.clone(),
            list,
        }
    }

    fn finish_frame(&self, list: &ListState, window: &mut Window, cx: &mut App) {
        let mut selection = self.0.borrow_mut();
        let offset = list.scroll_px_offset_for_scrollbar().y;
        let mut seen = std::mem::take(&mut selection.seen);
        // Unmeasured rows may acquire heights during layout. Prefer the
        // movement of a visible run over the scrollbar estimate.
        let dy = if offset == selection.offset {
            px(0.)
        } else {
            seen.iter()
                .find_map(|(id, run)| Some(run.bounds.top() - selection.runs.get(id)?.bounds.top()))
                .unwrap_or(offset - selection.offset)
        };
        selection.offset = offset;

        // An endpoint normally disappears when the virtual list drops its
        // row. Keep selected runs registered until the window clears them.
        let mut hidden = Vec::new();
        for (id, mut run) in selection.runs.drain() {
            if seen.contains_key(&id) || run.state.selection.snapshot(cx).is_none() {
                continue;
            }
            run.bounds.origin.y += dy;
            let mut hitbox = window.insert_hitbox(
                Bounds::new(gpui::point(px(-1.), px(-1.)), Default::default()),
                HitboxBehavior::Normal,
            );
            hitbox.content_mask.bounds =
                Bounds::from_corners(gpui::point(px(0.), px(-1e7)), gpui::point(px(1e7), px(1e7)));
            let registration = TextSelectionRegistration::new(hitbox, run.bounds)
                .with_document_order(reading_order(run.bounds.origin))
                .with_rendered_element(&run.state.selection, window, cx);
            run.state.selection.register(registration, window, cx);
            hidden.push(id.clone());
            seen.insert(id, run);
        }
        selection.runs = seen;
        if !hidden.is_empty() {
            let selection = self.clone();
            window.defer(cx, move |_, cx| {
                let selection = selection.0.borrow();
                for id in hidden {
                    if let Some(run) = selection.runs.get(&id) {
                        run.update_copy(cx);
                    }
                }
            });
        }
    }

    fn scroll_tick(&self, list: &ListState, window: &mut Window, cx: &mut App) {
        let selection = self.0.borrow();
        if !selection.pressed || !TextSelection::has_selection(window, cx) {
            return;
        }
        let Some(delta) = selection
            .movement
            .as_ref()
            .and_then(|event| AutoScroll::compute_delta(event.position.y, selection.viewport))
        else {
            return;
        };
        drop(selection);
        if delta > px(0.) && list.is_scrolled_to_end() == Some(true) {
            return;
        }
        let previous = list.logical_scroll_top();
        list.scroll_by(delta);
        if list.logical_scroll_top() != previous {
            self.0.borrow_mut().retarget = true;
            window.refresh();
        }
    }
}

impl Run {
    fn update_copy(&self, cx: &App) {
        let mut copy = self.state.copy_text.borrow_mut();
        copy.clear();
        let Some(points) = self
            .state
            .selection
            .snapshot(cx)
            .and_then(|s| s.window_points())
        else {
            return;
        };
        let offset = self.layout.bounds().origin - self.bounds.origin;
        let index = |position| {
            self.layout
                .index_for_position(position + offset)
                .unwrap_or_else(|index| index)
        };
        let (a, b) = (index(points.anchor()), index(points.cursor()));
        if let Some(text) = self.text.get(a.min(b)..a.max(b)) {
            copy.push_str(text);
        }
    }
}

struct ListElement {
    child: AnyElement,
    selection: ListSelection,
    list: ListState,
}

impl Element for ListElement {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        self.selection.0.borrow_mut().viewport = bounds;
        let previous = CURRENT.replace(Some(self.selection.clone()));
        self.child.prepaint(window, cx);
        CURRENT.set(previous);
        self.selection.finish_frame(&self.list, window, cx);

        let mut selection = self.selection.0.borrow_mut();
        if std::mem::take(&mut selection.retarget)
            && let Some(event) = selection.movement.clone()
        {
            let selection = self.selection.clone();
            window.defer(cx, move |window, cx| {
                if selection.0.borrow().pressed {
                    window.dispatch_event(event.to_platform_input(), cx);
                }
            });
        }
        hitbox
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);

        let selection = self.selection.clone();
        let hitbox = hitbox.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase.bubble() && event.button == MouseButton::Left {
                let mut selection = selection.0.borrow_mut();
                selection.pressed = hitbox.is_hovered(window)
                    && TextSelection::is_selectable_at(event.position, window, cx);
                selection.movement = None;
            }
        });

        let selection = self.selection.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
            if phase.bubble() {
                let mut selection = selection.0.borrow_mut();
                selection.pressed &= event.pressed_button == Some(MouseButton::Left);
                if selection.pressed {
                    selection.movement = Some(event.clone());
                    window.refresh();
                }
            }
        });

        let selection = self.selection.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, _| {
            if phase.capture() && event.button == MouseButton::Left {
                selection.0.borrow_mut().pressed = false;
            }
        });
        let selection = self.selection.clone();
        window.on_mouse_event(move |_: &MouseExitEvent, phase, _, _| {
            if phase.capture() {
                selection.0.borrow_mut().pressed = false;
            }
        });

        if !self.selection.0.borrow().pressed {
            return;
        }
        let list = self.list.clone();
        let selection = Rc::downgrade(&self.selection.0);
        window.on_next_frame(move |window, cx| {
            if let Some(selection) = selection.upgrade() {
                ListSelection(selection).scroll_tick(&list, window, cx);
            }
        });
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use gpui::{
        AnyWindowHandle, Context, ListAlignment, Render, WindowBounds, WindowOptions, div, list,
        point, prelude::*, size,
    };
    use gpui_base::TextSelectionLayer;
    use std::panic::{self, AssertUnwindSafe};

    #[test]
    #[ignore = "requires a graphical display"]
    fn drag_scrolls_past_the_virtualized_anchor_and_keeps_the_selected_text() {
        struct Fixture(ListSelection, ListState);

        impl Render for Fixture {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let theme = crate::theme::morpheus();
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .child(TextSelectionLayer)
                    .child(
                        self.0.wrap(
                            self.1.clone(),
                            list(self.1.clone(), move |index, _, _| {
                                div()
                                    .h(px(26.))
                                    .child(super::super::Text::new(
                                        &theme,
                                        ("line", index),
                                        format!("Row {index}"),
                                    ))
                                    .into_any_element()
                            })
                            .flex_1(),
                        ),
                    )
            }
        }

        let result = Rc::new(RefCell::new(None));
        let outcome = result.clone();
        gpui_platform::application().run(move |cx| {
            let list = ListState::new(80, ListAlignment::Top, px(360.));
            let selection = ListSelection::default();
            let fixture = (selection.clone(), list.clone());
            let pending = cx.open_window(
                WindowOptions {
                    focus: false,
                    show: false,
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(480.), px(300.)),
                    ))),
                    ..Default::default()
                },
                |_, cx| cx.new(|_| Fixture(fixture.0, fixture.1)),
            );
            cx.spawn(async move |cx| {
                let window = AnyWindowHandle::from(pending.await.unwrap());
                let result = panic::catch_unwind(AssertUnwindSafe(|| {
                    let end = window
                        .update(cx, |_, window, cx| {
                            window.draw(cx).clear(cx);
                            let viewport = list.viewport_bounds();
                            let first = list.bounds_for_item(0).unwrap();
                            let end = point(viewport.right() - px(4.), viewport.bottom() - px(3.));
                            window.dispatch_event(
                                MouseDownEvent {
                                    button: MouseButton::Left,
                                    position: point(first.left() + px(0.5), first.top() + px(8.)),
                                    click_count: 1,
                                    ..Default::default()
                                }
                                .to_platform_input(),
                                cx,
                            );
                            window.dispatch_event(
                                MouseMoveEvent {
                                    position: end,
                                    pressed_button: Some(MouseButton::Left),
                                    ..Default::default()
                                }
                                .to_platform_input(),
                                cx,
                            );
                            window.draw(cx).clear(cx);
                            assert!(
                                selection.0.borrow().pressed,
                                "press missed text at {first:?}"
                            );
                            assert!(
                                TextSelection::has_selection(window, cx),
                                "selection missed {viewport:?}"
                            );
                            end
                        })
                        .unwrap();
                    for _ in 0..40 {
                        window
                            .update(cx, |_, window, cx| {
                                selection.scroll_tick(&list, window, cx);
                                window.draw(cx).clear(cx);
                            })
                            .unwrap();
                    }
                    let top = list.logical_scroll_top();
                    assert!(top.item_ix > 3, "list stayed at {top:?}");
                    window
                        .update(cx, |_, window, cx| {
                            window.dispatch_event(
                                MouseUpEvent {
                                    button: MouseButton::Left,
                                    position: end,
                                    click_count: 1,
                                    ..Default::default()
                                }
                                .to_platform_input(),
                                cx,
                            );
                            window.draw(cx).clear(cx);
                            let text = TextSelection::selected_text(window, cx);
                            assert!(text.starts_with("Row 0\nRow 1\n"), "{text:?}");
                            assert!(text.contains("\nRow 15\n"), "{text:?}");
                            selection.scroll_tick(&list, window, cx);
                            assert_eq!(list.logical_scroll_top(), top);
                        })
                        .unwrap();
                }));
                *outcome.borrow_mut() = Some(result);
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        if let Err(error) = result
            .borrow_mut()
            .take()
            .expect("graphical test did not run")
        {
            panic::resume_unwind(error);
        }
    }
}
