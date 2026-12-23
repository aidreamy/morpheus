mod render;

use std::path::PathBuf;

use gpui::{
    AppContext, Context, Entity, EventEmitter, FocusHandle, ScrollHandle, WeakEntity, Window,
};
use morpheus::{
    assembly::agent_runtime,
    github::{
        GitHubReport, ReportAssessment,
        dashboard::{Evidence, Metric, Row, RowAction},
        issues::{self, CheckedReport, Loaded, Problem, RulePreview, VerifiedReport},
    },
    setup::{GitHubSettings, Setup},
};
use tokio::{sync::oneshot, task::AbortHandle};

use super::session::{Chat, GitHubDispatch, GitHubTurnTarget};
use crate::component::{
    prompt::Prompt,
    toast::{Toast, ToastVariant},
};

pub(crate) enum Navigate {
    Settings,
    Send,
}

struct Job {
    id: u64,
    abort: AbortHandle,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

#[derive(Clone, Copy)]
struct Selection {
    panel: usize,
    row: usize,
}

#[derive(Clone, Copy)]
enum ReportSelection {
    Finding(Selection, usize),
    Inbox(usize),
}

enum Page {
    Dashboard,
    Row(Selection),
    Evidence(Selection, usize),
    Draft(Selection),
    Rule(Selection, RulePreview),
    Report(usize),
    EditReport(usize, Entity<Prompt>),
    Review(ReportSelection, Review),
}

#[derive(Clone, Copy)]
enum OverlayKind {
    History,
    MetricHelp(Metric),
}

struct Overlay {
    kind: OverlayKind,
    focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    scroll: ScrollHandle,
}

enum Review {
    Checking,
    Failed(String),
    Checked(Box<(GitHubTurnTarget, CheckedReport)>),
    Sending,
    Dispatching(GitHubTurnTarget, VerifiedReport),
}

pub(crate) struct Issues {
    chat: WeakEntity<Chat>,
    cwd: PathBuf,
    settings: GitHubSettings,
    credential_revision: u64,
    active: bool,
    focus: FocusHandle,
    metric_focus: [FocusHandle; Metric::ALL.len()],
    overlay: Option<Overlay>,
    dashboard_scroll: ScrollHandle,
    detail_scroll: ScrollHandle,
    page: Page,
    row_limits: [usize; Metric::ALL.len()],
    inbox_limit: usize,
    draft: Option<String>,
    loaded: Option<Loaded>,
    problem: Option<Problem>,
    feedback: Option<String>,
    refresh_job: Option<Job>,
    detail_job: Option<Job>,
    sequence: u64,
    #[cfg(debug_assertions)]
    mock: Option<Result<tempfile::TempDir, Problem>>,
}

impl EventEmitter<Navigate> for Issues {}

impl Issues {
    pub(crate) fn new(chat: &Entity<Chat>, mock: bool, cx: &mut Context<Self>) -> Self {
        #[cfg(not(debug_assertions))]
        let _ = mock;
        #[cfg(debug_assertions)]
        let mock = mock.then(|| {
            tempfile::Builder::new()
                .prefix("morpheus-gui-issues-")
                .tempdir()
                .map_err(|_| {
                    Problem::new(
                        "Could not open the Issues mock",
                        "Check that the temporary directory is writable.",
                    )
                })
        });

        let view = Self {
            cwd: PathBuf::from(chat.read(cx).cwd()),
            chat: chat.downgrade(),
            settings: Setup::load().github,
            credential_revision: super::settings::github::credential_revision(),
            active: false,
            focus: cx.focus_handle(),
            metric_focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            overlay: None,
            dashboard_scroll: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
            page: Page::Dashboard,
            row_limits: [render::ROWS_PER_PAGE; Metric::ALL.len()],
            inbox_limit: render::ROWS_PER_PAGE,
            draft: None,
            loaded: None,
            problem: None,
            feedback: None,
            refresh_job: None,
            detail_job: None,
            sequence: 0,
            #[cfg(debug_assertions)]
            mock,
        };
        cx.observe(chat, |this, chat, cx| {
            if !this.active {
                return;
            }
            if this.cwd != std::path::Path::new(chat.read(cx).cwd()) {
                this.refresh(false, cx);
            } else if let Page::Review(_, Review::Checked(checked)) = &this.page
                && !chat
                    .read(cx)
                    .matches_github_target(&checked.0, &this.settings.delegation)
            {
                this.fail_review(
                    "Session changed during report review. Start the review again.",
                    cx,
                );
            }
        })
        .detach();

        view
    }

