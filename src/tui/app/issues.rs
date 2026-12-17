use std::path::PathBuf;

use aiface::connector::Connector;
use ratatui::layout::Rect;

use crate::routes::issues::{Action, GITHUB_DEVICE_SIGN_IN, GITHUB_TOKEN_KEY, RefreshTrigger};
use crate::state::PendingTurn;
use crate::ui::{
    dialogs::DialogType,
    toast::{ToastOptions, ToastVariant},
};
use morpheus::github::{
    GitHubObserver,
    issues::{
        self, MainAgentReport, ReportDelivery, ReportHandoff, VerifiedReport,
        routing::{self, Destination},
    },
    oauth,
};
use morpheus::harness::Mode;
use morpheus::session::execution::PrimaryHarness;
use morpheus::setup::{GitHubApprovalMode, GitHubSettings};

use super::App;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    Main,
    Background,
    Pane(u64),
    NewPane,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct HandoffTarget {
    session: Option<String>,
    source: PathBuf,
    cwd: PathBuf,
    mode: Mode,
    harness: PrimaryHarness,
    kind: TargetKind,
    label: String,
    settings: GitHubSettings,
}

impl App {
    #[cfg(debug_assertions)]
    pub(crate) fn open_mock_issues(&mut self) -> std::io::Result<()> {
        self.issues_view.enable_mock()?;
        self.sidebar.open = false;
        self.open_issues();
        Ok(())
    }

    pub(super) fn issues_route_area(&self, terminal: Rect) -> Rect {
        let main = self.main_content_area(terminal);
        Rect::new(
            main.x,
            main.y.saturating_add(2),
            main.width,
            main.height.saturating_sub(3),
        )
    }

    pub(super) fn issues_permission_area(&self, terminal: Rect) -> Option<Rect> {
        let route = self.issues_route_area(terminal);
        let width = route.width.saturating_sub(4).min(82);
        let height = self.permission_dialog.required_height(width);
        (width >= 18 && height > 0 && height <= route.height).then(|| {
            Rect::new(
                route.x + (route.width - width) / 2,
                route.y + (route.height - height) / 2,
                width,
                height,
            )
        })
    }

    pub(super) fn open_issues(&mut self) {
        self.show_issues = true;
        self.mouse_down_pos = None;
        self.refresh_issues(RefreshTrigger::Background);
    }

    fn refresh_issues(&mut self, trigger: RefreshTrigger) {
        self.issues_view
            .set_destination(self.setup.github.delegation.summary());
        self.issues_view.refresh(
            &self.tokio_handle,
            self.state.main_agent_cwd(),
            self.setup.github.repository.trim().to_owned(),
            trigger,
        );
    }

    pub(super) fn close_issues(&mut self) {
        self.show_issues = false;
        self.issues_handoff = None;
        self.issues_view.close();
        self.prompt_view.focus();
    }

    pub(super) fn run_issues_action(&mut self, action: Action) {
        match action {
            Action::Back if self.issues_view.close_overlay() => {}
            Action::Back => self.close_issues(),
            Action::Refresh => self.refresh_issues(RefreshTrigger::Requested),
            Action::SendToAgent(index) => self.check_issue_for_handoff(index),
            Action::ApproveReport => self.finish_issues_handoff(true),
            Action::OpenRoutingSettings => {
                self.close_issues();
                self.show_settings = true;
                self.settings_view.select_issues_destination(&self.setup);
            }
            action => self.issues_view.activate(action),
        }
    }

    pub(super) fn issues_handoff_target(
        &self,
        pane_id: Option<u64>,
    ) -> Result<HandoffTarget, &'static str> {
        use super::agents_dispatch::{either_split, pane_effective_cwd};

