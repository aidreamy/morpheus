use ratatui::layout::Rect;

use crate::routes::issues::{Action, GITHUB_TOKEN_KEY, RefreshTrigger};
use crate::ui::{
    dialogs::DialogType,
    toast::{ToastOptions, ToastVariant},
};
use morpheus::github::Repository;

use super::App;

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
        self.issues_view.close();
        self.prompt_view.focus();
    }

    pub(super) fn run_issues_action(&mut self, action: Action) {
        match action {
            Action::Back if self.issues_view.close_overlay() => {}
            Action::Back => self.close_issues(),
            Action::Refresh => self.refresh_issues(RefreshTrigger::Requested),
            action => self.issues_view.activate(action),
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