    pub(crate) fn belongs_to(&self, chat: &Entity<Chat>, mock: bool) -> bool {
        self.chat.entity_id() == chat.entity_id() && self.mock_active() == mock
    }

    pub(crate) fn enter(&mut self, cx: &mut Context<Self>) {
        self.active = true;
        self.refresh(false, cx);
    }

    pub(crate) fn leave(&mut self, cx: &mut Context<Self>) {
        self.active = false;
        self.overlay = None;
        self.draft = None;
        self.change_page(Page::Dashboard, cx);
        if self.loaded.as_ref().is_some_and(|data| data.private) {
            self.loaded = None;
        }
    }

    pub(crate) fn focus_handle(&self, _: &gpui::App) -> gpui::FocusHandle {
        self.focus.clone()
    }

    fn focus(&self, window: &mut Window, cx: &mut gpui::App) {
        self.focus_handle(cx).focus(window, cx);
    }

    fn mock_active(&self) -> bool {
        #[cfg(debug_assertions)]
        {
            self.mock.is_some()
        }
        #[cfg(not(debug_assertions))]
        {
            false
        }
    }

    fn refresh(&mut self, requested: bool, cx: &mut Context<Self>) {
        let Some(chat) = self.chat.upgrade() else {
            return;
        };
        let cwd = PathBuf::from(chat.read(cx).cwd());
        let settings = Setup::load().github;
        let credential_revision = super::settings::github::credential_revision();
        let source_changed = self.cwd != cwd
            || self.settings.repository.trim() != settings.repository.trim()
            || self.credential_revision != credential_revision;
        self.settings = settings;
        self.credential_revision = credential_revision;
        if source_changed {
            self.loaded = None;
            self.refresh_job = None;
            self.dashboard_scroll = ScrollHandle::new();
            self.row_limits.fill(render::ROWS_PER_PAGE);
            self.inbox_limit = render::ROWS_PER_PAGE;
        } else if self.refresh_job.is_some()
            || (!requested
                && self.problem.is_none()
                && self.loaded.as_ref().is_some_and(Loaded::is_fresh_public))
        {
            return;
        }
        self.cwd = cwd.clone();
        self.draft = None;
        self.overlay = None;
        self.change_page(Page::Dashboard, cx);
        self.problem = None;

        #[cfg(debug_assertions)]
        if let Some(mock) = &self.mock {
            let root = match mock {
                Ok(root) => root.path(),
                Err(problem) => {
                    self.problem = Some(*problem);
                    return;
                }
            };
            let (snapshot, history) = morpheus::github::dashboard::mock::sample();
            self.loaded = Some(Loaded {
                snapshot,
                history,
                repository_id: 1.try_into().expect("fixture ID"),
                rule_root: Some(root.to_owned()),
                cached: false,
                private: false,
                history_problem: None,
            });
            return;
        }

        self.sequence += 1;
        let id = self.sequence;
        let configured = self.settings.repository.trim().to_owned();
        let (publish_initial, initial) = oneshot::channel();
        let worker = agent_runtime().spawn(async move {
            super::settings::github::wait_for_account().await;
            issues::load(cwd, configured, publish_initial).await
        });
        self.refresh_job = Some(Job {
            id,
            abort: worker.abort_handle(),
        });
        cx.spawn(async move |view, cx| {
            if let Ok(initial) = initial.await {
                let _ = view.update(cx, |this, cx| {
                    if this.refresh_job.as_ref().is_some_and(|job| job.id == id) {
                        if initial.apply(&mut this.loaded) && !matches!(this.page, Page::Dashboard)
                        {
                            this.draft = None;
                            this.change_page(Page::Dashboard, cx);
                        }
                        cx.notify();
                    }
                });
            }
            let result = worker.await.unwrap_or(Err(Problem::new(
                "Refresh interrupted",
                "Try refreshing again.",
            )));
            let _ = view.update(cx, |this, cx| this.finish_refresh(id, result, cx));
        })
        .detach();
    }

