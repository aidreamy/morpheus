mod catalog;
mod collection;
mod credential;
mod editor;
pub(super) mod github;
mod render;

use std::time::Duration;

use gpui::{
    Context, Entity, EventEmitter, FocusHandle, ScrollHandle, Task, Window, point, prelude::*, px,
};
use morpheus::{
    assembly::{agent_runtime, config::AgentConfig},
    models::{active_providers, list_models},
    setup::Setup,
};

use self::{
    catalog::{CATEGORIES, Category},
    collection::Collection,
    editor::{Choice, EditBody, Editor, Effects},
};
use super::Saved;
use crate::component::prompt::{Prompt, Submitted};

pub(crate) struct Settings {
    setup: Setup,
    search: Entity<Prompt>,
    category: Category,
    scroll: ScrollHandle,
    dialog: Option<Dialog>,
    feedback: Option<String>,
    account_sequence: u64,
    github_account_configured: Option<bool>,
    github_account_check: Option<Task<()>>,
}

struct Dialog {
    editor: Editor,
    focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    initial: Setup,
    scroll: ScrollHandle,
    body: DialogBody,
    error: Option<String>,
}

enum DialogBody {
    Fields(Vec<(&'static str, Entity<Prompt>)>),
    Picker(Picker),
    Confirm(String),
    GitHubAccount(github::AccountDialog),
}

struct Picker {
    filter: Entity<Prompt>,
    choices: Vec<Choice>,
    loading: bool,
    selected: Option<usize>,
    query: String,
}

impl Picker {
    fn matches<'a>(&'a self, query: &'a str) -> impl Iterator<Item = &'a Choice> + 'a {
        self.choices
            .iter()
            .filter(move |choice| choice.available() && choice.matches(query))
    }
}

impl EventEmitter<Saved> for Settings {}

impl Settings {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| {
            let mut field = Prompt::field("Search settings", String::new(), false, cx);
            field.set_tab_focus(true);
            field
        });
        cx.observe(&search, |this, _, cx| {
            this.scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        })
        .detach();
        Self {
            setup: Setup::load(),
            search,
            category: Category::Automation,
            scroll: ScrollHandle::new(),
            dialog: None,
            feedback: None,
            account_sequence: 0,
            github_account_configured: None,
            github_account_check: None,
        }
    }

    pub(crate) fn integrations(cx: &mut Context<Self>) -> Self {
        Self {
            category: Category::Integrations,
            ..Self::new(cx)
        }
    }

    pub(crate) fn focus_handle(&self, cx: &gpui::App) -> gpui::FocusHandle {
        self.search.read(cx).focus_handle(cx)
    }

    fn focus(&self, window: &mut Window, cx: &mut gpui::App) {
        self.focus_handle(cx).focus(window, cx);
    }

    fn set_category(&mut self, category: Category, cx: &mut Context<Self>) {
        self.category = category;
        self.search.update(cx, |field, cx| field.clear_field(cx));
        self.feedback = None;
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn open(&mut self, editor: Editor, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |field, _| field.set_tab_focus(false));
        let focus = cx.focus_handle();
        let return_focus = window.focused(cx);
        let scroll = ScrollHandle::new();
        let body = match editor.body(&self.setup) {
            EditBody::Fields(fields) => {
                let single = fields.len() == 1;
                let fields: Vec<_> = fields
                    .into_iter()
                    .map(|field| {
                        let input = cx.new(|cx| {
                            let mut prompt =
                                Prompt::field(field.hint, field.value, field.secret, cx);
                            prompt.set_tab_focus(true);
                            if single {
                                prompt.select_all();
                            }
                            prompt
                        });
                        cx.subscribe_in(
                            &input,
                            window,
                            |settings, _, _: &Submitted, window, cx| {
                                settings.submit(None, window, cx);
                            },
                        )
                        .detach();
                        (field.label, input)
                    })
                    .collect();
                fields[0].1.read(cx).focus_handle(cx).focus(window, cx);
                DialogBody::Fields(fields)
            }
            EditBody::Picker {
                placeholder,
                choices,
            } => {
                let filter = cx.new(|cx| {
                    let mut prompt = Prompt::field(placeholder, String::new(), false, cx);
                    prompt.set_tab_focus(true);
                    prompt
                });
                cx.observe(&filter, |settings, field, cx| {
                    let next = field.read(cx).value();
                    if let Some(Dialog {
                        body: DialogBody::Picker(picker),
                        scroll,
                        ..
                    }) = &mut settings.dialog
                        && picker.filter == field
                        && picker.query != next
                    {
                        picker.query = next.to_owned();
                        picker.selected = None;
                        scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    }
                })
                .detach();
                cx.subscribe_in(
                    &filter,
                    window,
                    |settings, _, Submitted(query, _), window, cx| {
                        let choice = match settings.dialog.as_ref().map(|dialog| &dialog.body) {
                            Some(DialogBody::Picker(picker)) => {
                                let query = query.trim().to_lowercase();
                                let mut matches = picker.matches(&query);
                                if let Some(index) = picker.selected {
                                    matches.nth(index).cloned()
                                } else {
                                    matches.next().filter(|_| matches.next().is_none()).cloned()
                                }
                            }
                            _ => None,
                        };
                        if let Some(choice) = choice {
                            settings.submit(Some(choice), window, cx);
                        }
                    },
                )
                .detach();
                filter.read(cx).focus_handle(cx).focus(window, cx);

                let loading = matches!(editor, Editor::Record(Collection::Models, _));
                if loading {
                    Self::load_models(&filter, &self.setup, cx);
                }
                DialogBody::Picker(Picker {
                    filter,
                    choices,
                    loading,
                    selected: None,
                    query: String::new(),
                })
            }
            EditBody::GitHubAccount => {
                focus.focus(window, cx);
                DialogBody::GitHubAccount(github::AccountDialog::new(window, cx))
            }
            EditBody::Confirm(message) => {
                focus.focus(window, cx);
                DialogBody::Confirm(message)
            }
        };

        self.dialog = Some(Dialog {
            editor,
            focus,
            return_focus,
            initial: self.setup.clone(),
            scroll,
            body,
            error: None,
        });
        self.feedback = None;
        if matches!(editor, Editor::GitHubAccount) {
            self.start_github_account(github::AccountAction::Status, window, cx);
        }
        cx.notify();
    }

    fn load_models(filter: &Entity<Prompt>, setup: &Setup, cx: &mut Context<Self>) {
        let base_urls = AgentConfig::from_setup(setup, "").local_base_urls;
        let filter = filter.downgrade();
        let worker = agent_runtime().spawn(async move {
            list_models(
                active_providers(&base_urls),
                &base_urls,
                Some(Duration::from_secs(6)),
            )
            .await
        });
        cx.spawn(async move |settings, cx| {
            let models = worker.await.unwrap_or_default();
            let _ = settings.update(cx, |settings, cx| {
                if let Some(Dialog {
                    body: DialogBody::Picker(picker),
                    initial,
                    ..
                }) = &mut settings.dialog
                    && filter
                        .upgrade()
                        .is_some_and(|filter| filter == picker.filter)
                {
                    picker.loading = false;
                    let choices = &mut picker.choices;
                    *choices = models
                        .into_iter()
                        .filter(|entry| entry.model != "auto" && !entry.provider.is_empty())
                        .map(Choice::Model)
                        .collect();
                    // Configured models are still selectable when their provider is offline.
                    for entry in &initial.routing.summarization_models {
                        if !choices.iter().any(|choice| {
                            choice.label() == entry.model && choice.detail() == entry.provider
                        }) {
                            choices.push(Choice::Model(morpheus::ModelEntry {
                                provider: entry.provider.clone(),
                                model: entry.model.clone(),
                            }));
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn navigate_picker(&mut self, down: bool, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some(Dialog {
            body: DialogBody::Picker(picker),
            scroll,
            ..
        }) = &mut self.dialog
        else {
            return false;
        };
        if !picker.filter.read(cx).is_focused(window) {
            return false;
        }
        let query = picker.filter.read(cx).value().trim().to_lowercase();
        let count = picker.matches(&query).count();
        if count > 0 {
            let index = picker.selected.map_or_else(
                || if down { 0 } else { count - 1 },
                |index| (index + if down { 1 } else { count - 1 }) % count,
            );
            picker.selected = Some(index);
            scroll.scroll_to_item(index);
            cx.notify();
        }
        true
    }

    fn reveal_focused_field(&self, window: &Window, cx: &Context<Self>) {
        let Some(dialog) = &self.dialog else { return };
        match &dialog.body {
            DialogBody::Fields(fields) => {
                if let Some(index) = fields
                    .iter()
                    .position(|(_, field)| field.read(cx).is_focused(window))
                {
                    dialog.scroll.scroll_to_item(index);
                }
            }
            DialogBody::GitHubAccount(account) if account.token.read(cx).is_focused(window) => {
                dialog.scroll.scroll_to_bottom();
            }
            _ => {}
        }
    }

    fn close_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.dialog.take() {
            self.search.update(cx, |field, _| field.set_tab_focus(true));
            if let Some(focus) = dialog.return_focus {
                focus.focus(window, cx);
            } else {
                self.focus(window, cx);
            }
            cx.notify();
        }
    }

    fn submit(&mut self, choice: Option<Choice>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &self.dialog else { return };
        let values: Vec<_> = match &dialog.body {
            DialogBody::Fields(fields) => fields
                .iter()
                .map(|(_, field)| field.read(cx).value().to_owned())
                .collect(),
            DialogBody::Picker(_) if choice.is_none() => return,
            _ => Vec::new(),
        };
        let editor = dialog.editor;
        let initial = dialog.initial.clone();
        if self.save(|setup| editor.apply(&initial, setup, &values, choice), cx) {
            // Enter submits the field on key-down. Returning focus to the
            // trigger here would let its key-up activate the button again.
            if let Some(dialog) = &mut self.dialog {
                dialog.return_focus = None;
            }
            self.close_editor(window, cx);
        }
    }

    fn save(
        &mut self,
        change: impl FnOnce(&mut Setup) -> Result<Effects, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut next = Setup::load();
        let Some(lock) = next.acquire_lock() else {
            self.report_error("Could not write settings. Try again.".to_owned(), cx);
            return false;
        };
        let previous = next.clone();
        let effects = match change(&mut next) {
            Ok(effects) => effects,
            Err(error) => {
                self.setup = previous;
                self.report_error(error, cx);
                return false;
            }
        };
        let credential = match effects
            .credential
            .map(|update| update.begin(&lock))
            .transpose()
        {
            Ok(credential) => credential,
            Err(error) => {
                Self::restore_registry(effects.registry, &previous);
                self.report_error(error, cx);
                return false;
            }
        };
        if !next.save_locked(&lock) {
            Self::restore_registry(effects.registry, &previous);
            let mut message = "Could not write settings. Try again.".to_owned();
            if let Some(credential) = credential
                && let Err(error) = credential.rollback()
            {
                message.push_str(&format!(" Could not restore the previous key ({error})."));
            }
            self.report_error(message, cx);
            return false;
        }

        self.setup = Setup::load();
        self.feedback = credential.and_then(|credential| credential.finish().err());
        if let Some(error) = effects
            .cleanup
            .and_then(|cleanup| cleanup.run(&self.setup).err())
        {
            self.feedback = Some(error);
        }
        drop(lock);
        #[cfg(feature = "speak")]
        if effects.restart_tts {
            morpheus::daemon::tts::TtsClient::settings_changed();
        }
        #[cfg(feature = "listen")]
        if effects.restart_stt {
            morpheus::daemon::stt::SttClient::settings_changed();
        }
        cx.emit(Saved {
            model: effects.model,
            provider_change: effects.provider_change,
        });
        cx.notify();
        true
    }

    fn restore_registry(registry: Option<Collection>, setup: &Setup) {
        match registry {
            Some(Collection::Providers) => {
                let _ = collection::publish_providers(setup);
            }
            Some(Collection::Agents) => {
                let _ =
                    morpheus_agents::acp::register_custom_agents_lossy(&setup.acp_agent_pairs());
            }
            _ => {}
        }
    }

    fn report_error(&mut self, error: String, cx: &mut Context<Self>) {
        if let Some(dialog) = &mut self.dialog {
            dialog.error = Some(error);
        } else {
            self.feedback = Some(error);
        }
        cx.notify();
    }

    fn set_enabled(
        &mut self,
        collection: Collection,
        index: usize,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let previous = self.setup.clone();
        self.save(
            |setup| {
                collection.matches_disk(&previous, setup)?;
                collection.set_enabled(setup, index, enabled);
                Ok(Effects::default())
            },
            cx,
        );
    }

    fn move_model(&mut self, index: usize, other: usize, cx: &mut Context<Self>) {
        let previous = self.setup.clone();
        self.save(
            |setup| {
                Collection::Models.matches_disk(&previous, setup)?;
                setup.routing.summarization_models.swap(index, other);
                Ok(Effects::default())
            },
            cx,
        );
    }
}
