use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    App, ClickEvent, FontWeight, MouseButton, Pixels, ScrollStrategy, UniformListScrollHandle,
    Window, div, prelude::*, px, uniform_list,
};
use morpheus::{ModelEntry, models::matches_filter};

use crate::{component::spinner::spinner, theme::Theme};

const ROW_HEIGHT: Pixels = px(44.);

pub(crate) struct ModelPicker {
    models: Vec<ModelEntry>,
    current: Option<ModelEntry>,
    selected: usize,
    loading: bool,
    /// Provider configuration (endpoints) the cached catalog and any in-flight
    /// request belong to. A different configuration must never display or
    /// select models discovered for the previous one.
    config: Option<String>,
    /// Monotonic id of the in-flight discovery. A completion carrying an
    /// older id is discarded.
    request: u64,
    /// The model under the pointer at mouse-down. A release only selects it
    /// when the row still shows that same model.
    pressed: Rc<RefCell<Option<ModelEntry>>>,
    scroll: UniformListScrollHandle,
}

impl Default for ModelPicker {
    fn default() -> Self {
        Self {
            models: vec![auto_model()],
            current: None,
            selected: 0,
            loading: false,
            config: None,
            request: 0,
            pressed: Rc::default(),
            scroll: UniformListScrollHandle::new(),
        }
    }
}

impl ModelPicker {
    /// Open the picker for `current` under the provider configuration `config`.
    ///
    /// Returns the discovery request id when a fetch must start. A catalog (or
    /// a request) discovered for the SAME configuration is reused; switching
    /// configuration drops it and invalidates the in-flight request.
    pub(crate) fn open(&mut self, current: Option<ModelEntry>, config: &str) -> Option<u64> {
        self.current = current;
        self.pressed.borrow_mut().take();
        self.select_current("");
        if self.config.as_deref() == Some(config) {
            return None;
        }
        self.config = Some(config.to_owned());
        self.models.truncate(1);
        self.selected = 0;
        self.request += 1;
        self.loading = true;
        Some(self.request)
    }

    pub(crate) fn loaded(&mut self, models: Vec<ModelEntry>, query: &str, request: u64) {
        if request != self.request {
            // A completion from a configuration the picker already left.
            return;
        }
        let previously_selected = self.selected(query).cloned();
        let first_load = self.models.len() == 1 && self.selected == 0;
        self.pressed.borrow_mut().take();
        self.loading = false;
        self.models.truncate(1);
        self.models.extend(models);
        if first_load && query.is_empty() {
            self.select_current(query);
        } else {
            let index = self.index_of(previously_selected.as_ref(), query);
            self.select(index);
        }
    }