        let settings = &self.setup.github;
        let routing = &settings.delegation;
        let source = self.state.main_agent_cwd();
        let mut cwd = source.clone();
        let current_harness = || {
            self.state
                .current_session()
                .map(|session| session.execution.primary_harness.clone())
                .unwrap_or_default()
        };
        let (kind, mode, harness, label) = match routing.destination {
            Destination::CurrentSession => {
                if self.state.mode == Mode::Command {
                    return Err(
                        "Choose an agent mode in the current session, or change Issues destination.",
                    );
                }
                let harness = current_harness();
                let label = format!(
                    "{} · {} · {:?}",
                    Destination::CurrentSession.label(),
                    routing::harness_label(&harness),
                    self.state.mode
                );
                (TargetKind::Main, self.state.mode, harness, label)
            }
            Destination::BackgroundSession => {
                if !self.primary_turn_slot_idle() {
                    return Err(
                        "A primary turn is using the terminal's session slot. Wait for it to finish or change Issues destination.",
                    );
                }
                (
                    TargetKind::Background,
                    routing.new_mode()?,
                    routing.new_harness(),
                    routing.summary(),
                )
            }
            Destination::AvailablePane => {
                let (index, pane, harness, pane_cwd) = either_split(
                    &self.agents_split,
                    &self.parked_agents_split,
                )
                .into_iter()
                .flat_map(|split| {
                    split
                        .panes
                        .iter()
                        .enumerate()
                        .map(move |(i, pane)| (split, i, pane))
                })
                .filter(|(_, _, pane)| pane_id.is_none_or(|id| pane.id == id))
                .filter_map(|(split, index, pane)| {
                    let harness = routing::pane_harness(&pane.agent);
                    let idle = !pane.worktree_busy()
                        && pane.queued.is_empty()
                        && pane.pending_permission.is_none()
                        && !split
                            .pane_registry_id(index)
                            .as_deref()
                            .is_some_and(morpheus::harness::agent_coworkers::has_queued_request);
                    (idle && routing.matches_pane(&harness)).then(|| {
                        (
                            index,
                            pane,
                            harness,
                            pane_effective_cwd(pane, &self.state.working_directory),
                        )
                    })
                })
                .min_by_key(|(_, _, _, path)| path != &source)
                .ok_or(
                    "No matching idle agent pane. Open an agent pane or change Issues destination.",
                )?;
                cwd = pane_cwd;
                let mode = pane.effective_mode(self.state.mode);
                let label = format!(
                    "Pane {} · {} · {mode:?}",
                    index + 1,
                    routing::harness_label(&harness)
                );
                (TargetKind::Pane(pane.id), mode, harness, label)
            }
            Destination::NewPane => {
                let harness = routing.new_harness();
                let agent = routing::pane_agent(&harness)?;
                if either_split(&self.agents_split, &self.parked_agents_split).is_some_and(
                    |split| {
                        split
                            .panes
                            .iter()
                            .filter(|pane| pane.agent == agent)
                            .count()
                            >= crate::ui::agents_picker::MAX_INSTANCES
                    },
                ) {
                    return Err(
                        "This harness has reached its pane limit. Close a pane or choose another harness.",
                    );
                }
                (
                    TargetKind::NewPane,
                    routing.new_mode()?,
                    harness,
                    routing.summary(),
                )
            }
        };
        Ok(HandoffTarget {
            session: self.state.current_session_id.clone(),
            source,
            cwd,
            mode,
            harness,
            kind,
            label,
            settings: settings.clone(),
        })
    }

    fn issues_observer(&self) -> Option<GitHubObserver> {
        if self.setup.github.approval_mode == GitHubApprovalMode::AlwaysAsk {
            return None;
        }
        let (provider, model) = match self.llm_config.model.as_deref() {
            Some(model) if !matches!(model, "" | "auto") => {
                (self.llm_config.provider.as_str(), model)
            }
            _ => {
                let fallback = self.router_view.fallbacks.first()?;
                (fallback.provider.as_str(), fallback.model.as_str())
            }
        };
        let mut connector = Connector::new(provider)
            .ok()?
            .with_service_keyring(morpheus::KEYRING_SERVICE)
            .with_model(model);
        if let Some(url) = self.base_url_for(provider) {
            connector = connector.with_base_url(url);
        }
        Some(GitHubObserver::new(connector))
    }

    fn check_issue_for_handoff(&mut self, index: usize) {
        let target = match self.issues_handoff_target(None) {
            Ok(target) => target,
            Err(error) => {
                self.issues_view.fail_delivery(error.into());
                return;
            }
        };
        let observer = self.issues_observer();
        if self.issues_view.check_report(
            index,
            target.source.clone(),
            &target.settings,
            observer,
            &self.tokio_handle,
        ) {
            self.issues_view
                .set_review_destination(target.label.clone(), target.kind == TargetKind::Main);
            self.issues_handoff = Some(target);
        } else {
            self.issues_view.fail_review(
                "Source unavailable for handoff",
                "Refresh Issues from the current session's GitHub checkout.",
            );
        }
    }

    pub(super) fn finish_issues_handoff(&mut self, human_approved: bool) {
        let Some(target) = self.issues_handoff.clone() else {
            return;
        };
        if !self.show_issues || !self.issues_view.has_report_review() {
            self.issues_handoff = None;
            return;
        }
        let pane = if let TargetKind::Pane(id) = target.kind {
            Some(id)
        } else {
            None
        };
        if self.issues_handoff_target(pane).as_ref() != Ok(&target) {
            self.issues_handoff = None;
            self.issues_view.fail_delivery(
                "The destination changed during review. Review the report again.".into(),
            );
            return;
        }
        if let Some(report) = self.issues_view.take_delegation(human_approved) {
            if target.kind == TargetKind::Main {
                self.issues_handoff = None;
                let result = self.deliver_main_issue(target, report);
                self.finish_issue_delivery(result);
                return;
            }
            self.issues_view
                .verify_delivery(report, target.cwd.clone(), &self.tokio_handle);
        }
        if let Some(result) = self.issues_view.poll_delivery() {
            self.issues_handoff = None;
            let result = result.and_then(|report| self.dispatch_issue(target, report));
            self.finish_issue_delivery(result);
        }
    }

    fn finish_issue_delivery(&mut self, result: Result<String, String>) {
        match result {
            Ok(message) => {
                self.close_issues();
                self.issues_notice(message, ToastVariant::Success);
            }
            Err(error) => self.issues_view.fail_delivery(error),
        }
    }

    pub(super) fn issues_notice(&mut self, message: String, variant: ToastVariant) {
        self.toast_state.show(ToastOptions {
            title: Some("Issues".into()),
            variant,
            message,
            duration_ms: 4500,
        });
    }

    fn deliver_main_issue(
        &mut self,
        target: HandoffTarget,
        report: ReportHandoff,
    ) -> Result<String, String> {
        self.ensure_harness_session()?;
        let title = report.title();
        let report = MainAgentReport {
            report,
            cwd: target.cwd,
            harness: target.harness,
            mode: target.mode,
        };
        let idle = self.primary_turn_slot_idle();
        let held = self.queue_actions_hold_active();
        let has_queued_turns = self
            .state
            .current_pending_queues()
            .is_some_and(|q| !q.is_empty());
        let queued = !idle || held || has_queued_turns;
        let message = if queued {
            let another_owner =
                self.active_loop_session_id.as_ref() != self.state.current_session_id.as_ref();
            let resume = self.manual_compaction_active
                || (!idle && another_owner)
                || (idle && held && !has_queued_turns);
            let queue = self
                .state
                .current_pending_queues_mut()
                .ok_or("Could not open the main chat's queue.")?;
            queue.next_loop.push_back(PendingTurn::Issue {
                title,
                report: Box::new(report),
            });
            queue.resume_when_idle |= resume;
            if idle && !queue.resume_when_idle {
                "Report queued. Choose Run queue from its queue row to resume.".into()
            } else {
                "Report queued as a new turn for the main agent.".into()
            }
        } else {
            self.start_main_issue_turn(report)?;
            format!("Verifying for the main agent · {title}")
        };
        if let Some(split) = &mut self.agents_split {
            split.focused = None;
            super::agents_dispatch::sync_slash_source(self);
        }
        Ok(message)
    }

    fn dispatch_issue(
        &mut self,
        target: HandoffTarget,
        report: VerifiedReport,
    ) -> Result<String, String> {
        let title = report.title.clone();
        match target.kind {
            TargetKind::Main => Err("Open Issues and review the report again.".into()),
            TargetKind::Background => {
                self.start_github_report_turn(
                    ReportDelivery::Verified(report),
                    target.mode,
                    Some((target.cwd, target.harness)),
                )?;
                Ok(format!("Started “{title}” in the session list."))
            }
            TargetKind::Pane(id) => {
                let index = super::agents_dispatch::either_split(
                    &self.agents_split,
                    &self.parked_agents_split,
                )
                .and_then(|split| split.panes.iter().position(|pane| pane.id == id))
                .ok_or("The agent pane was closed.")?;
                self.send_issue_to_pane(index, report)
            }
            TargetKind::NewPane => {
                let index = self.add_issue_pane(
                    routing::pane_agent(&target.harness)?,
                    &target.cwd,
                    target.mode,
                )?;
                self.send_issue_to_pane(index, report)
            }
        }
    }

    pub(super) fn open_github_repository_input(&mut self) {
        self.dialog.show(DialogType::GitHubRepositoryInput {
            input: self.setup.github.repository.clone(),
            cursor_pos: self.setup.github.repository.len(),
        });
    }

    pub(super) fn open_github_account(&mut self) {
        self.dialog.show(DialogType::ApiKeyInput {
            provider: GITHUB_DEVICE_SIGN_IN.into(),
            env_var: GITHUB_TOKEN_KEY.into(),
            input: String::new(),
            cursor_pos: 0,
            device_login: super::providers::provider_has_device_login(GITHUB_DEVICE_SIGN_IN),
        });
    }

    pub(super) fn check_github_session(&mut self) {
        self.gateway_signing_in = true;
        let tx = self.gateway_event_tx.clone();
        self.tokio_handle.spawn(async move {
            let result = oauth::has_session().await;
            let _ = tx.send(
                super::gateway_recommendation::DeviceSignInEvent::GitHubAccountStatus(result),
            );
        });
    }

    pub(super) fn github_account_status(&mut self, result: Result<bool, oauth::OAuthError>) {
        self.gateway_signing_in = false;
        if self.current_device_login_provider().as_deref() != Some(GITHUB_DEVICE_SIGN_IN) {
            return;
        }
        match result {
            Ok(false) => self.start_provider_device_login(GITHUB_DEVICE_SIGN_IN),
            Ok(true) => {
                self.dialog.pop();
                self.dialog.show(DialogType::ProviderKeyChoice {
                    provider: GITHUB_DEVICE_SIGN_IN.into(),
                    env_var: GITHUB_TOKEN_KEY.into(),
                });
                if let Some(dialog) = self.dialog.current_mut() {
                    dialog.selected = 1;
                }
            }
            Err(error) => self.provider_login_failed(GITHUB_DEVICE_SIGN_IN, &error.to_string()),
        }
    }

    pub(super) fn disconnect_github_account(&mut self) {
        if self.gateway_signing_in {
            self.github_setting_feedback(Err(
                "A sign-in or disconnect is already in progress.".into()
            ));
            return;
        }
        self.dialog.pop();
        self.dialog.pop();
        self.gateway_signing_in = true;
        let tx = self.gateway_event_tx.clone();
        self.tokio_handle.spawn(async move {
            let result = oauth::disconnect().await;
            let _ = tx
                .send(super::gateway_recommendation::DeviceSignInEvent::GitHubDisconnected(result));
        });
    }

    pub(super) fn github_account_disconnected(&mut self, result: Result<(), oauth::OAuthError>) {
        self.gateway_signing_in = false;
        if result.is_ok() {
            self.github_credentials_changed();
        }
        self.github_setting_feedback(
            result
                .map(|()| "GitHub account disconnected.")
                .map_err(|error| error.to_string()),
        );
    }

    pub(super) fn github_credentials_changed(&mut self) {
        self.issues_handoff = None;
        self.issues_view.close();
        if self.show_issues {
            self.refresh_issues(RefreshTrigger::Background);
        }
    }

    pub(super) fn toggle_github_approval(&mut self) {
        let previous = self.setup.github.clone();
        self.setup.github.approval_mode = match previous.approval_mode {
            GitHubApprovalMode::AlwaysAsk => GitHubApprovalMode::AskUnlessAllowlisted,
            GitHubApprovalMode::AskUnlessAllowlisted => GitHubApprovalMode::AlwaysAsk,
        };
        self.save_github_settings(previous, "GitHub approval settings saved.");
    }

    pub(super) fn add_github_allowlist_entries(&mut self, input: String) -> bool {
        let added = match issues::parse_allowlist(&input) {
            Ok(added) => added,
            Err(error) => return self.github_setting_feedback(Err(error.into())),
        };
        let previous = self.setup.github.clone();
        issues::extend_allowlist(&mut self.setup.github.allowlist, added);
        self.save_github_settings(previous, "GitHub allowlist saved.")
    }

    pub(super) fn save_github_settings(&mut self, previous: GitHubSettings, message: &str) -> bool {
        if self.setup.save() {
            self.github_setting_feedback(Ok(message))
        } else {
            self.setup.github = previous;
            self.github_setting_feedback(Err("Could not save GitHub settings.".into()))
        }
    }

    pub(super) fn save_github_repository(&mut self, value: String) -> bool {
        let value = match issues::repository_override(&value) {
            Ok(value) => value,
            Err(error) => return self.github_setting_feedback(Err(error.into())),
        };
        let previous = std::mem::replace(&mut self.setup.github.repository, value);
        if !self.setup.save() {
            self.setup.github.repository = previous;
            return self
                .github_setting_feedback(Err("Could not save the repository setting.".into()));
        }
        self.github_setting_feedback(Ok("GitHub repository saved."))
    }

    pub(super) fn save_github_token(&mut self, token: String) -> bool {
        self.github_setting_feedback(issues::save_manual_token(&token))
    }

    fn github_setting_feedback(&mut self, result: Result<&str, String>) -> bool {
        let success = result.is_ok();
        self.toast_state.show(ToastOptions {
            title: Some("GitHub".into()),
            variant: if success {
                ToastVariant::Success
            } else {
                ToastVariant::Error
            },
            message: result.map(str::to_owned).unwrap_or_else(|error| error),
            duration_ms: 4500,
        });
        success
    }
}
