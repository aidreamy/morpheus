//! The `/agents` standardized config box: a mapped command group (models /
//! provider / mode) opens ONE morpheus-style picker bound to the focused
//! pane's OWN ACP config option (matched by id or category - see
//! `agent_command_map::ConfigTarget`). Confirming a row records the pick
//! on the pane's config cache; every turn re-applies the pane's picks
//! inside its own ACP connection (`apply_session_picks`), the only path
//! that survives - ACP config options are per-connection state.
//!
//! Reasoning follows the morpheus model-picker flow, not its own entry: a
//! model pick chains the thought-level sub-box as a SECOND dialog when
//! the harness advertises one with a real choice, and opens nothing when
//! it does not (no synthesized levels, no fallback). That sub-box also
//! renders the morpheus reasoning shape: NO Search line (a level list never
//! needs one) and the "Reasoning" title regardless of the harness's own
//! spelling - the search flag rides the box ([`DialogType::
//! AgentConfigList`]), the large option catalogs keep theirs.

use super::super::App;
use crossterm::event::KeyCode;
use std::collections::BTreeSet;

use crate::component::list_dialog::FilterState;
use crate::routes::session::agent_command_map::ConfigTarget;
use crate::ui::dialogs::{DialogType, filter_matches};
use morpheus_agents::events::AgentConfigOption;

const APPLY_SCOPE: &str = "apply-scope";

pub(in crate::app) struct ManagerScopeEdit {
    pane_id: u64,
    workers: BTreeSet<u64>,
}

impl App {
    pub(in crate::app) fn open_primary_model_picker(&mut self) {
        self.open_primary_config_dialog(ConfigTarget::ByCategory("model"));
    }

    pub(in crate::app) fn open_primary_config_dialog(&mut self, target: ConfigTarget) {
        let Some(metadata) = self.external_primary_metadata() else {
            self.primary_harness_notice("The external harness has not advertised its choices yet.");
            return;
        };
        let option =
            crate::routes::session::agent_command_map::match_option(&metadata.options, target)
                .filter(|option| !option.values.is_empty())
                .cloned();
        let Some(option) = option else {
            let message = if matches!(target, ConfigTarget::ByCategory("model")) {
                "The external harness has not advertised model choices. Use its own controls if it does not offer them here."
            } else {
                "The external harness has not advertised choices for this control. Use its own controls if it does not offer them here."
            };
            self.primary_harness_notice(message);
            return;
        };
        if self.state.status == crate::types::SessionStatus::Working {
            let message = if matches!(target, ConfigTarget::ByCategory("model")) {
                "Finish the turn before changing the external model."
            } else {
                "Finish the turn before changing external settings."
            };
            self.primary_harness_notice(message);
            return;
        }
        let workspace = self.state.main_agent_cwd();
        let current = self
            .state
            .current_session()
            .and_then(|session| {
                session
                    .execution
                    .primary_config_picks(&workspace)
                    .into_iter()
                    .find(|(id, _)| id == &option.id)
                    .map(|(_, value)| value)
            })
            .unwrap_or_else(|| option.current.clone());
        let mut filter = FilterState::new();
        filter.selected = option
            .values
            .iter()
            .position(|value| value.value == current)
            .unwrap_or_default();
        let options = option
            .values
            .iter()
            .map(|item| {
                let label = if item.name.is_empty() {
                    item.value.clone()
                } else {
                    item.name.clone()
                };
                (item.value.clone(), label)
            })
            .collect();
        let title = if matches!(target, ConfigTarget::ByCategory("model")) {
            "Primary harness model".to_string()
        } else {
            format!("Primary harness {}", option.name)
        };
        self.primary_config_edit = Some(option.id);
        self.primary_harness_choices = None;
        self.dialog.replace(DialogType::AgentConfigList {
            title,
            subtitle: None,
            options,
            current,
            search: true,
            filter,
        });
    }

