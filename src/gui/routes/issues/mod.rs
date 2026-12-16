mod render;

use std::path::PathBuf;

use gpui::{Context, Entity, EventEmitter, FocusHandle, ScrollHandle, WeakEntity, Window};
use morpheus::{
    assembly::agent_runtime,
    github::{
        ReportAssessment,
        dashboard::{Evidence, Row, RowAction},
        issues::{self, CheckedReport, Loaded, Problem, RulePreview},
    },
    setup::{GitHubSettings, Setup},
};
use tokio::{sync::oneshot, task::AbortHandle};

use super::session::{Chat, GitHubTurnTarget};

pub(crate) enum Navigate {
    Settings,
    Send { human_approved: bool },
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

enum Page {
    Dashboard,
    Metric(usize),
    History,
    Row(Selection),
    Evidence(Selection, usize),
    Draft(Selection),
    Rule(Selection, RulePreview),
    Review(Selection, usize, Review),
}

enum Review {
    Checking,
    Failed(String),
    Checked(Box<(GitHubTurnTarget, CheckedReport)>),
}

pub(crate) struct Issues {
    chat: WeakEntity<Chat>,
    cwd: PathBuf,
    settings: GitHubSettings,
    focus: FocusHandle,
    dashboard_scroll: ScrollHandle,
    detail_scroll: ScrollHandle,
    page: Page,
    row_limits: [usize; 4],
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

        let mut view = Self {
            cwd: PathBuf::from(chat.read(cx).cwd()),
            chat: chat.downgrade(),
            settings: Setup::load().github,
            focus: cx.focus_handle(),
            dashboard_scroll: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
            page: Page::Dashboard,
            row_limits: [render::ROWS_PER_PAGE; 4],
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
            if this.cwd != std::path::Path::new(chat.read(cx).cwd()) {
                this.refresh(cx);
            } else if let Page::Review(_, _, Review::Checked(checked)) = &this.page
                && !chat.read(cx).matches_github_target(&checked.0, cx)
            {
                this.fail_review(
                    "Session changed during report review. Start the review again.",
                    cx,
                );
            }
        })
        .detach();

