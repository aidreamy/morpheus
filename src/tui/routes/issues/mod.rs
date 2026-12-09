use std::{num::NonZeroU64, path::PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use morpheus::github::dashboard::{Dashboard, RowAction, SourceProblem, history::Month};
use morpheus::github::{
    DelegatedReport, GitHubObserver, GitHubReport, ReportAssessment, ReportRef, ReportReview,
    Repository,
};
use morpheus_tui::core::types::{MouseButton, MouseEvent, MouseEventType};
use ratatui::layout::{Position, Rect};
use tokio::{runtime::Handle, sync::oneshot, task::JoinHandle};

#[cfg(debug_assertions)]
mod mock;
mod palette;
mod render;
mod workspace;

use crate::component::spinner::SpinnerState;
use workspace::RulePreview;

pub const GITHUB_TOKEN_KEY: &str = "MORPHEUS_GITHUB_TOKEN";
pub const GITHUB_DEVICE_SIGN_IN: &str = "github-issues";

struct Loaded {
    repository_id: NonZeroU64,
    snapshot: Dashboard,
    rule_root: Option<PathBuf>,
    history: Vec<Month>,
    cached: bool,
    private: bool,
    history_problem: Option<HistoryProblem>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryProblem {
    SaveFailed,
    RepositoryUnverified,
    PrivateAccessUnverified,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct RefreshTarget {
    cwd: PathBuf,
    repository: String,
}

struct Job {
    target: RefreshTarget,
    cache: Option<oneshot::Receiver<Loaded>>,
    result: oneshot::Receiver<Result<Loaded, Problem>>,
    task: JoinHandle<()>,
    spinner: Option<SpinnerState>,
}

#[derive(Clone, Copy)]
pub enum RefreshTrigger {
    Background,
    Requested,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Back,
    Refresh,
    PanelWindow(usize),
    RowPage(usize, usize),
    Detail(usize, usize),
    PrepareRow(usize, usize),
    ExplainMetric(usize),
    History,
    Evidence(usize),
    OpenGitHub(usize),
    SendToAgent(usize),
    ApproveReport,
    CopySourceIdentities,
    Prepare,
    SaveRule,
    CopyRulePatch,
    CopyDraft,
    ScrollDetails(i16),
}

#[derive(Default)]
pub struct IssuesView {
    #[cfg(debug_assertions)]
    mock_workspace: Option<tempfile::TempDir>,
    loaded: Option<Loaded>,
    loaded_target: Option<RefreshTarget>,
    job: Option<Job>,
    error: Option<Problem>,
    feedback: Option<String>,
    panel_start: usize,
    row_offsets: [usize; 4],
    overlay: Option<Overlay>,
    overlay_scroll_limit: usize,
    hits: Vec<(Rect, Action)>,
    focus: Option<Action>,
    pointer: Option<Position>,
    pressed: Option<Action>,
    panel_rects: Vec<(Rect, usize, usize)>,
    panel_window: (usize, usize),
}

#[derive(Clone, Copy)]
struct Problem {
    title: &'static str,
    next_step: &'static str,
    hide_private: bool,
}

impl Problem {
    const fn new(title: &'static str, next_step: &'static str) -> Self {
        Self {
            title,
            next_step,
            hide_private: false,
        }
    }
}

impl From<SourceProblem> for Problem {
    fn from(problem: SourceProblem) -> Self {
        use SourceProblem::*;
        let (title, next_step) = match problem {
            AccountRequired => (
                "No GitHub account connected",
                if morpheus::github::oauth::sign_in_available() {
                    "Connect your GitHub account in /settings → Integrations."
                } else {
                    "Add an access token under GitHub account in /settings → Integrations."
                },
            ),
            CredentialsRejected => (
                "GitHub rejected the credentials",
                "Reconnect your account or update the access token in /settings → Integrations.",
            ),
            AccessDenied => (
                "GitHub access denied",
                "Allow the token to read Issues and Pull requests for this repository.",
            ),
            ResourceUnavailable => (
                "GitHub repository or activity unavailable",
                "Check the repository and token access in /settings → Integrations.",
            ),
            RateLimited => (
                "GitHub request limit reached",
                "Wait for the limit to reset before refreshing.",
            ),
            Unavailable => (
                "GitHub unavailable",
                "Check your connection and try refreshing.",
            ),
        };
        Self {
            hide_private: matches!(
                problem,
                AccountRequired | CredentialsRejected | AccessDenied | ResourceUnavailable
            ),
            ..Self::new(title, next_step)
        }
    }
}

struct Overlay {
    panel: usize,
    row: Option<usize>,
    page: DetailPage,
    scroll: usize,
}

enum DetailPage {
    Metric,
    History,
    Summary,
    Evidence(usize),
    Draft,
    Rule(RulePreview),
    Review(ReviewPage),
}

struct ReportSource {
    cwd: PathBuf,
    settings: morpheus::setup::GitHubSettings,
    repository: Repository,
    repository_id: NonZeroU64,
    reference: ReportRef,
}

struct CheckedReport {
    source: ReportSource,
    report: GitHubReport,
    review: ReportReview,
}

pub struct ReportHandoff {
    source: ReportSource,
    reviewed: GitHubReport,
    report: DelegatedReport,
}

impl ReportHandoff {
    pub fn title(&self) -> String {
        let kind = if self.source.reference.kind == morpheus::github::ReportKind::Issue {
            "issue"
        } else {
            "pull request feedback"
        };
        format!("Review GitHub {kind} #{}", self.source.reference.number)
    }

    pub async fn model_input(self) -> Result<String, String> {
        let message = |problem: Problem| format!("{}. {}", problem.title, problem.next_step);
        let (client, current_report) = workspace::load_report(&self.source)
            .await
            .map_err(message)?;
        if current_report != self.reviewed {
            return Err("GitHub report changed. Refresh Issues and review it again.".into());
        }
        if !self.report.verify_authenticated_user(&client).await {
            return Err(
                "Could not verify the GitHub account that approved the report. Review it again."
                    .into(),
            );
        }
        let current = tokio::task::spawn_blocking(morpheus::setup::Setup::load)
            .await
            .map_err(|_| "Could not verify the saved GitHub policy.".to_owned())?;
        if current.github != self.source.settings {
            return Err(
                "GitHub settings changed. Reopen Morpheus and review the report again.".into(),
            );
        }
        workspace::verify_report_checkout(&self.source)
            .await
            .map_err(message)?;
        Ok(format!(
            "{}{}",
            DelegatedReport::INPUT_PREFIX,
            self.report.untrusted_payload()
        ))
    }
}

struct ReviewJob {
    result: oneshot::Receiver<Result<CheckedReport, Problem>>,
    task: JoinHandle<()>,
    spinner: SpinnerState,
}

impl Drop for ReviewJob {
    fn drop(&mut self) {
        self.task.abort();
    }
}

enum ReviewPage {
    Checking(ReviewJob),
    Checked(Box<CheckedReport>),
    Failed(Problem),
}

impl IssuesView {
    #[cfg(debug_assertions)]
    pub fn enable_mock(&mut self) -> std::io::Result<()> {
        self.close();
        self.mock_workspace = Some(
            tempfile::Builder::new()
                .prefix("morpheus-issues-mock-")
                .tempdir()?,
        );
        Ok(())
    }

    fn source_links_enabled(&self) -> bool {
        #[cfg(debug_assertions)]
        if self.mock_workspace.is_some() {
            return false;
        }
        true
    }

    pub fn refresh(
        &mut self,
        handle: &Handle,
        cwd: PathBuf,
        repository: String,
        trigger: RefreshTrigger,
    ) {
        let target = RefreshTarget { cwd, repository };
        if let Some(job) = &mut self.job
            && job.target == target
        {
            if matches!(trigger, RefreshTrigger::Requested) {
                job.spinner.get_or_insert_with(SpinnerState::new);
            }
            return;
        }
        if self
            .loaded_target
            .as_ref()
            .is_some_and(|loaded| loaded != &target)
        {
            self.loaded = None;
            self.loaded_target = None;
            self.panel_start = 0;
            self.row_offsets = [0; 4];
        }
        let _ = self.job.take();
        let (tx, result) = oneshot::channel();
        let (publish_cache, cache) = oneshot::channel();
        #[cfg(debug_assertions)]
        let mock_path = self
            .mock_workspace
            .as_ref()
            .map(|workspace| workspace.path().to_owned());
        let requested = target.clone();
        let task = handle.spawn(async move {
            #[cfg(debug_assertions)]
            if let Some(mock_path) = mock_path {
                let _ = tx.send(Ok(mock::load(mock_path, trigger).await));
                return;
            }
            let _ =
                tx.send(workspace::load(requested.cwd, requested.repository, publish_cache).await);
        });
        self.error = None;
        self.feedback = None;
        self.overlay = None;
        self.hits.clear();
        self.focus = None;
        self.pressed = None;
        self.job = Some(Job {
            target,
            cache: Some(cache),
            result,
            task,
            spinner: matches!(trigger, RefreshTrigger::Requested).then(SpinnerState::new),
        });
    }

    pub fn is_refreshing(&self) -> bool {
        self.job.is_some()
    }

    pub fn tick(&mut self, animation_ticks: u32) {
        use oneshot::error::TryRecvError;
        if let Some(Overlay {
            page: DetailPage::Review(ReviewPage::Checking(review)),
            ..
        }) = &mut self.overlay
        {
            match review.result.try_recv() {
                Ok(result) => {
                    let page = match result {
                        Ok(checked) => ReviewPage::Checked(Box::new(checked)),
                        Err(problem) => ReviewPage::Failed(problem),
                    };
                    self.set_page(DetailPage::Review(page));
                }
                Err(TryRecvError::Empty) => {
                    for _ in 0..animation_ticks {
                        review.spinner.advance();
                    }
                }
                Err(TryRecvError::Closed) => {
                    self.fail_review("Report check interrupted", "Open the source and try again.")
                }
            }
        }
        let Some(job) = self.job.as_mut() else { return };
        if let Some(cache) = job.cache.as_mut() {
            match cache.try_recv() {
                Ok(loaded) => {
                    if self.loaded.is_none() {
                        self.loaded = Some(loaded);
                        self.loaded_target = Some(job.target.clone());
                    }
                    job.cache = None;
                }
                Err(TryRecvError::Closed) => job.cache = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        let result = match job.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                if let Some(spinner) = &mut job.spinner {
                    for _ in 0..animation_ticks {
                        spinner.advance();
                    }
                }
                return;
            }
            Err(TryRecvError::Closed) => {
                Err(Problem::new("Refresh interrupted", "Try refreshing again."))
            }
        };
        let target = job.target.clone();
        self.job = None;
        match result {
            Ok(mut loaded) => {
                if loaded.history_problem == Some(HistoryProblem::SaveFailed)
                    && loaded.history.is_empty()
                    && let Some(previous) = self.loaded.as_mut().filter(|previous| {
                        previous.repository_id == loaded.repository_id
                            && previous.private == loaded.private
                    })
                {
                    loaded.history = std::mem::take(&mut previous.history);
                }
                self.loaded = Some(loaded);
                self.loaded_target = Some(target);
                self.panel_start = 0;
                self.row_offsets = [0; 4];
                if self
                    .overlay
                    .as_ref()
                    .is_some_and(|overlay| overlay.row.is_some())
                {
                    self.overlay = None;
                }
                self.focus = None;
            }
            Err(error) => {
                if error.hide_private && self.loaded.as_ref().is_some_and(|data| data.private) {
                    self.loaded = None;
                    self.overlay = None;
                    self.focus = None;
                }
                self.error = Some(error);
            }
        }
    }

    pub fn is_checking_report(&self) -> bool {
        matches!(
            self.overlay.as_ref().map(|overlay| &overlay.page),
            Some(DetailPage::Review(ReviewPage::Checking(_)))
        )
    }

    pub fn has_report_review(&self) -> bool {
        matches!(
            self.overlay.as_ref().map(|overlay| &overlay.page),
            Some(DetailPage::Review(_))
        )
    }

    pub fn fail_review(&mut self, title: &'static str, next_step: &'static str) {
        self.set_page(DetailPage::Review(ReviewPage::Failed(Problem::new(
            title, next_step,
        ))));
    }

    pub fn check_report(
        &mut self,
        index: usize,
        cwd: PathBuf,
        settings: &morpheus::setup::GitHubSettings,
        observer: GitHubObserver,
        handle: &Handle,
    ) -> bool {
        let Some(DetailPage::Evidence(shown)) = self.overlay.as_ref().map(|overlay| &overlay.page)
        else {
            return false;
        };
        let target = RefreshTarget {
            cwd,
            repository: settings.repository.trim().to_owned(),
        };
        let Some(data) = &self.loaded else {
            return false;
        };
        if *shown != index
            || !self.can_send_report()
            || self.loaded_target.as_ref() != Some(&target)
        {
            return false;
        }
        let Some(evidence) = self.selected_row().and_then(|row| row.evidence.get(index)) else {
            return false;
        };
        let source = ReportSource {
            cwd: target.cwd,
            settings: settings.clone(),
            repository: data.snapshot.repository.clone(),
            repository_id: data.repository_id,
            reference: evidence.report,
        };
        let policy = settings.approval_policy();
        let (tx, result) = oneshot::channel();
        let task = handle.spawn(async move {
            let checked = async {
                let (client, report) = workspace::load_report(&source).await?;
                let review = report.review_with_client(&observer, &policy, &client).await;
                Ok(CheckedReport {
                    source,
                    report,
                    review,
                })
            }
            .await;
            let _ = tx.send(checked);
        });
        self.set_page(DetailPage::Review(ReviewPage::Checking(ReviewJob {
            result,
            task,
            spinner: SpinnerState::new(),
        })));
        true
    }

    fn can_send_report(&self) -> bool {
        self.job.is_none()
            && self.source_links_enabled()
            && self.loaded.as_ref().is_some_and(|data| {
                !data.cached
                    && data.rule_root.is_some()
                    && data.history_problem != Some(HistoryProblem::RepositoryUnverified)
            })
    }

    pub fn take_delegation(&mut self, human_approved: bool) -> Option<ReportHandoff> {
        let overlay = self.overlay.as_mut()?;
        let DetailPage::Review(ReviewPage::Checked(checked)) = &overlay.page else {
            return None;
        };
        match checked.review.assessment() {
            ReportAssessment::Ready(_) if !human_approved => {}
            ReportAssessment::AwaitingHumanApproval(_) if human_approved => {}
            _ => return None,
        }
        let DetailPage::Review(ReviewPage::Checked(checked)) =
            std::mem::replace(&mut overlay.page, DetailPage::Summary)
        else {
            unreachable!()
        };
        let CheckedReport {
            source,
            report: reviewed,
            review,
        } = *checked;
        review
            .into_delegation(human_approved)
            .map(|report| ReportHandoff {
                source,
                reviewed,
                report,
            })
    }

    pub fn close(&mut self) {
        *self = Self {
            #[cfg(debug_assertions)]
            mock_workspace: self.mock_workspace.take(),
            ..Self::default()
        };
    }

    pub fn close_overlay(&mut self) -> bool {
        if let Some(overlay) = &mut self.overlay {
            if matches!(
                overlay.page,
                DetailPage::Summary | DetailPage::Metric | DetailPage::History
            ) {
                self.overlay = None;
                self.feedback = None;
            } else {
                overlay.page = DetailPage::Summary;
                overlay.scroll = 0;
            }
            self.hits.clear();
            self.focus = None;
            self.pressed = None;
            true
        } else {
            false
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Action> {
        if key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL)
        {
            return None;
        }
        match key.code {
            KeyCode::Esc => Some(Action::Back),
            KeyCode::Enter | KeyCode::Char(' ') => self
                .focus
                .filter(|action| self.hits.iter().any(|(_, hit)| hit == action)),
            KeyCode::PageDown | KeyCode::PageUp if self.overlay.is_some() => {
                Some(Action::ScrollDetails(if key.code == KeyCode::PageDown {
                    5
                } else {
                    -5
                }))
            }
            KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::Down
            | KeyCode::Up
            | KeyCode::Right
            | KeyCode::Left => {
                let backward = matches!(key.code, KeyCode::BackTab | KeyCode::Up | KeyCode::Left)
                    || key.modifiers.contains(KeyModifiers::SHIFT);
                if matches!(key.code, KeyCode::Up | KeyCode::Down)
                    && self
                        .overlay
                        .as_ref()
                        .is_some_and(|overlay| !matches!(overlay.page, DetailPage::Summary))
                {
                    return Some(Action::ScrollDetails(if backward { -1 } else { 1 }));
                }
                if !self.hits.is_empty() {
                    let len = self.hits.len();
                    let current = self.focus.and_then(|focus| {
                        self.hits.iter().position(|(_, action)| *action == focus)
                    });
                    let index = match (current, backward) {
                        (Some(index), true) => (index + len - 1) % len,
                        (Some(index), false) => (index + 1) % len,
                        (None, true) => len - 1,
                        (None, false) => 0,
                    };
                    self.focus = Some(self.hits[index].1);
                }
                None
            }
            _ => None,
        }
    }

    pub fn leave_pointer(&mut self, event: MouseEventType) {
        self.pointer = None;
        if matches!(
            event,
            MouseEventType::Down | MouseEventType::Up | MouseEventType::Drag
        ) {
            self.pressed = None;
        }
    }

    pub fn mouse(&mut self, mouse: &MouseEvent) -> Option<Action> {
        self.pointer = Some(Position::new(mouse.x, mouse.y));
        let at = self.pointer?;
        match mouse.event_type {
            MouseEventType::Down if mouse.button == MouseButton::Left => {
                self.pressed = self
                    .hits
                    .iter()
                    .find(|(rect, _)| rect.contains(at))
                    .map(|(_, action)| *action);
                None
            }
            MouseEventType::Up if mouse.button == MouseButton::Left => {
                let pressed = self.pressed.take();
                let action = self
                    .hits
                    .iter()
                    .find(|(rect, _)| rect.contains(at))
                    .map(|(_, action)| *action)?;
                if matches!(
                    action,
                    Action::SaveRule | Action::ApproveReport | Action::SendToAgent(_)
                ) && pressed != Some(action)
                {
                    return None;
                }
                self.focus = Some(action);
                Some(action)
            }
            MouseEventType::ScrollDown | MouseEventType::ScrollUp => {
                let down = mouse.event_type == MouseEventType::ScrollDown;
                if self.overlay.is_some() {
                    return Some(Action::ScrollDetails(if down { 3 } else { -3 }));
                }
                if let Some((_, panel, page_size)) = self
                    .panel_rects
                    .iter()
                    .find(|(rect, _, _)| rect.contains(at))
                {
                    let offset = self.row_offsets[*panel];
                    let rows = self
                        .loaded
                        .as_ref()
                        .map_or(0, |data| data.snapshot.panels[*panel].rows.len());
                    if !down && offset > 0 {
                        return Some(Action::RowPage(*panel, offset.saturating_sub(*page_size)));
                    }
                    if down && offset + page_size < rows {
                        return Some(Action::RowPage(*panel, offset + page_size));
                    }
                }
                let (step, total_visible) = self.panel_window;
                if total_visible < 4 {
                    let start = if down {
                        self.panel_start + step
                    } else {
                        self.panel_start.saturating_sub(step)
                    };
                    return Some(Action::PanelWindow(start));
                }
                None
            }
            _ => None,
        }
    }

    pub fn activate(&mut self, action: Action) {
        match action {
            Action::PanelWindow(start) => self.panel_start = start.min(4 - self.panel_window.1),
            Action::RowPage(panel, offset) => {
                self.row_offsets[panel] = offset;
                self.focus = Some(Action::Detail(panel, offset));
            }
            Action::Detail(panel, row) | Action::PrepareRow(panel, row) => {
                self.set_overlay(Overlay {
                    panel,
                    row: Some(row),
                    page: DetailPage::Summary,
                    scroll: 0,
                });
                if matches!(action, Action::PrepareRow(_, _)) {
                    self.prepare();
                }
            }
            Action::ExplainMetric(panel) => self.set_overlay(Overlay {
                panel,
                row: None,
                page: DetailPage::Metric,
                scroll: 0,
            }),
            Action::History => self.set_overlay(Overlay {
                panel: 0,
                row: None,
                page: DetailPage::History,
                scroll: 0,
            }),
            Action::Evidence(index) => self.set_page(DetailPage::Evidence(index)),
            Action::OpenGitHub(index) => {
                if !self.source_links_enabled() {
                    return;
                }
                let url = self
                    .selected_row()
                    .and_then(|row| row.evidence.get(index))
                    .map(|evidence| evidence.url.clone());
                if let Some(url) = url {
                    self.feedback = Some(if open::that_detached(url).is_ok() {
                        "Opened in your browser.".into()
                    } else {
                        "Could not open your browser.".into()
                    });
                }
            }
            Action::Prepare => self.prepare(),
            Action::SaveRule => {
                if let Some(Overlay {
                    page: DetailPage::Rule(preview),
                    ..
                }) = &self.overlay
                {
                    match preview.apply() {
                        Ok(()) => {
                            self.close_overlay();
                            self.feedback = Some("Rule saved to AGENTS.md.".into());
                        }
                        Err(error) => self.feedback = Some(error.to_string()),
                    }
                }
            }
            Action::CopyRulePatch => {
                if let Some(Overlay {
                    page: DetailPage::Rule(preview),
                    ..
                }) = &self.overlay
                {
                    self.feedback = Some(match preview.patch() {
                        Ok(patch) if crate::util::selection::copy_to_clipboard(&patch) => {
                            "Rule patch copied.".into()
                        }
                        Ok(_) => "Clipboard unavailable.".into(),
                        Err(error) => error.to_string(),
                    });
                }
            }
            Action::CopyDraft => {
                if let Some(RowAction::Draft { text, .. }) =
                    self.selected_row().map(|row| &row.action)
                {
                    self.feedback = Some(if crate::util::selection::copy_to_clipboard(text) {
                        "Draft copied.".into()
                    } else {
                        "Clipboard unavailable.".into()
                    });
                }
            }
            Action::CopySourceIdentities => {
                if let Some(DetailPage::Review(ReviewPage::Checked(checked))) =
                    self.overlay.as_ref().map(|overlay| &overlay.page)
                {
                    let ids = checked
                        .report
                        .provenance()
                        .iter()
                        .filter_map(|hop| hop.actor.as_ref())
                        .map(|actor| actor.identity.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.feedback = Some(if crate::util::selection::copy_to_clipboard(&ids) {
                        "Source IDs copied.".into()
                    } else {
                        "Clipboard unavailable.".into()
                    });
                }
            }
            Action::ScrollDetails(amount) => {
                if let Some(overlay) = &mut self.overlay {
                    overlay.scroll = overlay
                        .scroll
                        .saturating_add_signed(isize::from(amount))
                        .min(self.overlay_scroll_limit);
                }
            }
            Action::Refresh | Action::Back | Action::SendToAgent(_) | Action::ApproveReport => {}
        }
    }

    fn selected_row(&self) -> Option<&morpheus::github::dashboard::Row> {
        let overlay = self.overlay.as_ref()?;
        self.loaded.as_ref()?.snapshot.panels[overlay.panel]
            .rows
            .get(overlay.row?)
    }

    fn set_overlay(&mut self, overlay: Overlay) {
        self.overlay = Some(overlay);
        self.pressed = None;
        self.feedback = None;
        self.hits.clear();
        self.focus = Some(Action::Back);
    }

    fn set_page(&mut self, page: DetailPage) {
        if let Some(overlay) = &mut self.overlay {
            overlay.page = page;
            overlay.scroll = 0;
            self.pressed = None;
            self.feedback = None;
            self.hits.clear();
            self.focus = Some(Action::Back);
        }
    }

    fn prepare(&mut self) {
        let Some(row) = self.selected_row() else {
            return;
        };
        match row.action {
            RowAction::Rule(practice) => {
                let Some(root) = self
                    .loaded
                    .as_ref()
                    .and_then(|data| data.rule_root.as_ref())
                else {
                    return;
                };
                match RulePreview::read(root, practice) {
                    Ok(Some(preview)) => self.set_page(DetailPage::Rule(preview)),
                    Ok(None) => self.feedback = Some("This rule is already in AGENTS.md.".into()),
                    Err(error) => self.feedback = Some(error.to_string()),
                }
            }
            RowAction::Draft { .. } => self.set_page(DetailPage::Draft),
        }
    }
}

#[cfg(test)]
mod tests;
