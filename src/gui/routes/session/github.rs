use aiface::connector::{Connector, ToolCallMode, resolved_provider_base_url};
use gpui::{App, Context};
use morpheus::{
    KEYRING_SERVICE,
    github::{GitHubObserver, issues::ReportHandoff},
    harness::Mode,
};

use super::{Chat, TurnInput};
use crate::routes::settings::github::credential_revision;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct GitHubTurnTarget {
    session: String,
    cwd: String,
    pub(super) mode: Mode,
    provider: String,
    model: String,
    base_url: Option<String>,
    resolved_endpoint: String,
    tool_call_mode: ToolCallMode,
    credential_revision: u64,
}

impl GitHubTurnTarget {
    pub(crate) fn observer(&self) -> Result<GitHubObserver, &'static str> {
        let mut connector = Connector::new(&self.provider)
            .map_err(
                |_| "The chat provider is unavailable. Check the model and provider connection.",
            )?
            .with_service_keyring(KEYRING_SERVICE)
            .with_model(&self.model);
        if let Some(url) = &self.base_url {
            connector = connector.with_base_url(url.clone());
        }
        Ok(GitHubObserver::new(connector))
    }
}

impl Chat {
    fn github_destination(&self, cx: &App) -> Option<GitHubTurnTarget> {
        let mode = self.prompt.read(cx).main_mode();
        if !matches!(mode, Mode::Ask | Mode::Build) || self.is_agent_pane {
            return None;
        }
        let config = &self.config;
        let model = config
            .model
            .as_ref()
            .filter(|model| !matches!(model.as_str(), "" | "auto"))?;
        Some(GitHubTurnTarget {
            session: self.session.id.clone(),
            cwd: config.cwd.clone(),
            mode,
            provider: config.provider.clone(),
            model: model.clone(),
            base_url: config.base_url.clone(),
            resolved_endpoint: config
                .base_url
                .clone()
                .unwrap_or_else(|| resolved_provider_base_url(&config.provider).into_owned()),
            tool_call_mode: config.tool_call_mode,
            credential_revision: credential_revision(),
        })
    }

    pub(crate) fn github_target(&self, cx: &App) -> Result<GitHubTurnTarget, &'static str> {
        if self.is_busy() || self.attention().is_some() {
            return Err("Use an idle Ask or Build chat and finish any pending requests.");
        }
        if self.prompt.read(cx).has_images() {
            return Err("Send or remove the pending image attachments before reviewing a report.");
        }
        if !matches!(self.prompt.read(cx).main_mode(), Mode::Ask | Mode::Build) {
            return Err("Switch the chat to Ask or Build to send reports.");
        }
        self.github_destination(cx)
            .ok_or("Choose a concrete chat model that supports native tool calls.")
    }

    pub(crate) fn matches_github_target(&self, expected: &GitHubTurnTarget, cx: &App) -> bool {
        self.github_target(cx).as_ref() == Ok(expected)
    }

    pub(crate) fn start_github_report(
        &mut self,
        target: GitHubTurnTarget,
        report: ReportHandoff,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if !self.matches_github_target(&target, cx) {
            return Err("The chat changed during report review. Start the review again.");
        }
        if !self.claim_session(cx) {
            return Err("Could not reserve the chat session. Try again.");
        }
        let mut target = target;
        target.session.clone_from(&self.session.id);
        self.run_turn(TurnInput::GitHub(Box::new((target, report))), cx);
        Ok(())
    }

    pub(super) fn accept_github_report(
        &mut self,
        target: &GitHubTurnTarget,
        title: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if self.turn.as_ref().is_none_or(|turn| turn.stopping) {
            return Err("Report sending was cancelled.");
        }
        if self.attention().is_some()
            || self.prompt.read(cx).has_images()
            || self.github_destination(cx).as_ref() != Some(target)
        {
            return Err("The chat changed before the report could be sent. Review it again.");
        }
        self.record_submission(title, &[], cx);
        cx.notify();
        Ok(())
    }
}