    pub(in crate::app) fn open_issues_setting(
        &mut self,
        setting: morpheus::github::issues::routing::Setting,
    ) {
        use morpheus::github::issues::routing::Setting;

        let routing = &self.setup.github.delegation;
        let choices = setting.choices(routing);
        let current = choices
            .iter()
            .position(|choice| *choice == setting.current(routing));
        let options = choices
            .iter()
            .enumerate()
            .map(|(index, choice)| (index.to_string(), choice.label()))
            .collect();
        self.issues_setting_choices = Some(choices);
        let mut filter = FilterState::new();
        filter.selected = current.unwrap_or_default();
        self.dialog.show(DialogType::AgentConfigList {
            title: setting.title().into(),
            subtitle: match setting {
                Setting::Destination => {
                    Some("New visible session opens in the desktop app.".into())
                }
                Setting::Harness if routing.destination.requires_external_harness() => {
                    Some("This destination needs an external harness.".into())
                }
                Setting::Mode if routing.destination.requires_external_harness() => {
                    Some("Build declines requests that need approval.".into())
                }
                _ => None,
            },
            options,
            current: current.map(|index| index.to_string()).unwrap_or_default(),
            search: setting == Setting::Harness,
            filter,
        });
    }

    pub(in crate::app) fn open_primary_harness_picker(&mut self) {
        if self
            .agents_split
            .as_ref()
            .and_then(|split| split.focused_pane())
            .is_some()
        {
            return;
        }
        let catalog = morpheus::session::external::harness_catalog();
        let selection = self
            .state
            .current_session()
            .map(|session| &session.execution.primary_harness);
        let current = catalog
            .iter()
            .position(|(harness, _)| selection == Some(harness))
            .unwrap_or(0);
        let options = catalog
            .iter()
            .enumerate()
            .map(|(index, (_, label))| (index.to_string(), label.clone()))
            .collect();
        self.primary_harness_choices =
            Some(catalog.into_iter().map(|(harness, _)| harness).collect());
        self.agent_config_edit = None;
        self.confidence_edit = None;
        self.primary_config_edit = None;
        let mut filter = FilterState::new();
        filter.selected = current;
        self.dialog.replace(DialogType::AgentConfigList {
            title: "Primary harness".into(),
            subtitle: None,
            options,
            current: current.to_string(),
            search: true,
            filter,
        });
    }

    pub(in crate::app) fn open_manager_scope_picker(&mut self, edit: bool) -> Result<(), String> {
        let split = self
            .agents_split
            .as_ref()
            .ok_or("Focus an agent pane first.")?;
        let pane = split.focused_pane().ok_or("Focus an agent pane first.")?;
        let default = morpheus::session::execution::SessionExecution::default();
        let execution = self
            .state
            .current_session()
            .map_or(&default, |session| &session.execution);
        let managing = pane
            .instance_id
            .as_deref()
            .is_some_and(|id| execution.is_pane_manager(id));
        if edit != managing {
            return Err(if edit {
                "Use /manager add to set an initial scope."
            } else {
                "Use /manager edit to change this manager's scope."
            }
            .into());
        }
        let assigned = pane
            .instance_id
            .as_deref()
            .and_then(|id| execution.manager_workers(id));
        let mut workers = BTreeSet::new();
        let mut options = vec![(APPLY_SCOPE.into(), "Apply scope".into())];
        for (index, candidate) in split.panes.iter().enumerate() {
            let instance = candidate.instance_id.as_deref();
            if candidate.id == pane.id || instance.is_some_and(|id| execution.is_pane_manager(id)) {
                continue;
            }
            let Some(label) = split.pane_registry_id(index) else {
                continue;
            };
            let selected = instance.is_some_and(|id| assigned.is_some_and(|ids| ids.contains(id)));
            if selected {
                workers.insert(candidate.id);
            }
            let mark = if selected { "[x]" } else { "[ ]" };
            let owner = instance
                .and_then(|id| execution.worker_owner(id))
                .and_then(|owner| {
                    let index = split
                        .panes
                        .iter()
                        .position(|p| p.instance_id.as_deref() == Some(owner))?;
                    split.pane_registry_id(index)
                });
            let cwd = super::super::agents_dispatch::pane_effective_cwd(
                candidate,
                &self.state.working_directory,
            );
            let label = morpheus::session::execution::scope_worker_label(
                &candidate.agent,
                &label,
                &cwd,
                owner.as_deref().filter(|_| !selected),
            );
            options.push((candidate.id.to_string(), format!("{mark} {label}")));
        }
        if options.len() == 1 {
            return Err("There are no worker panes available for this manager.".into());
        }
        self.manager_scope_edit = Some(ManagerScopeEdit {
            pane_id: pane.id,
            workers,
        });
        self.agent_config_edit = None;
        self.confidence_edit = None;
        self.dialog.replace(DialogType::AgentConfigList {
            title: "Manager scope (Space selects, Enter applies)".into(),
            subtitle: None,
            options,
            current: String::new(),
            search: true,
            filter: FilterState::new(),
        });
        Ok(())
    }

