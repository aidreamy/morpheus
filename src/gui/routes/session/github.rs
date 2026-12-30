use std::{path::PathBuf, sync::Arc};

use aiface::connector::Connector;
use gpui::{AppContext, Context, Entity, EntityId, Window};
use morpheus::{
    github::{
        GitHubObserver,
        issues::{
            self, VerifiedReport,
            routing::{self, Destination, Routing},
        },
    },
    harness::Mode,
    session::execution::PrimaryHarness,
};

use super::{Chat, agent_loop::TurnInput, agents_split::AgentPane};

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    Background,
    Visible,
    NewPane,
    BackgroundAgent,
}

#[derive(PartialEq, Eq)]
pub(crate) struct GitHubTurnTarget {
    kind: TargetKind,
    pub(crate) cwd: PathBuf,
    mode: Mode,
    harness: PrimaryHarness,
    pub(crate) label: String,
}

pub(crate) enum GitHubDispatch {
    Background(Entity<Chat>),
    Visible(Entity<Chat>),
    Pane(EntityId),
    BackgroundAgent { title: String, log: PathBuf },
}

impl Chat {
    pub(crate) fn github_observer(&self) -> Option<GitHubObserver> {
        let config = &self.config;
        let (provider, model) = match config.model.as_deref() {
            Some(model) if !matches!(model, "" | "auto") => (config.provider.as_str(), model),
            _ => {
                let (provider, model) = config.fallbacks.first()?;
                (provider.as_str(), model.as_str())
            }
        };
        let mut connector = Connector::new(provider)
            .ok()?
            .with_service_keyring(morpheus::KEYRING_SERVICE)
            .with_model(model);
        if let Some(url) = config.local_base_urls.get(provider).or_else(|| {
            (provider == config.provider)
                .then_some(config.base_url.as_ref())
                .flatten()
        }) {
            connector = connector.with_base_url(url.clone());
        }
        Some(GitHubObserver::new(connector))
    }

