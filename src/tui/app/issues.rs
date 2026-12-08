use aiface::connector::Connector;
use ratatui::layout::Rect;

use crate::routes::issues::{Action, GITHUB_TOKEN_KEY, RefreshTrigger};
use crate::ui::{
    dialogs::DialogType,
    toast::{ToastOptions, ToastVariant},
};
use morpheus::github::{GitHubIdentity, GitHubObserver, Repository};
use morpheus::harness::Mode;
use morpheus::setup::{GitHubApprovalMode, GitHubSettings};

use super::App;

#[derive(PartialEq, Eq)]
pub(super) struct HandoffTarget {
    session: Option<String>,
    cwd: std::path::PathBuf,
    mode: Mode,
    provider: String,
    model: Option<String>,
    base_url: Option<String>,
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
            action => self.issues_view.activate(action),
        }
    }

    fn issues_handoff_target(&self) -> HandoffTarget {
        HandoffTarget {
            session: self.state.current_session_id.clone(),
            cwd: self.state.main_agent_cwd(),
            mode: self.state.mode,
            provider: self.llm_config.provider.clone(),
            model: self.llm_config.model.clone(),
            base_url: self.base_url_for(&self.llm_config.provider),
            settings: self.setup.github.clone(),
        }
    }

    fn issues_handoff_available(&self) -> bool {
        self.show_issues
            && matches!(self.state.status, crate::types::SessionStatus::Idle)
            && matches!(self.state.mode, Mode::Ask | Mode::Build)
            && !self.manual_compaction_active
            && !self.permission_dialog.visible
            && !self.dialog.visible()
            && !self.free_gateway_dialog.visible
            && self.pending_user_images.is_empty()
    }

    fn check_issue_for_handoff(&mut self, index: usize) {
        if !self.issues_handoff_available() {
            self.issues_view.fail_review(
                "Session unavailable for report review",
                "Use an idle Ask or Build session and finish any pending dialogs or attachments.",
            );
            return;
        }
        let target = self.issues_handoff_target();
        let Some(model) = target
            .model
            .as_deref()
            .filter(|model| !matches!(*model, "" | "auto"))
        else {
            self.issues_view.fail_review(
                "Select a model for report review",
                "Choose a concrete session model that supports native tool calls.",
            );
            return;
        };
        let Ok(connector) = Connector::new(&target.provider) else {
            self.issues_view.fail_review(
                "Session provider unavailable",
                "Check the session model and provider connection before sending reports.",
            );
            return;
        };
        let mut connector = connector
            .with_service_keyring(morpheus::KEYRING_SERVICE)
            .with_model(model);
        if let Some(url) = &target.base_url {
            connector = connector.with_base_url(url.clone());
        }
        if self.issues_view.check_report(
            index,
            target.cwd.clone(),
            &target.settings,
            GitHubObserver::new(connector),
            &self.tokio_handle,
        ) {
            self.issues_handoff = Some(target);
        } else {
            self.issues_view.fail_review(
                "Source unavailable for handoff",
                "Refresh Issues from the current session's GitHub checkout.",
            );
        }
    }

    pub(super) fn finish_issues_handoff(&mut self, human_approved: bool) {
        let Some(target) = &self.issues_handoff else {
            return;
        };
        if !self.show_issues || !self.issues_view.has_report_review() {
            self.issues_handoff = None;
            return;
        }
        if !self.issues_handoff_available() || &self.issues_handoff_target() != target {
            self.issues_handoff = None;
            self.issues_view.fail_review(
                "Session changed during report review",
                "Start the report review again from the current session.",
            );
            return;
        }
        if let Some(report) = self.issues_view.take_delegation(human_approved) {
            self.close_issues();
            self.start_github_report_turn(report);
        }
    }

    pub(super) fn open_github_repository_input(&mut self) {
        self.dialog.show(DialogType::GitHubRepositoryInput {
            input: self.setup.github.repository.clone(),
            cursor_pos: self.setup.github.repository.len(),
        });
    }

    pub(super) fn open_github_token_input(&mut self) {
        self.dialog.show(DialogType::ApiKeyInput {
            provider: "GitHub Issues".into(),
            env_var: GITHUB_TOKEN_KEY.into(),
            input: String::new(),
            cursor_pos: 0,
            device_login: false,
        });
    }

    pub(super) fn toggle_github_approval_mode(&mut self) {
        use GitHubApprovalMode::*;
        let previous = self.setup.github.approval_mode;
        self.setup.github.approval_mode = match previous {
            AlwaysAsk => AskUnlessAllowlisted,
            AskUnlessAllowlisted => AlwaysAsk,
        };
        let result = if self.setup.save() {
            Ok("GitHub approval policy saved.")
        } else {
            self.setup.github.approval_mode = previous;
            Err("Could not save the approval policy.".into())
        };
        self.github_setting_feedback(result);
    }

    pub(super) fn open_github_allowlist_input(&mut self) {
        let input = self
            .setup
            .github
            .allowlist
            .iter()
            .map(GitHubIdentity::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        self.dialog.show(DialogType::GitHubAllowlistInput {
            cursor_pos: input.len(),
            input,
        });
    }

    pub(super) fn save_github_allowlist(&mut self, value: String) -> bool {
        let allowlist = value
            .split(|ch: char| ch.is_whitespace() || ch == ',')
            .filter(|entry| !entry.is_empty())
            .map(str::parse::<GitHubIdentity>)
            .collect::<Result<Vec<_>, _>>();
        let mut allowlist = match allowlist {
            Ok(allowlist) => allowlist,
            Err(error) => return self.github_setting_feedback(Err(error.into())),
        };
        let mut seen = std::collections::HashSet::new();
        allowlist.retain(|identity| seen.insert(*identity));
        let previous = std::mem::replace(&mut self.setup.github.allowlist, allowlist);
        if !self.setup.save() {
            self.setup.github.allowlist = previous;
            return self
                .github_setting_feedback(Err("Could not save the GitHub allowlist.".into()));
        }
        self.github_setting_feedback(Ok("GitHub allowlist saved."))
    }

    pub(super) fn save_github_repository(&mut self, value: String) -> bool {
        if !value.is_empty() && Repository::from_slug(&value).is_err() {
            return self.github_setting_feedback(Err(
                "Enter owner/repository or leave the field blank.".into(),
            ));
        }
        let previous = std::mem::replace(&mut self.setup.github.repository, value);
        if !self.setup.save() {
            self.setup.github.repository = previous;
            return self
                .github_setting_feedback(Err("Could not save the repository setting.".into()));
        }
        self.github_setting_feedback(Ok("GitHub repository saved."))
    }

    pub(super) fn save_github_token(&mut self, token: String) -> bool {
        if token.bytes().any(|byte| !byte.is_ascii_graphic()) {
            return self.github_setting_feedback(Err(
                "Enter a GitHub access token without spaces.".into(),
            ));
        }
        let result =
            keyring::Entry::new(morpheus::KEYRING_SERVICE, GITHUB_TOKEN_KEY).and_then(|entry| {
                if token.is_empty() {
                    match entry.delete_credential() {
                        Ok(()) | Err(keyring::Error::NoEntry) => Ok("Saved GitHub token cleared."),
                        Err(error) => Err(error),
                    }
                } else {
                    entry
                        .set_password(&token)
                        .map(|()| "GitHub token saved to the OS keyring.")
                }
            });
        self.github_setting_feedback(result.map_err(|error| format!("OS keyring: {error}")))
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