        view.refresh(cx);
        view
    }

    pub(crate) fn focus_handle(&self, _: &gpui::App) -> gpui::FocusHandle {
        self.focus.clone()
    }

    fn focus(&self, window: &mut Window, cx: &mut gpui::App) {
        self.focus_handle(cx).focus(window, cx);
    }

    fn mock_active(&self) -> bool {
        #[cfg(debug_assertions)]
        if self.mock.is_some() {
            return true;
        }
        false
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(chat) = self.chat.upgrade() else {
            return;
        };
        let cwd = PathBuf::from(chat.read(cx).cwd());
        let settings = Setup::load().github;
        if self.cwd == cwd && self.settings == settings && self.refresh_job.is_some() {
            return;
        }
        // The effective origin or its visibility can change without changing
        // the working directory. Only this refresh can publish visible data.
        let mut previous = self.loaded.take();
        if self.cwd != cwd || self.settings != settings {
            previous = None;
            self.dashboard_scroll = ScrollHandle::new();
        }
        self.cwd = cwd.clone();
        self.settings = settings;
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
        let (publish_cache, cache) = oneshot::channel();
        let worker = agent_runtime().spawn(async move {
            super::settings::github::wait_for_account().await;
            issues::load(cwd, configured, publish_cache).await
        });
        self.refresh_job = Some(Job {
            id,
            abort: worker.abort_handle(),
        });
        cx.spawn(async move |view, cx| {
            if let Ok(cached) = cache.await {
                let _ = view.update(cx, |this, cx| {
                    if this.refresh_job.as_ref().is_some_and(|job| job.id == id)
                        && this.loaded.is_none()
                    {
                        this.loaded = Some(cached);
                        cx.notify();
                    }
                });
            }
            let result = worker.await.unwrap_or(Err(Problem::new(
                "Refresh interrupted",
                "Try refreshing again.",
            )));
            let _ = view.update(cx, |this, cx| this.finish_refresh(id, result, previous, cx));
        })
        .detach();
    }

    fn finish_refresh(
        &mut self,
        id: u64,
        result: Result<Loaded, Problem>,
        mut previous: Option<Loaded>,
        cx: &mut Context<Self>,
    ) {
        if self.refresh_job.as_ref().is_none_or(|job| job.id != id) {
            return;
        }
        self.refresh_job = None;
        match result {
            Ok(mut data) => {
                data.reuse_history(previous.as_mut());
                self.loaded = Some(data);
                // A cache can expose read-only metric and history details
                // while the live sample loads. Keep those controls focused.
                self.row_limits.fill(render::ROWS_PER_PAGE);
            }
            Err(problem) => self.problem = Some(problem),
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

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let page = match self.page {
            Page::Dashboard => return false,
            Page::Metric(_) | Page::History | Page::Row(_) => Page::Dashboard,
            Page::Evidence(selection, _) | Page::Draft(selection) | Page::Rule(selection, _) => {
                Page::Row(selection)
            }
            Page::Review(selection, index, _) => Page::Evidence(selection, index),
        };
        self.change_page(page, cx);
        self.focus(window, cx);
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

    fn can_review(&self) -> bool {
        !self.mock_active()
            && self.refresh_job.is_none()
            && self.loaded.as_ref().is_some_and(Loaded::can_send_report)
    }

    fn review(
        &mut self,
        selection: Selection,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = self
            .can_review()
            .then(|| {
                self.loaded.as_ref()?.report_source(
                    self.cwd.clone(),
                    &self.settings,
                    self.evidence(selection, index)?.report,
                )
            })
            .flatten();
        self.change_page(Page::Review(selection, index, Review::Checking), cx);
        self.focus(window, cx);

        let Some(source) = source else {
            self.fail_review(
                "Refresh Issues from the current chat’s GitHub checkout.",
                cx,
            );
            return;
        };
        let target = self
            .chat
            .upgrade()
            .ok_or("The chat was closed.")
            .and_then(|chat| chat.read(cx).github_target(cx))
            .and_then(|target| target.observer().map(|observer| (target, observer)));
        let (target, observer) = match target {
            Ok(target) => target,
            Err(error) => {
                self.fail_review(error, cx);
                return;
            }
        };

        self.sequence += 1;
        let id = self.sequence;
        let worker = agent_runtime().spawn(async move { source.review(&observer).await });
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
                        if this.chat.upgrade().is_none_or(|chat| !chat.read(cx).matches_github_target(&target, cx)) {
                            this.fail_review("The chat changed during report review. Start the review again.", cx);
                            return;
                        }
                            let automatic =
                                matches!(checked.review.assessment(), ReportAssessment::Ready(_));
                            this.change_page(
                                Page::Review(
                                    selection,
                                    index,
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
        if let Page::Review(selection, index, _) = self.page {
            self.change_page(
                Page::Review(selection, index, Review::Failed(error.into())),
                cx,
            );
        }
    }

    fn send_review(&mut self, human_approved: bool, cx: &mut Context<Self>) {
        cx.emit(Navigate::Send { human_approved });
    }

    pub(crate) fn dispatch_review(
        &mut self,
        chat: &Entity<Chat>,
        human_approved: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.chat.entity_id() != chat.entity_id() {
            self.fail_review(
                "The chat changed during report review. Start the review again.",
                cx,
            );
            return false;
        }
        let Page::Review(_, _, Review::Checked(checked)) = &mut self.page else {
            return false;
        };
        if !matches!(
            (checked.1.review.assessment(), human_approved),
            (ReportAssessment::Ready(_), false)
                | (ReportAssessment::AwaitingHumanApproval(_), true)
        ) {
            return false;
        }
        let Page::Review(selection, index, Review::Checked(checked)) =
            std::mem::replace(&mut self.page, Page::Dashboard)
        else {
            unreachable!()
        };
        let (target, checked) = *checked;
        let result = checked
            .into_handoff(human_approved)
            .ok_or("The reviewed report is unavailable.")
            .and_then(|report| {
                chat.update(cx, |chat, cx| chat.start_github_report(target, report, cx))
            });
        match result {
            Ok(()) => true,
            Err(error) => {
                self.change_page(
                    Page::Review(selection, index, Review::Failed(error.into())),
                    cx,
                );
                false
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
        let RowAction::Rule(practice) = row.action else {
            self.change_page(Page::Draft(selection), cx);
            self.focus(window, cx);
            return;
        };
        let Some((expected_root, repository)) = self.rule_context() else {
            return;
        };
        let cwd = self.cwd.clone();
        let mock = self.mock_active();
        let worker = agent_runtime().spawn(async move {
            let root = check_rule_root(&cwd, expected_root, &repository, mock).await?;
            tokio::task::spawn_blocking(move || RulePreview::read(&root, practice))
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
