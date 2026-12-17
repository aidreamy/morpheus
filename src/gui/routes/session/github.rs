use std::{path::PathBuf, sync::Arc};

use aiface::connector::Connector;
use gpui::{App, AppContext, Context, Entity, EntityId, Window};
use morpheus::{
    github::{
        GitHubObserver,
        issues::{
            MainAgentReport, ReportDelivery,
            routing::{self, Destination, Routing},
        },
    },
    harness::Mode,
    session::execution::PrimaryHarness,
};

use super::{Chat, agent_loop::TurnInput};

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    Main,
    Background,
    Pane(EntityId),
    NewPane,
}

#[derive(PartialEq, Eq)]
pub(crate) struct GitHubTurnTarget {
    source_session: String,
    kind: TargetKind,
    pub(crate) cwd: PathBuf,
    mode: Mode,
    harness: PrimaryHarness,
    pub(crate) label: String,
}

impl GitHubTurnTarget {
    pub(crate) fn is_main_agent(&self) -> bool {
        self.kind == TargetKind::Main
    }
}

pub(crate) enum GitHubDispatch {
    Main { queued: bool },
    Background(Entity<Chat>),
    Pane(EntityId),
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
        cx: &App,
    ) -> Result<GitHubTurnTarget, &'static str> {
        self.resolve_github_target(settings, None, cx)
    }

    fn resolve_github_target(
        &self,
        settings: &Routing,
        pane_id: Option<EntityId>,
        cx: &App,
    ) -> Result<GitHubTurnTarget, &'static str> {
        let mut cwd = PathBuf::from(self.cwd());
        let (kind, mode, harness, label) = match settings.destination {
            Destination::CurrentSession => {
                let mode = self.prompt.read(cx).main_mode();
                if mode == Mode::Command {
                    return Err(
                        "Choose an agent mode in the current chat, or change Issues destination.",
                    );
                }
                let harness = self.primary_harness().clone();
                let label = format!(
                    "{} · {} · {mode:?}",
                    Destination::CurrentSession.label(),
                    routing::harness_label(&harness)
                );
                (TargetKind::Main, mode, harness, label)
            }
            Destination::BackgroundSession => (
                TargetKind::Background,
                settings.new_mode()?,
                settings.new_harness(),
                settings.summary(),
            ),
            Destination::AvailablePane => {
                let candidates = self
                    .agents
                    .panes
                    .iter()
                    .enumerate()
                    .filter(|(_, pane)| pane_id.is_none_or(|id| pane.id() == id));
                let (index, pane, mode, harness, pane_cwd) = candidates.filter_map(|(index, pane)| {
                    let harness = routing::pane_harness(pane.name(cx));
                    let mode = self.pane_mode(pane, cx);
                    (settings.matches_pane(&harness) && mode != Mode::Command && pane.github_ready(cx))
                        .then(|| (index, pane, mode, harness, pane.cwd(cx)))
                }).min_by_key(|(_, _, _, _, path)| path != &cwd)
                    .ok_or("No matching idle agent pane. Open an agent pane or change Issues destination.")?;
                cwd = pane_cwd;
                let label = format!(
                    "Pane {} · {} · {mode:?}",
                    index + 1,
                    routing::harness_label(&harness)
                );
                (TargetKind::Pane(pane.id()), mode, harness, label)
            }
            Destination::NewPane => {
                self.can_create_issue_pane()?;
                let harness = settings.new_harness();
                routing::pane_agent(&harness)?;
                (
                    TargetKind::NewPane,
                    settings.new_mode()?,
                    harness,
                    settings.summary(),
                )
            }
        };
        Ok(GitHubTurnTarget {
            source_session: self.session.id.clone(),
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
        cx: &App,
    ) -> bool {
        let pane = if let TargetKind::Pane(id) = expected.kind {
            Some(id)
        } else {
            None
        };
        self.resolve_github_target(routing, pane, cx).as_ref() == Ok(expected)
    }

    pub(super) fn github_ready(&self) -> bool {
        !self.is_busy() && self.queue.is_empty()
    }

    pub(crate) fn dispatch_github_report(
        &mut self,
        target: GitHubTurnTarget,
        routing: &Routing,
        report: ReportDelivery,
        cx: &mut Context<Self>,
    ) -> Result<GitHubDispatch, &'static str> {
        if !self.matches_github_target(&target, routing, cx) {
            return Err("The destination changed during review. Review the report again.");
        }
        match (target.kind, report) {
            (TargetKind::Main, ReportDelivery::Reviewed(report)) => {
                let report = MainAgentReport {
                    report: *report,
                    cwd: target.cwd,
                    harness: target.harness,
                    mode: target.mode,
                };
                let queued = !self.github_ready();
                if queued {
                    self.enqueue_github_report(report, cx);
                } else {
                    self.start_main_github_report(report, cx)?;
                }
                Ok(GitHubDispatch::Main { queued })
            }
            (TargetKind::Background, ReportDelivery::Verified(report)) => {
                let mut config = self.config.clone();
                Arc::make_mut(&mut config).cwd = target.cwd.to_string_lossy().into_owned();
                let chat = cx.new(|cx| Chat::new(config, cx));
                let worktree = self.session.main_agent_worktree.clone();
                chat.update(cx, |chat, cx| {
                    chat.session.main_agent_worktree = worktree;
                    chat.session.execution.primary_harness = target.harness;
                    chat.session.execution.primary_mode = Some(target.mode);
                    let external = chat.primary_harness() != &PrimaryHarness::Morpheus;
                    chat.prompt.update(cx, |prompt, _| {
                        prompt.set_primary_harness(external, Some(target.mode));
                    });
                    chat.start_github_report(
                        &target.cwd,
                        target.mode,
                        ReportDelivery::Verified(report),
                        cx,
                    )
                })?;
                Ok(GitHubDispatch::Background(chat))
            }
            (TargetKind::NewPane | TargetKind::Pane(_), ReportDelivery::Verified(report)) => {
                let id = match target.kind {
                    TargetKind::Pane(id) => id,
                    _ => self.create_issue_pane(
                        routing::pane_agent(&target.harness)?,
                        &target.cwd,
                        target.mode,
                        cx,
                    )?,
                };
                let pane = self
                    .agents
                    .panes
                    .iter()
                    .find(|pane| pane.id() == id)
                    .ok_or("The agent pane was closed.")?;
                pane.start_github_report(&target.cwd, target.mode, report, cx)?;
                self.persist_panes(cx);
                Ok(GitHubDispatch::Pane(id))
            }
            _ => Err("The report is unavailable. Open Issues and review it again."),
        }
    }

    pub(super) fn start_main_github_report(
        &mut self,
        report: MainAgentReport,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        report.check_destination(std::path::Path::new(self.cwd()), self.primary_harness())?;
        self.start_github_report(
            &report.cwd,
            report.mode,
            ReportDelivery::Reviewed(Box::new(report.report)),
            cx,
        )
    }

    pub(super) fn start_github_report(
        &mut self,
        cwd: &std::path::Path,
        mode: Mode,
        report: ReportDelivery,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if self.is_busy() || !self.claim_session(cx) || cwd != std::path::Path::new(self.cwd()) {
            return Err(
                "Could not start the report in this chat. Check the destination and try again.",
            );
        }
        self.record_submission(&report.title(), &[], cx);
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