    fn toggle_scope_worker(&mut self) {
        let Some(scope) = &mut self.manager_scope_edit else {
            return;
        };
        let Some(dialog) = self.dialog.current_mut() else {
            return;
        };
        let DialogType::AgentConfigList {
            options, filter, ..
        } = &mut dialog.dialog_type
        else {
            return;
        };
        let rows = filter_matches(options, &filter.filter);
        let Some((value, _)) = rows.get(filter.clamped(rows.len())) else {
            return;
        };
        let Ok(id) = value.parse::<u64>() else {
            return;
        };
        let Some((_, label)) = options.iter_mut().find(|(key, _)| key == value) else {
            return;
        };
        let mark = if scope.workers.remove(&id) {
            "[ ]"
        } else {
            scope.workers.insert(id);
            "[x]"
        };
        label.replace_range(..3, mark);
    }

    fn apply_manager_scope(&mut self) {
        let Some(scope) = self.manager_scope_edit.take() else {
            return;
        };
        let focused = self
            .agents_split
            .as_ref()
            .and_then(|split| split.focused_pane())
            .map(|pane| pane.id);
        let result = if focused == Some(scope.pane_id) {
            self.update_focused_manager(Some(&scope.workers))
        } else {
            Err("The focused pane changed. Reopen the manager scope picker.".into())
        };
        let (message, variant) = match result {
            Ok(()) => {
                self.dialog.pop();
                (
                    "Manager scope updated.".into(),
                    crate::ui::toast::ToastVariant::Info,
                )
            }
            Err(error) => {
                self.manager_scope_edit = Some(scope);
                (error, crate::ui::toast::ToastVariant::Warning)
            }
        };
        self.toast_state.show(crate::ui::toast::ToastOptions {
            title: Some("Manager".into()),
            message,
            variant,
            duration_ms: 4000,
        });
    }

    /// Open the standardized config box for the FOCUSED pane, bound to the
    /// option `target` selects. Requires the pane's cached config options -
    /// populated by the focus-time snapshot probe, or a harness-initiated
    /// config-option update notification. Without a cache (probe still in
    /// flight, or the harness never advertised options) nothing opens - the
    /// pane's own state shows why.
    /// Whether an option's box carries the Search line: the large option
    /// catalogs (the model list can publish 115 values) keep the morpheus
    /// search; the thought-level box drops it - a level list is a handful
    /// of rows, and the morpheus reasoning picker has no search either.
    fn option_uses_search(option: &AgentConfigOption) -> bool {
        !(option.id == "reasoning" || option.category.as_deref() == Some("thought_level"))
    }

