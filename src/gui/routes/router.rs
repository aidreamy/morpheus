use std::time::Duration;

use gpui::{Context, Entity, EventEmitter, Window, div, prelude::*, px, uniform_list};
use morpheus::{
    ModelEntry,
    assembly::{agent_runtime, config::AgentConfig},
    fallback,
    models::{active_providers, list_models, matches_filter},
    setup::{FallbackEntry, Setup},
};

use super::{
    Saved, activate, activate_weak, button, content, handle_tab, message, row, section,
    titled_section,
};
use crate::component::prompt::{Prompt, Submitted};
use crate::theme;

/// The candidate list the router renders: entries matching the filter that
/// are not already in the active chain. Both the rendered list and the Enter
/// submission use it, so a keystroke can never add a model the list hid.
fn visible_matches<'a>(
    models: &'a [ModelEntry],
    entries: &'a [FallbackEntry],
    query: &'a str,
) -> impl Iterator<Item = &'a ModelEntry> + 'a {
    models
        .iter()
        .filter(move |entry| matches_filter(entry, query.trim()))
        .filter(move |model| {
            !entries
                .iter()
                .any(|entry| entry.provider == model.provider && entry.model == model.model)
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Chain {
    Auto,
    Summary,
}

pub(crate) struct Router {
    setup: Setup,
    chain: Chain,
    filter: Entity<Prompt>,
    models: Vec<ModelEntry>,
    loading: bool,
    feedback: Option<String>,
    dirty_auto: bool,
    dirty_summary: bool,
}

impl EventEmitter<Saved> for Router {}

impl Router {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let mut setup = Setup::load();
        setup.routing.fallbacks = fallback::load_fallbacks(&setup);
        let base_urls = AgentConfig::from_setup(&setup, "").local_base_urls;
        let filter = cx.new(|cx| Prompt::field("Filter models", String::new(), false, cx));
        cx.observe(&filter, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&filter, |router, _, Submitted(query, _), cx| {
            // Enter must target the same list the view shows: models already
            // in the active chain are excluded from it, so they can never be
            // "the only visible candidate".
            let matches: Vec<_> =
                visible_matches(&router.models, router.entries(), query.trim()).collect();
            if let [entry] = matches.as_slice() {
                router.add((*entry).clone(), cx);
            }
        })
        .detach();

        let worker = agent_runtime().spawn(async move {
            list_models(
                active_providers(&base_urls),
                &base_urls,
                Some(Duration::from_secs(6)),
            )
            .await
        });
        cx.spawn(async move |router, cx| {
            let models = worker.await.unwrap_or_default();
            let _ = router.update(cx, |router, cx| {
                router.models = models;
                router.loading = false;
                cx.notify();
            });
        })
        .detach();
        Self {
            setup,
            chain: Chain::Auto,
            filter,
            models: Vec::new(),
            loading: true,
            feedback: None,
            dirty_auto: false,
            dirty_summary: false,
        }
    }

    pub(crate) fn focus_handle(&self, cx: &gpui::App) -> gpui::FocusHandle {
        self.filter.read(cx).focus_handle(cx)
    }

    fn entries(&self) -> &[FallbackEntry] {
        match self.chain {
            Chain::Auto => &self.setup.routing.fallbacks,
            Chain::Summary => &self.setup.routing.summarization_models,
        }
    }

    fn entries_mut(&mut self) -> &mut Vec<FallbackEntry> {
        match self.chain {
            Chain::Auto => &mut self.setup.routing.fallbacks,
            Chain::Summary => &mut self.setup.routing.summarization_models,
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        match self.chain {
            Chain::Auto => self.dirty_auto = true,
            Chain::Summary => self.dirty_summary = true,
        }
        self.feedback = None;
        cx.notify();
    }

    fn add(&mut self, model: ModelEntry, cx: &mut Context<Self>) {
        let entries = self.entries_mut();
        if entries
            .iter()
            .any(|entry| entry.provider == model.provider && entry.model == model.model)
        {
            return;
        }
        entries.push(FallbackEntry {
            provider: model.provider,
            model: model.model,
        });
        self.changed(cx);
    }

    fn move_entry(&mut self, index: usize, step: isize, cx: &mut Context<Self>) {
        let entries = self.entries_mut();
        if let Some(other) = index
            .checked_add_signed(step)
            .filter(|other| index < entries.len() && *other < entries.len())
        {
            entries.swap(index, other);
            self.changed(cx);
        }
    }

    fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.entries().len() {
            return;
        }
        if self.chain == Chain::Auto && self.entries().len() == 1 {
            self.feedback = Some("The automatic route needs one fallback.".into());
            cx.notify();
        } else {
            self.entries_mut().remove(index);
            self.changed(cx);
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let mut setup = Setup::load();
        if self.dirty_auto {
            setup
                .routing
                .fallbacks
                .clone_from(&self.setup.routing.fallbacks);
        }
        if self.dirty_summary {
            setup
                .routing
                .summarization_models
                .clone_from(&self.setup.routing.summarization_models);
        }
        if setup.save() {
            setup.routing.fallbacks = fallback::load_fallbacks(&setup);
            self.setup = setup;
            self.dirty_auto = false;
            self.dirty_summary = false;
            self.feedback = Some("Routes saved.".into());
            cx.emit(Saved::default());
        } else {
            self.feedback = Some("Could not save routes.".into());
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(provider: &str, model: &str) -> ModelEntry {
        ModelEntry {
            provider: provider.into(),
            model: model.into(),
        }
    }

    #[test]
    fn enter_candidates_match_the_rendered_list() {
        let models = [
            entry("openai", "gpt-4"),
            entry("openai", "gpt-4o"),
            entry("anthropic", "claude"),
        ];
        let chain = [FallbackEntry {
            provider: "openai".into(),
            model: "gpt-4".into(),
        }];

        // A chain member is never a candidate, even when it matches.
        let matches: Vec<_> = visible_matches(&models, &chain, "gpt-4").collect();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].model, "gpt-4o");

        // Multiple visible candidates: Enter must not guess.
        assert_eq!(visible_matches(&models, &chain, "o").count(), 2);
        // A model already in the chain is not visible at all.
        assert_eq!(visible_matches(&models, &chain, "gpt-4").count(), 1);
    }
}

impl Render for Router {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *theme::current(cx);
        let entries = self.entries();
        let query = self.filter.read(cx).value().trim();
        let matches: Vec<_> = visible_matches(&self.models, entries, query)
            .cloned()
            .collect();
        let view = cx.entity().downgrade();
        let list_height =
            (px(46.) * matches.len()).min((window.viewport_size().height * 0.35).max(px(46.)));
        let controls = div()
            .flex()
            .flex_wrap()
            .gap(px(8.))
            .children(
                [
                    (Chain::Auto, "Automatic fallbacks"),
                    (Chain::Summary, "Summarization"),
                ]
                .into_iter()
                .map(|(chain, label)| {
                    activate(
                        cx,
                        button(&theme, label, label)
                            .when(self.chain == chain, |tab| tab.bg(theme.selected)),
                        move |router, cx| {
                            router.chain = chain;
                            cx.notify();
                        },
                    )
                }),
            )
            .child(activate(
                cx,
                button(&theme, "save-routes", "Save"),
                |router, cx| router.save(cx),
            ));

        content()
            .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, window, cx| {
                handle_tab(event, window, cx);
            }))
            .child(titled_section(
                "Model routing",
                section()
                    .child(controls)
                    .children(self.feedback.clone().map(|text| message(&theme, text)))
                    .when(entries.is_empty(), |body| {
                        body.child(message(&theme, "Uses the active model for summarization."))
                    })
                    .children(entries.iter().enumerate().map(|(index, entry)| {
                        row(
                            &theme,
                            format!("{}. {} / {}", index + 1, entry.provider, entry.model),
                        )
                        .children((index > 0).then(|| {
                            activate(
                                cx,
                                button(&theme, ("fallback-up", index), "↑"),
                                move |router, cx| router.move_entry(index, -1, cx),
                            )
                        }))
                        .children((index + 1 < entries.len()).then(|| {
                            activate(
                                cx,
                                button(&theme, ("fallback-down", index), "↓"),
                                move |router, cx| router.move_entry(index, 1, cx),
                            )
                        }))
                        .child(activate(
                            cx,
                            button(&theme, ("fallback-remove", index), "Remove"),
                            move |router, cx| router.remove(index, cx),
                        ))
                    }))
                    .child(self.filter.clone())
                    .when(matches.is_empty(), |body| {
                        body.child(message(
                            &theme,
                            if self.loading {
                                "Loading models…"
                            } else {
                                "No models available to add."
                            },
                        ))
                    })
                    .when(!matches.is_empty(), |body| {
                        body.child(
                            uniform_list("router-models", matches.len(), move |range, _, _| {
                                range
                                    .map(|index| {
                                        let model = matches[index].clone();
                                        let view = view.clone();
                                        row(&theme, format!("{} / {}", model.provider, model.model))
                                            .h(px(46.))
                                            .child(activate_weak(
                                                view.clone(),
                                                button(&theme, ("add-fallback", index), "Add"),
                                                move |router, cx| router.add(model.clone(), cx),
                                            ))
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .h(list_height)
                            .w_full(),
                        )
                    }),
            ))
            .child(titled_section(
                "Stations",
                section().children(
                    self.setup
                        .stations
                        .router_rows()
                        .map(|station| row(&theme, station)),
                ),
            ))
    }
}