    pub(crate) fn github_target(
        &self,
        settings: &Routing,
    ) -> Result<GitHubTurnTarget, &'static str> {
        let cwd = PathBuf::from(self.cwd());
        let kind = match settings.destination {
            Destination::BackgroundSession => TargetKind::Background,
            Destination::VisibleSession => TargetKind::Visible,
            Destination::NewPane => {
                self.can_create_issue_pane()?;
                TargetKind::NewPane
            }
            Destination::BackgroundAgent => TargetKind::BackgroundAgent,
        };
        let (harness, mode) = settings.resolve_turn()?;
        let label = settings.resolved_summary(&harness);
        Ok(GitHubTurnTarget {
            kind,
            cwd,
            mode,
            harness,
            label,
        })
    }

    pub(crate) fn matches_github_target(
        &self,
        expected: &GitHubTurnTarget,
        routing: &Routing,
    ) -> bool {
        self.github_target(routing).as_ref() == Ok(expected)
    }

    pub(super) fn github_ready(&self) -> bool {
        !self.is_busy() && self.queue.is_empty()
    }

    pub(crate) fn dispatch_github_report(
        &mut self,
        target: GitHubTurnTarget,
        routing: &Routing,
        report: VerifiedReport,
        cx: &mut Context<Self>,
    ) -> Result<GitHubDispatch, String> {
        if !self.matches_github_target(&target, routing) {
            return Err("The destination changed during review. Review the report again.".into());
        }
        let uses_morpheus_turn = match target.kind {
            TargetKind::Background | TargetKind::Visible => true,
            TargetKind::NewPane => {
                routing::pane_agent(&target.harness)? == super::agents_split::MORPHEUS
            }
            TargetKind::BackgroundAgent => false,
        };
        if uses_morpheus_turn {
            let destination_station = morpheus::setup::Setup::load().stations.default;
            if let Some(message) = Chat::remote_station_message_for_station(&destination_station) {
                return Err(message);
            }
        }
        match target.kind {
            TargetKind::Background | TargetKind::Visible => {
                let mut config = self.config.clone();
                Arc::make_mut(&mut config).cwd = target.cwd.to_string_lossy().into_owned();
                let chat = cx.new(|cx| Chat::new(config, cx));
                let worktree = self.session.main_agent_worktree.clone();
                let background = target.kind == TargetKind::Background;
                chat.update(cx, |chat, cx| {
                    if background {
                        if !chat.claim_session(cx) {
                            return Err("Could not create the background session.".to_owned());
                        }
                        let session_id = chat.session_id();
                        issues::start_background_log(
                            session_id,
                            &format!(
                                "Issues background turn: {}\nSession: {session_id}\nMode: {:?}\nHarness: {}\nCheckout: {}",
                                report.title,
                                target.mode,
                                routing::harness_label(&target.harness),
                                target.cwd.display()
                            ),
                        )
                        .map_err(|error| format!("Could not create the background session log: {error}"))?;
                        chat.background_issue_log = Some(session_id.to_owned());
                    }
                    chat.issue_origin = true;
                    chat.session.main_agent_worktree = worktree;
                    chat.session.execution.primary_harness = target.harness;
                    chat.session.execution.primary_mode = Some(target.mode);
                    chat.session.execution.issue_origin = true;
                    let external = chat.primary_harness() != &PrimaryHarness::Morpheus;
                    chat.prompt.update(cx, |prompt, _| {
                        prompt.set_primary_harness(external, Some(target.mode));
                    });
                    chat.start_github_report(&target.cwd, target.mode, report, cx)
                        .map_err(str::to_owned)
                })?;
                Ok(if background {
                    GitHubDispatch::Background(chat)
                } else {
                    GitHubDispatch::Visible(chat)
                })
            }
            TargetKind::NewPane => {
                let id = self
                    .create_issue_pane(
                        routing::pane_agent(&target.harness)?,
                        &target.cwd,
                        target.mode,
                        cx,
                    )
                    .map_err(str::to_owned)?;
                let pane = self
                    .agents
                    .panes
                    .iter()
                    .find(|pane| pane.id() == id)
                    .ok_or("The agent pane was closed.")?;
                if let AgentPane::Morpheus(chat) = pane {
                    chat.update(cx, |chat, _| {
                        chat.issue_origin = true;
                        chat.session.execution.issue_origin = true;
                    });
                }
                pane.start_github_report(&target.cwd, target.mode, report, cx)
                    .map_err(str::to_owned)?;
                self.persist_panes(cx);
                Ok(GitHubDispatch::Pane(id))
            }
            TargetKind::BackgroundAgent => {
                let title = report.title.clone();
                let log = issues::start_background_agent(
                    report,
                    target.mode,
                    target.cwd,
                    target.harness,
                )?;
                Ok(GitHubDispatch::BackgroundAgent { title, log })
            }
        }
    }

    pub(super) fn start_github_report(
        &mut self,
        cwd: &std::path::Path,
        mode: Mode,
        report: VerifiedReport,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if let Some(message) = self.remote_station_message() {
            self.toast(
                crate::component::toast::Toast::new(
                    message,
                    crate::component::toast::ToastVariant::Warning,
                )
                .title("Station")
                .duration(std::time::Duration::from_secs(5)),
                cx,
            );
            return Err("The selected station cannot run turns yet.");
        }
        if self.is_busy() || !self.claim_session(cx) || cwd != std::path::Path::new(self.cwd()) {
            return Err(
                "Could not start the report in this chat. Check the destination and try again.",
            );
        }
        self.record_submission(&report.title, &[], cx);
        self.persist(None);
        self.run_turn(TurnInput::GitHub { mode, report }, cx);
        Ok(())
    }

    pub(crate) fn focus_issue_pane(
        &mut self,
        pane: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_agent(pane, window, cx);
    }
}