    /// The standardized box title for `option`: the harness's own name,
    /// except the thought-level box - it renders "Reasoning" (the morpheus
    /// picker's title) however the harness spells its option (`Effort`,
    /// `Thought level` …), the one word the user never has to relearn.
    fn option_title(option: &AgentConfigOption) -> String {
        if option.id == "reasoning" || option.category.as_deref() == Some("thought_level") {
            "Reasoning".to_string()
        } else {
            option.name.clone()
        }
    }

    pub(in crate::app) fn open_agent_config_dialog(&mut self, target: ConfigTarget) {
        let Some((pane, agent, option)) = self.matched_agent_config_option(target) else {
            return;
        };
        // Nothing selectable (a boolean-only or unmirrored option): an
        // empty box would only confirm an empty value at the harness.
        if option.values.is_empty() {
            return;
        }
        self.show_agent_config_box(pane, agent, &option);
    }

    /// Open the standardized box for a pane option already RESOLVED: the
    /// confirm path reuses it to chain the reasoning sub-box after a model
    /// pick (the morpheus flow), carrying the same open-time context capture.
    /// The search flag and the title come from the option shape
    /// ([`Self::option_uses_search`] / [`Self::option_title`]).
    fn show_agent_config_box(&mut self, pane: usize, agent: String, option: &AgentConfigOption) {
        self.confidence_edit = None;
        // Open-time context: the split generation, pane index and agent
        // name the box was opened FOR. Confirm re-validates all three
        // against the live split, so a teardown-and-rebuild under an open
        // box can never dispatch a stale config id into a rebuilt pane
        // that merely shares the index.
        self.agent_config_edit = Some((self.agents_pane_epoch, pane, agent, option.id.clone()));
        self.dialog.replace(DialogType::AgentConfigList {
            title: Self::option_title(option),
            subtitle: None,
            options: option
                .values
                .iter()
                .map(|v| (v.value.clone(), v.name.clone()))
                .collect(),
            current: option.current.clone(),
            search: Self::option_uses_search(option),
            filter: FilterState::new(),
        });
        // Preselect the current value so Enter re-applies it harmlessly.
        // `filter.selected` is the box's SINGLE source of truth (render,
        // keyboard, mouse and confirm all read it - a `d.selected` mirror
        // here would let the highlight and the applied value drift apart).
        if let Some(d) = self.dialog.current_mut()
            && let DialogType::AgentConfigList { filter, .. } = &mut d.dialog_type
        {
            filter.selected = option
                .values
                .iter()
                .position(|v| v.value == option.current)
                .unwrap_or(0);
        }
    }

    /// The focused pane's config option that `target` selects: `(pane
    /// index, agent name, option)` from the pane's cached option list,
    /// matched by id first (exact) and then by the option's mirrored
    /// category string.
    pub(in crate::app) fn matched_agent_config_option(
        &self,
        target: ConfigTarget,
    ) -> Option<(usize, String, AgentConfigOption)> {
        let split = self.agents_split.as_ref()?;
        let pane = split.focused?;
        let p = split.panes.get(pane)?;
        let agent = p.agent.clone();
        let options = p.config_options.as_ref()?;
        let option =
            crate::routes::session::agent_command_map::match_option(options, target)?.clone();
        Some((pane, agent, option))
    }

    pub(in crate::app) fn is_agent_config_dialog_visible(&self) -> bool {
        self.dialog
            .current()
            .is_some_and(|d| matches!(d.dialog_type, DialogType::AgentConfigList { .. }))
    }