    fn matches<'a>(&'a self, query: &'a str) -> impl Iterator<Item = &'a ModelEntry> + 'a {
        self.models
            .iter()
            .filter(move |entry| matches_filter(entry, query.trim()))
    }

    fn index_of(&self, model: Option<&ModelEntry>, query: &str) -> usize {
        model
            .and_then(|model| {
                self.matches(query)
                    .position(|entry| same_model(entry, model))
            })
            .unwrap_or(0)
    }

    fn select_current(&mut self, query: &str) {
        let index = self.index_of(self.current.as_ref(), query);
        self.select(index);
    }

    pub(crate) fn select(&mut self, index: usize) {
        self.selected = index;
        self.scroll.scroll_to_item(index, ScrollStrategy::Top);
    }

    pub(crate) fn selected<'a>(&'a self, query: &'a str) -> Option<&'a ModelEntry> {
        self.matches(query).nth(self.selected)
    }

    pub(crate) fn navigate(&mut self, query: &str, down: bool) {
        let count = self.matches(query).count();
        if count > 0 {
            self.selected = (self.selected + if down { 1 } else { count - 1 }) % count;
            self.scroll
                .scroll_to_item(self.selected, ScrollStrategy::Top);
        }
    }

    pub(crate) fn render<F>(
        &self,
        theme: Theme,
        query: &str,
        input: impl IntoElement,
        height: Pixels,
        on_pick: F,
    ) -> impl IntoElement
    where
        F: Fn(ModelEntry, &ClickEvent, &mut Window, &mut App) + Clone + 'static,
    {
        let choices: Vec<_> = self.matches(query).cloned().collect();
        let selected = self.selected;
        let pressed = self.pressed.clone();
        let current = self.current.clone();
        let loading = self.loading;
        let status = if choices.is_empty() {
            "No models match this search."
        } else if self.models.len() == 1 {
            "No provider models are available."
        } else {
            "↑ ↓ to navigate · Enter to select"
        };
        let list_height = (ROW_HEIGHT * choices.len()).min(height.max(ROW_HEIGHT));

        div()
            .id("model-picker")
            .flex()
            .flex_col()
            .w_full()
            .min_h_0()
            .min_w_0()
            .p(px(10.))
            .rounded(px(14.))
            .bg(theme.menu)
            .border_1()
            .border_color(theme.menu_border)
            .shadow_md()
            .block_mouse_except_scroll()
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .justify_between()
                    .items_center()
                    .px(px(3.))
                    .mb(px(8.))
                    .text_color(theme.text)
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Choose a model")
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.muted)
                            .child("Esc"),
                    ),
            )
            .child(input)
            .when(!choices.is_empty(), |panel| {
                panel.child(
                    uniform_list("available-models", choices.len(), move |range, _, _| {
                        range
                            .map(|index| {
                                let entry = choices[index].clone();
                                let on_pick = on_pick.clone();
                                let pressed = pressed.clone();
                                let active = current
                                    .as_ref()
                                    .is_some_and(|current| same_model(current, &entry));
                                let provider = if entry.provider.is_empty() {
                                    "Fallback routing".to_owned()
                                } else {
                                    entry.provider.clone()
                                };
                                div()
                                    .id(index)
                                    .w_full()
                                    .h(ROW_HEIGHT)
                                    .px(px(9.))
                                    .flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .cursor_pointer()
                                    .rounded(px(7.))
                                    .hover(move |style| style.bg(theme.hover))
                                    .when(index == selected, |row| row.bg(theme.selected))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(13.))
                                                    .line_height(px(18.))
                                                    .text_color(theme.text)
                                                    .child(entry.model.clone()),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(11.))
                                                    .line_height(px(15.))
                                                    .text_color(theme.muted)
                                                    .child(provider),
                                            ),
                                    )
                                    .when(active, |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(11.))
                                                .text_color(theme.muted)
                                                .child("Current"),
                                        )
                                    })
                                    .on_mouse_down(MouseButton::Left, {
                                        let pressed = pressed.clone();
                                        let entry = entry.clone();
                                        move |_, _, _| *pressed.borrow_mut() = Some(entry.clone())
                                    })
                                    .on_click(move |event, window, cx| {
                                        let down = pressed.borrow_mut().take();
                                        if release_selects(
                                            down.as_ref(),
                                            &entry,
                                            event.is_keyboard(),
                                        ) {
                                            on_pick(entry.clone(), event, window, cx)
                                        }
                                    })
                            })
                            .collect()
                    })
                    .mt(px(6.))
                    .w_full()
                    .min_h(ROW_HEIGHT)
                    .h(list_height)
                    .track_scroll(&self.scroll),
                )
            })
            .child(
                div()
                    .flex_shrink_0()
                    .pt(px(8.))
                    .px(px(3.))
                    .when(loading, |row| {
                        row.flex().items_center().child(spinner(theme.muted, 14.))
                    })
                    .when(!loading, |row| {
                        row.text_size(px(11.)).text_color(theme.muted).child(status)
                    }),
            )
    }
}

fn same_model(left: &ModelEntry, right: &ModelEntry) -> bool {
    left.provider == right.provider && left.model == right.model
}

/// Whether a release may select `entry`: a mouse press is tied to the model
/// that was under the pointer at mouse-down, so a catalog refresh or filter
/// change between press and release cannot dispatch the model that merely
/// occupies the row now. Keyboard activation has no press and stays valid.
fn release_selects(pressed: Option<&ModelEntry>, entry: &ModelEntry, keyboard: bool) -> bool {
    keyboard || pressed.is_some_and(|pressed| same_model(pressed, entry))
}

fn auto_model() -> ModelEntry {
    ModelEntry {
        provider: String::new(),
        model: "auto".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(provider: &str, name: &str) -> ModelEntry {
        ModelEntry {
            provider: provider.into(),
            model: name.into(),
        }
    }

    #[test]
    fn release_selects_only_the_pressed_model() {
        let pressed = model("openai", "gpt-4");
        assert!(release_selects(Some(&pressed), &pressed, false));
        assert!(!release_selects(
            Some(&pressed),
            &model("openai", "gpt-4o"),
            false
        ));
        assert!(!release_selects(None, &pressed, false));
        // Keyboard activation has no mouse press.
        assert!(release_selects(None, &pressed, true));
    }

    #[test]
    fn discovery_is_scoped_to_the_provider_configuration() {
        let mut picker = ModelPicker::default();
        let first = picker.open(None, "a=http://one").expect("first fetch");
        picker.loaded(vec![model("a", "m1")], "", first);

        // Same configuration: the cached catalog is reused, no new request.
        assert_eq!(picker.open(None, "a=http://one"), None);
        assert_eq!(picker.models.len(), 2);

        // A different endpoint starts a fresh request and drops the old rows.
        let second = picker.open(None, "a=http://two").expect("new fetch");
        assert!(second > first);
        assert_eq!(picker.models.len(), 1, "old catalog must be discarded");

        // A late completion from the old configuration is ignored.
        picker.loaded(vec![model("a", "stale")], "", first);
        assert!(!picker.models.iter().any(|entry| entry.model == "stale"));

        // The current completion is applied.
        picker.loaded(vec![model("a", "fresh")], "", second);
        assert!(picker.models.iter().any(|entry| entry.model == "fresh"));
    }
}