    fn finish_refresh(&mut self, id: u64, result: Result<Loaded, Problem>, cx: &mut Context<Self>) {
        if self.refresh_job.as_ref().is_none_or(|job| job.id != id) {
            return;
        }
        self.refresh_job = None;
        match result {
            Ok(mut data) => {
                data.reuse_history(self.loaded.as_mut());
                self.loaded = (!data.private || self.active).then_some(data);
                self.row_limits.fill(render::ROWS_PER_PAGE);
                if !matches!(self.page, Page::Dashboard) {
                    self.draft = None;
                    self.change_page(Page::Dashboard, cx);
                }
            }
            Err(problem) => {
                if self
                    .loaded
                    .as_ref()
                    .is_some_and(|data| !problem.retains_snapshot(data))
                {
                    self.loaded = None;
                    self.overlay = None;
                    self.change_page(Page::Dashboard, cx);
                }
                self.problem = Some(problem);
            }
        }
        cx.notify();
    }

    fn change_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.detail_job = None;
        self.detail_scroll = ScrollHandle::new();
        self.page = page;
        self.feedback = None;
        cx.notify();
    }

    pub(crate) fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.close_overlay(window, cx) {
            return true;
        }
        let page = match self.page {
            Page::Dashboard => return false,
            Page::Row(_) => Page::Dashboard,
            Page::Report(_) => {
                self.draft = None;
                Page::Dashboard
            }
            Page::Evidence(selection, _) | Page::Draft(selection) | Page::Rule(selection, _) => {
                Page::Row(selection)
            }
            Page::EditReport(index, _) | Page::Review(ReportSelection::Inbox(index), _) => {
                Page::Report(index)
            }
            Page::Review(ReportSelection::Finding(selection, index), _) => {
                Page::Evidence(selection, index)
            }
        };
        self.change_page(page, cx);
        self.focus(window, cx);
        true
    }

    fn open_overlay(&mut self, kind: OverlayKind, window: &mut Window, cx: &mut Context<Self>) {
        let return_focus = window.focused(cx);
        let focus = cx.focus_handle().tab_stop(true);
        focus.focus(window, cx);
        self.overlay = Some(Overlay {
            kind,
            focus,
            return_focus,
            scroll: ScrollHandle::new(),
        });
        cx.notify();
    }

    fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(overlay) = self.overlay.take() else {
            return false;
        };
        overlay
            .return_focus
            .as_ref()
            .unwrap_or(&self.focus)
            .focus(window, cx);
        cx.notify();
        true
    }

    fn row(&self, selection: Selection) -> Option<&Row> {
        self.loaded
            .as_ref()?
            .snapshot
            .panels
            .get(selection.panel)?
            .rows
            .get(selection.row)
    }

    fn evidence(&self, selection: Selection, index: usize) -> Option<&Evidence> {
        self.row(selection)?.evidence.get(index)
    }

    fn inbox_report(&self, index: usize) -> Option<&GitHubReport> {
        self.loaded
            .as_ref()?
            .snapshot
            .inbox
            .as_ref()?
            .reports
            .get(index)
    }

    fn export_feedback(&self, result: std::io::Result<PathBuf>, cx: &mut Context<Self>) {
        let (message, variant) = match result {
            Ok(path) => (
                format!("Exported {}", path.display()),
                ToastVariant::Success,
            ),
            Err(error) => (
                format!("Could not export Markdown. {error}"),
                ToastVariant::Error,
            ),
        };
        let _ = self.chat.update(cx, |chat, cx| {
            chat.toast(Toast::new(message, variant).title("Issues"), cx);
        });
    }

    fn edit_report(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(report) = self.inbox_report(index) else {
            return;
        };
        let text = self.draft.clone().unwrap_or_else(|| report.draft_text());
        let editor = cx.new(|cx| {
            let mut editor = Prompt::multiline_field("Delegation draft", cx);
            editor.set_text(text, cx);
            editor
        });
        editor.read(cx).focus_handle(cx).focus(window, cx);
        self.change_page(Page::EditReport(index, editor), cx);
    }

    fn save_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Page::EditReport(index, ref editor) = self.page {
            self.draft = Some(editor.read(cx).value().to_owned());
            self.change_page(Page::Report(index), cx);
            self.focus(window, cx);
        }
    }

    fn can_review(&self) -> bool {
        !self.mock_active()
            && self.refresh_job.is_none()
            && self.problem.is_none()
            && self.loaded.as_ref().is_some_and(Loaded::can_send_report)
    }

    fn review(&mut self, selection: ReportSelection, window: &mut Window, cx: &mut Context<Self>) {
        let report = match selection {
            ReportSelection::Inbox(index) => self.inbox_report(index).cloned(),
            ReportSelection::Finding(_, _) => None,
        };
        let reference = match selection {
            ReportSelection::Inbox(_) => report.as_ref().map(GitHubReport::reference),
            ReportSelection::Finding(selection, index) => self
                .evidence(selection, index)
                .map(|evidence| evidence.report),
        };
        let source = self
            .can_review()
            .then(|| {
                self.loaded
                    .as_ref()?
                    .report_source(self.cwd.clone(), &self.settings, reference?)
            })
            .flatten();
        self.change_page(Page::Review(selection, Review::Checking), cx);
        self.focus(window, cx);

        let Some(source) = source else {
            self.fail_review(
                "Refresh Issues from the current chat’s GitHub checkout.",
                cx,
            );
            return;
        };
        let Some(chat) = self.chat.upgrade() else {
            self.fail_review("The chat was closed.", cx);
            return;
        };
        let chat = chat.read(cx);
        let target = match chat.github_target(&self.settings.delegation) {
            Ok(target) => target,
            Err(error) => {
                self.fail_review(error, cx);
                return;
            }
        };
        let observer = (self.settings.approval_mode
            == morpheus::setup::GitHubApprovalMode::AskUnlessAllowlisted)
            .then(|| chat.github_observer())
            .flatten();

        self.sequence += 1;
        let id = self.sequence;
        let draft = self.draft.clone();
        let worker = agent_runtime().spawn(async move {
            match report {
                Some(report) => source.review_draft(observer.as_ref(), report, draft).await,
                None => source.review(observer.as_ref()).await,
            }
        });
        self.detail_job = Some(Job {
            id,
            abort: worker.abort_handle(),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = worker.await;
            let _ = cx.update(|_, cx| {
                view.update(cx, |this, cx| {
                    if this.detail_job.as_ref().is_none_or(|job| job.id != id) {
                        return;
                    }
                    match result {
                        Ok(Ok(checked)) => {
                        if this.chat.upgrade().is_none_or(|chat| !chat.read(cx).matches_github_target(&target, &this.settings.delegation)) {
                            this.fail_review("The chat changed during report review. Start the review again.", cx);
                            return;
                        }
                            let automatic =
                                matches!(checked.review.assessment(), ReportAssessment::Ready(_));
                            this.change_page(
                                Page::Review(
                                    selection,
                                    Review::Checked(Box::new((target, checked))),
                                ),
                                cx,
                            );
                            if automatic {
                                this.send_review(false, cx);
                            }
                        }
                        Ok(Err(error)) => this.fail_review(error.to_string(), cx),
                        Err(_) => this.fail_review("Report check interrupted. Try again.", cx),
                    }
                })
            });
        })
        .detach();
    }

    pub(crate) fn fail_review(&mut self, error: impl Into<String>, cx: &mut Context<Self>) {
        if let Page::Review(selection, _) = self.page {
            self.change_page(Page::Review(selection, Review::Failed(error.into())), cx);
        }
    }

    fn send_review(&mut self, human_approved: bool, cx: &mut Context<Self>) {
        let Page::Review(selection, Review::Checked(checked)) = &self.page else {
            return;
        };
        if !matches!(
            (checked.1.review.assessment(), human_approved),
            (ReportAssessment::Ready(_), false)
                | (ReportAssessment::AwaitingHumanApproval(_), true)
        ) {
            return;
        }
        let selection = *selection;
        let Page::Review(_, Review::Checked(checked)) =
            std::mem::replace(&mut self.page, Page::Dashboard)
        else {
            unreachable!()
        };
        let (target, checked) = *checked;
        let Some(report) = checked.into_handoff(human_approved) else {
            self.change_page(
                Page::Review(
                    selection,
                    Review::Failed("The reviewed report is unavailable.".into()),
                ),
                cx,
            );
            return;
        };
        self.change_page(Page::Review(selection, Review::Sending), cx);
        let cwd = target.cwd.clone();
        let worker = agent_runtime().spawn(async move { report.verify_for(&cwd).await });
        self.sequence += 1;
        let id = self.sequence;
        self.detail_job = Some(Job {
            id,
            abort: worker.abort_handle(),
        });
        cx.spawn(async move |view, cx| {
            let result = worker
                .await
                .unwrap_or_else(|_| Err("Report verification interrupted. Try again.".into()));
            let _ = view.update(cx, |this, cx| {
                if this.detail_job.as_ref().is_none_or(|job| job.id != id) {
                    return;
                }
                match result {
                    Ok(report) => {
                        this.change_page(
                            Page::Review(selection, Review::Dispatching(target, report)),
                            cx,
                        );
                        cx.emit(Navigate::Send);
                    }
                    Err(error) => this.fail_review(error, cx),
                }
            });
        })
        .detach();
    }

    pub(crate) fn dispatch_review(
        &mut self,
        chat: &Entity<Chat>,
        cx: &mut Context<Self>,
    ) -> Option<GitHubDispatch> {
        if self.chat.entity_id() != chat.entity_id() {
            self.fail_review(
                "The chat changed during report review. Review the report again.",
                cx,
            );
            return None;
        }
        let Page::Review(selection, Review::Dispatching(..)) = &self.page else {
            return None;
        };
        let selection = *selection;
        let Page::Review(_, Review::Dispatching(target, report)) =
            std::mem::replace(&mut self.page, Page::Dashboard)
        else {
            unreachable!()
        };
        let result = chat.update(cx, |chat, cx| {
            chat.dispatch_github_report(target, &self.settings.delegation, report, cx)
        });
        match result {
            Ok(destination) => Some(destination),
            Err(error) => {
                self.change_page(Page::Review(selection, Review::Failed(error)), cx);
                None
            }
        }
    }

    fn rule_context(&self) -> Option<(PathBuf, morpheus::github::Repository)> {
        let data = self.loaded.as_ref()?;
        Some((data.rule_root.clone()?, data.snapshot.repository.clone()))
    }

    fn prepare(&mut self, selection: Selection, window: &mut Window, cx: &mut Context<Self>) {
        if self.detail_job.is_some() {
            return;
        }
        let Some(row) = self.row(selection) else {
            return;
        };
        let practice = match &row.action {
            RowAction::None => return,
            RowAction::Rule(practice) => practice,
            RowAction::Draft { .. } => {
                self.change_page(Page::Draft(selection), cx);
                self.focus(window, cx);
                return;
            }
        };
        let Some((expected_root, repository)) = self.rule_context() else {
            return;
        };
        let cwd = self.cwd.clone();
        let mock = self.mock_active();
        let practice = practice.clone();
        let worker = agent_runtime().spawn(async move {
            let root = check_rule_root(&cwd, expected_root, &repository, mock).await?;
            tokio::task::spawn_blocking(move || RulePreview::read(&root, &practice))
                .await
                .map_err(|_| "Rule preview interrupted.".to_owned())?
                .map_err(|error| error.to_string())
        });
        self.sequence += 1;
        let id = self.sequence;
        self.detail_job = Some(Job {
            id,
            abort: worker.abort_handle(),
        });
        self.focus(window, cx);
        self.feedback = Some("Preparing rule preview…".into());
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let result = worker
                .await
                .unwrap_or_else(|_| Err("Rule preview interrupted.".into()));
            let _ = cx.update(|window, cx| {
                view.update(cx, |this, cx| {
                    if this.detail_job.as_ref().is_none_or(|job| job.id != id) {
                        return;
                    }
                    this.detail_job = None;
                    match result {
                        Ok(Some(preview)) => {
                            this.change_page(Page::Rule(selection, preview), cx);
                            this.focus(window, cx);
                        }
                        Ok(None) => {
                            this.feedback = Some("This rule is already in AGENTS.md.".into())
                        }
                        Err(error) => this.feedback = Some(error),
                    }
                    cx.notify();
                })
            });
        })
        .detach();
    }

    fn apply_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.detail_job.is_some() {
            return;
        }
        let Some((expected_root, repository)) = self.rule_context() else {
            return;
        };
        let Page::Rule(_, preview) = &self.page else {
            return;
        };
        if !preview.creates_file() {
            return;
        }
        let preview = preview.clone();
        let cwd = self.cwd.clone();
        let mock = self.mock_active();
        let worker = agent_runtime().spawn(async move {
            check_rule_root(&cwd, expected_root, &repository, mock).await?;
            tokio::task::spawn_blocking(move || preview.apply())
                .await
                .map_err(|_| "Rule creation interrupted.".to_owned())?
                .map_err(|error| error.to_string())
        });
        self.sequence += 1;
        let id = self.sequence;
        self.detail_job = Some(Job {
            id,
            abort: worker.abort_handle(),
        });
        self.focus(window, cx);
        self.feedback = Some("Creating AGENTS.md…".into());
        cx.notify();
        cx.spawn(async move |view, cx| {
            let result = worker
                .await
                .unwrap_or_else(|_| Err("Rule creation interrupted.".into()));
            let _ = view.update(cx, |this, cx| {
                if this.detail_job.as_ref().is_none_or(|job| job.id != id) {
                    return;
                }
                this.detail_job = None;
                if let Page::Rule(selection, _) = this.page
                    && result.is_ok()
                {
                    this.change_page(Page::Row(selection), cx);
                }
                this.feedback = Some(match result {
                    Ok(()) => "Rule saved to AGENTS.md.".into(),
                    Err(error) => error,
                });
                cx.notify();
            });
        })
        .detach();
    }
}

async fn check_rule_root(
    cwd: &std::path::Path,
    expected: PathBuf,
    repository: &morpheus::github::Repository,
    mock: bool,
) -> Result<PathBuf, String> {
    if mock {
        return Ok(expected);
    }
    let current = issues::verified_rule_root(cwd, repository)
        .await
        .map_err(|error| error.to_string())?;
    if current != expected {
        return Err("The checkout changed. Refresh Issues and prepare the rule again.".into());
    }
    Ok(current)
}