    /// Keyboard handling while the AgentConfigList is on top: Up/Down walk
    /// the (filtered) option rows with the component's wrap, Enter records
    /// the selected value as the pane's pick (every turn re-applies it),
    /// Esc closes, and typing/Backspace edits the shared Search filter
    /// (resetting the selection to the first row - the morpheus list-box
    /// behavior). All three read/write `filter.selected` - the box's
    /// single source of truth, the same field the render arm and the
    /// confirm path use, so the highlight can never drift from what Enter
    /// applies. Returns true when the key was consumed.
    pub(in crate::app) fn handle_agent_config_dialog_key(&mut self, key: KeyCode) -> bool {
        if !self.is_agent_config_dialog_visible() {
            return false;
        }
        match key {
            KeyCode::Up => {
                if let Some(d) = self.dialog.current_mut()
                    && let DialogType::AgentConfigList {
                        options, filter, ..
                    } = &mut d.dialog_type
                {
                    filter.select_prev(filter_matches(options, &filter.filter).len());
                }
                true
            }
            KeyCode::Down => {
                if let Some(d) = self.dialog.current_mut()
                    && let DialogType::AgentConfigList {
                        options, filter, ..
                    } = &mut d.dialog_type
                {
                    filter.select_next(filter_matches(options, &filter.filter).len());
                }
                true
            }
            KeyCode::Enter => {
                if self.manager_scope_edit.is_some() {
                    self.apply_manager_scope();
                } else {
                    self.confirm_agent_config_selection();
                }
                true
            }
            KeyCode::Esc => {
                self.agent_config_edit = None;
                self.confidence_edit = None;
                self.manager_scope_edit = None;
                self.primary_harness_choices = None;
                self.issues_setting_choices = None;
                self.primary_config_edit = None;
                self.dialog.pop();
                true
            }
            KeyCode::Char(' ') if self.manager_scope_edit.is_some() => {
                self.toggle_scope_worker();
                true
            }
            KeyCode::Backspace => {
                if let Some(d) = self.dialog.current_mut()
                    && let DialogType::AgentConfigList { search, filter, .. } = &mut d.dialog_type
                    && *search
                {
                    filter.pop_char();
                }
                true
            }
            KeyCode::Char(ch) => {
                if let Some(d) = self.dialog.current_mut()
                    && let DialogType::AgentConfigList { search, filter, .. } = &mut d.dialog_type
                    && *search
                {
                    filter.push_char(ch);
                }
                true
            }
            _ => false,
        }
    }

    /// Resolve the box's selected row and record it on the PANE. ACP config
    /// options are per-connection state (a set issued on a disposable
    /// connection dies with it - verified against opencode and kilo), so
    /// the pick's home is the pane cache: every turn re-applies it inside
    /// its own connection (`run_session`'s `apply_session_picks`), the
    /// only path the harnesses respect. Recording is synchronous - no
    /// background set whose slow response could race a newer pick.
    pub(in crate::app) fn confirm_agent_config_selection(&mut self) {
        let selection = self
            .dialog
            .current()
            .and_then(|d| match &d.dialog_type {
                DialogType::AgentConfigList {
                    options, filter, ..
                } => {
                    // The FILTERED rows, indexed by the box's single source
                    // of truth - Enter must apply the row the search
                    // painted and the highlight sits on, not an invisible
                    // unfiltered twin. An empty filtered list (a filter
                    // that matches nothing) must NOT fall back to an empty
                    // value at the harness - the same guard the open path
                    // applies for value-less options.
                    let rows = filter_matches(options, &filter.filter);
                    rows.get(filter.clamped(rows.len()))
                        .map(|(value, _)| value.clone())
                }
                _ => None,
            })
            .filter(|value| !value.is_empty());
        if self.manager_scope_edit.is_some() {
            if selection.as_deref() == Some(APPLY_SCOPE) {
                self.apply_manager_scope();
            } else {
                self.toggle_scope_worker();
            }
            return;
        }
        if let Some(choices) = &self.issues_setting_choices {
            let Some(choice) = selection
                .as_deref()
                .and_then(|index| index.parse::<usize>().ok())
                .and_then(|index| choices.get(index))
                .cloned()
            else {
                return;
            };
            let previous = self.setup.github.clone();
            choice.apply(&mut self.setup.github.delegation);
            if self.setup.save() {
                self.dialog.pop();
                self.issues_setting_choices = None;
            } else {
                self.setup.github = previous;
                if let Some(dialog) = self.dialog.current_mut()
                    && let DialogType::AgentConfigList { subtitle, .. } = &mut dialog.dialog_type
                {
                    *subtitle = Some("Could not save settings. Try again.".into());
                }
            }
            return;
        }
        if self.primary_harness_choices.is_some() {
            // A search that matches nothing must say so and keep the box
            // open: closing it silently looked like the confirm was ignored.
            let Some(selection) = selection else {
                self.primary_harness_notice("No harness matches the search.");
                return;
            };
            let choices = self.primary_harness_choices.take().unwrap_or_default();
            self.dialog.pop();
            if let Some(harness) = selection
                .parse::<usize>()
                .ok()
                .and_then(|index| choices.into_iter().nth(index))
            {
                self.select_primary_harness(harness);
            }
            return;
        }
        if let Some(id) = self.primary_config_edit.take() {
            self.dialog.pop();
            let Some(value) = selection else {
                return;
            };
            let metadata = self.external_primary_metadata();
            let is_model = metadata.as_ref().is_some_and(|metadata| {
                morpheus::coordinator::turn::model_option_id(&metadata.options) == Some(id.as_str())
            });
            let valid = metadata.as_ref().is_some_and(|metadata| {
                metadata.options.iter().any(|option| {
                    option.id == id && option.values.iter().any(|item| item.value == value)
                })
            });
            if self.state.status == crate::types::SessionStatus::Working || !valid {
                let message = if is_model {
                    "The external model choices changed. Reopen /models."
                } else {
                    "The external harness choices changed. Reopen the command."
                };
                self.primary_harness_notice(message);
                return;
            }
            let workspace = self.state.main_agent_cwd();
            if let Some(session) = self.state.current_session_mut()
                && session
                    .execution
                    .select_primary_config(&workspace, id, value)
            {
                self.session_store.save_session(session);
            }
            return;
        }
        self.dialog.pop();
        let Some(selection) = selection else {
            // No row to apply (empty filtered list): close the box without
            // dispatching anything - the same no-op the mouse arm gives a
            // click on the header.
            self.confidence_edit = None;
            self.agent_config_edit = None;
            return;
        };
        if let Some(edit) = self.confidence_edit.take() {
            self.apply_confidence_selection(edit, &selection);
            return;
        }
        let Some((open_epoch, pane, open_agent, config_id)) = self.agent_config_edit.take() else {
            return;
        };

        // Re-validate the OPEN-TIME context against the live split: the
        // same split generation, the same pane, and the pane still bound
        // to the same agent. A teardown-and-rebuild under an open box
        // (session switch, re-pick) would otherwise dispatch a stale
        // config id into a rebuilt pane that merely shares the index -
        // the confirm-time epoch read the comment below used to claim
        // protection was sampled too late to ever reject anything.
        if self.agents_pane_epoch != open_epoch
            || self
                .agents_split
                .as_ref()
                .and_then(|split| split.panes.get(pane))
                .is_none_or(|p| p.agent != open_agent)
        {
            return;
        }
        // The pick lives on the PANE, not on a remote session: ACP config
        // options are per-connection state (a set issued on a disposable
        // connection dies with it - verified against opencode and kilo),
        // so what makes the choice stick is the pane cache re-applied by
        // EVERY turn (`run_session`'s `apply_session_picks`). Record it
        // now - even before the pane has any session - and move the badge
        // with it, so the pane shows the pick from its next prompt on.
        // The model option's id, resolved through the SAME two-pass
        // `match_option` the box opening used: cline categorizes BOTH its
        // `provider` and its `model` options as `model`, so a flat id-or-
        // category test on the confirmed option would treat a provider
        // pick as a model pick and poison the persisted store with a
        // provider value. Only the option the model surface itself
        // resolves to writes the store.
        let model_option_id = self
            .agents_split
            .as_ref()
            .and_then(|split| split.panes.get(pane))
            .and_then(|p| p.config_options.as_ref())
            .and_then(|opts| morpheus::coordinator::turn::model_option_id(opts))
            .map(str::to_string);
        let mut model_pick = false;
        if let Some(p) = self
            .agents_split
            .as_mut()
            .and_then(|split| split.panes.get_mut(pane))
            && let Some(options) = p.config_options.as_mut()
            && let Some(option) = options.iter_mut().find(|o| o.id == config_id)
        {
            option.current = selection.clone();
            // Mark the option as USER-picked: `dispatch_to_pane` sends only
            // picked ids' currents as turn picks, so an untouched option
            // keeps riding the harness's own default (and `acp::call`'s
            // registry default still covers the model case).
            if !p.picked_config_ids.iter().any(|id| id == &config_id) {
                p.picked_config_ids.push(config_id.clone());
            }
            if Some(&config_id) == model_option_id.as_ref() {
                let info = p.session_info.get_or_insert_with(Default::default);
                if info.model.as_deref() != Some(selection.as_str()) {
                    p.observed_tools.clear();
                    if morpheus_agents::opencode::is_native(&p.agent) {
                        info.provider = selection
                            .split_once('/')
                            .map(|(provider, _)| provider.to_owned());
                    }
                }
                info.model = Some(selection.clone());
                model_pick = true;
                // CLI parity: the pane's pick is per-connection state, but the
                // user's choice itself is global - the agent's own CLI
                // remembers its last picked model for every NEW session, and
                // the headless ACP harness never runs the layer that would.
                // This store is the client-side record: written ONLY here (a
                // real user pick), read at dispatch to seed future panes.
                // Defaults (harness, registry) never touch it.
                if let Err(error) = self.agents_model_picks.set(&open_agent, &selection) {
                    log::warn!("agent model pick persist failed: {error}");
                }
            }
            if option.id == "reasoning" || option.category.as_deref() == Some("thought_level") {
                // The badge shows the pick from its next repaint (the label
                // the harness names the value by, not the raw id).
                let info = p.session_info.get_or_insert_with(Default::default);
                info.reasoning = option
                    .values
                    .iter()
                    .find(|v| v.value == selection)
                    .map(|v| v.name.clone());
            }
        }
        self.sync_agents_pane_registry();
        // The morpheus reasoning flow, replicated: AFTER the model pick, the
        // pane's own thought-level option (when the harness advertises one
        // with a real choice) opens as a SECOND box - the same UX as the
        // model picker's reasoning sub-dialog, so the user never learns a
        // second shape. An agent without a controllable level simply gets
        // no second box: nothing is synthesized where the harness offers
        // none. Opened AFTER the record block above (the option borrow is
        // done) and bound to its OWN config id through the same context
        // capture - the next confirm is an ordinary pick, no chaining.
        if model_pick {
            let follow_up = self
                .agents_split
                .as_ref()
                .and_then(|split| split.panes.get(pane))
                .and_then(|p| p.config_options.as_ref())
                .and_then(|opts| {
                    crate::routes::session::agent_command_map::match_option(
                        opts,
                        ConfigTarget::ByCategory("thought_level"),
                    )
                })
                .filter(|o| o.values.len() > 1)
                .cloned();
            if let Some(follow_up) = follow_up {
                self.show_agent_config_box(pane, open_agent, &follow_up);
            }
        }
    }

    /// Mouse routing hook for the AgentConfigList (called from the dialog
    /// Confirm arm): the box confirms on a row click like ToolCallList.
    pub(in crate::app) fn confirm_agent_config_from_mouse(&mut self) -> bool {
        if !self.is_agent_config_dialog_visible() {
            return false;
        }
        self.confirm_agent_config_selection();
        true
    }
}
