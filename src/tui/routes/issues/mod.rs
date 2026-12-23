use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use morpheus::github::dashboard::{Metric, RowAction};
use morpheus::github::issues::VerifiedReport;
pub use morpheus::github::issues::{GITHUB_TOKEN_KEY, ReportHandoff};
use morpheus::github::{
    GitHubObserver, GitHubReport, ReportAssessment,
    issues::{self, CheckedReport, HistoryProblem, InitialIssues, Loaded, Problem, RulePreview},
};
use morpheus_tui::core::types::{MouseButton, MouseEvent, MouseEventType};
use ratatui::layout::{Position, Rect};
use tokio::{runtime::Handle, sync::oneshot, task::JoinHandle};

#[cfg(debug_assertions)]
mod mock;
mod palette;
mod render;

use crate::component::{detail_box::DetailBox, prompt::PromptView, spinner::SpinnerState};

pub const GITHUB_DEVICE_SIGN_IN: &str = "github-issues";

#[derive(Clone, Default, PartialEq, Eq)]
struct RefreshTarget {
    cwd: PathBuf,
    repository: String,
}

struct Job {
    target: RefreshTarget,
    initial: Option<oneshot::Receiver<InitialIssues>>,
    result: oneshot::Receiver<Result<Loaded, Problem>>,
    task: JoinHandle<()>,
    spinner: SpinnerState,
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
    ExportIssues,
    ExportReport,
    PanelWindow(usize),
    RowPage(usize, usize),
    Detail(usize, usize),
    PrepareRow(usize, usize),
    ExplainMetric(usize),
    History,
    ReportList,
    Report(usize),
    EditReport,
    SaveDraft,
    ResetDraft,
    OpenReportSource,
    Evidence(usize),
    OpenGitHub(usize),
    SendToAgent(usize),
    ApproveReport,
    OpenIssueSettings,
    ScrollDashboard(i16),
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
    configuration_scroll: u16,
    configuration_scroll_limit: u16,
    row_offsets: [usize; Metric::ALL.len()],
    overlay: Option<Overlay>,
    detail_box: DetailBox,
    overlay_scroll_limit: usize,
    hits: Vec<(Rect, Action)>,
    focus: Option<Action>,
    pointer: Option<Position>,
    pressed: Option<Action>,
    dismissed_on_press: bool,
    panel_rects: Vec<(Rect, usize, usize)>,
    panel_window: (usize, usize),
    draft: Option<String>,
    editor: Option<Box<PromptView>>,
    destination: String,
    review_destination: Option<String>,
}

struct Overlay {
    panel: usize,
    row: Option<usize>,
    report: Option<usize>,
    page: DetailPage,
    scroll: usize,
}

enum DetailPage {
    Metric,
    History,
    ReportList,
    Report,
    EditReport,
    Summary,
    Evidence(usize),
    Draft,
    Rule(RulePreview),
    Review(ReviewPage),
}

struct ReviewJob<T, E> {
    result: oneshot::Receiver<Result<T, E>>,
    task: JoinHandle<()>,
    spinner: SpinnerState,
}

impl<T, E> Drop for ReviewJob<T, E> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

enum ReviewPage {
    Checking(ReviewJob<CheckedReport, Problem>),
    Sending(ReviewJob<VerifiedReport, String>),
    DeliveryFailed(String),
    Checked(Box<CheckedReport>),
    Failed(Problem),
}

impl IssuesView {
    #[cfg(debug_assertions)]
    pub fn enable_mock(&mut self) -> std::io::Result<()> {
        self.invalidate();
        self.mock_workspace = Some(
            tempfile::Builder::new()
                .prefix("morpheus-issues-mock-")
                .tempdir()?,
        );
        Ok(())
    }

    fn source_links_enabled(&self) -> bool {
        #[cfg(debug_assertions)]
        {
            self.mock_workspace.is_none()
        }
        #[cfg(not(debug_assertions))]
        {
            true
        }
    }

    pub fn refresh(
        &mut self,
        handle: &Handle,
        cwd: PathBuf,
        repository: String,
        trigger: RefreshTrigger,
    ) {
        let target = RefreshTarget { cwd, repository };
        if self.job.as_ref().is_some_and(|job| job.target == target) {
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
            self.row_offsets.fill(0);
        }
        if matches!(trigger, RefreshTrigger::Background) {
            if self.loaded.as_ref().is_some_and(|data| data.private) {
                self.loaded = None;
                self.loaded_target = None;
            }
            if self.loaded_target.as_ref() == Some(&target)
                && self.error.is_none()
                && self.loaded.as_ref().is_some_and(Loaded::is_fresh_public)
            {
                return;
            }
        }
        let _ = self.job.take();
        let (tx, result) = oneshot::channel();
        let (publish_initial, initial) = oneshot::channel();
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
                tx.send(issues::load(requested.cwd, requested.repository, publish_initial).await);
        });
        self.error = None;
        self.dismiss_overlay();
        self.focus = None;
        self.job = Some(Job {
            target,
            initial: Some(initial),
            result,
            task,
            spinner: SpinnerState::new(),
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
        if let Some(Overlay {
            page: DetailPage::Review(ReviewPage::Sending(job)),
            ..
        }) = &mut self.overlay
        {
            for _ in 0..animation_ticks {
                job.spinner.advance();
            }
        }
        let Some(job) = self.job.as_mut() else { return };
        let mut sample_invalidated = false;
        if let Some(initial) = job.initial.as_mut() {
            match initial.try_recv() {
                Ok(initial) => {
                    sample_invalidated = initial.apply(&mut self.loaded);
                    self.loaded_target = self.loaded.as_ref().map(|_| job.target.clone());
                    job.initial = None;
                }
                Err(TryRecvError::Closed) => job.initial = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if sample_invalidated {
            self.row_offsets.fill(0);
            self.dismiss_overlay();
        }
        let Some(job) = self.job.as_mut() else { return };
        let result = match job.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                for _ in 0..animation_ticks {
                    job.spinner.advance();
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
                loaded.reuse_history(self.loaded.as_mut());
                self.loaded = Some(loaded);
                self.loaded_target = Some(target);
                // Offsets and report indices refer to the preceding sample.
                self.row_offsets.fill(0);
                if self.overlay.as_ref().is_some_and(|overlay| {
                    overlay.row.is_some()
                        || overlay.report.is_some()
                        || matches!(overlay.page, DetailPage::ReportList)
                }) {
                    self.dismiss_overlay();
                }
                self.focus = None;
            }
            Err(error) => {
                if self
                    .loaded
                    .as_ref()
                    .is_some_and(|data| !error.retains_snapshot(data))
                {
                    self.loaded = None;
                    self.loaded_target = None;
                    self.dismiss_overlay();
                    self.focus = None;
                }
                self.error = Some(error);
            }
        }
    }

    pub fn is_checking_report(&self) -> bool {
        matches!(
            self.overlay.as_ref().map(|overlay| &overlay.page),
            Some(DetailPage::Review(
                ReviewPage::Checking(_) | ReviewPage::Sending(_)
            ))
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
        observer: Option<GitHubObserver>,
        handle: &Handle,
    ) -> bool {
        let target = RefreshTarget {
            cwd,
            repository: settings.repository.trim().to_owned(),
        };
        let Some(data) = &self.loaded else {
            return false;
        };
        if !self.can_send_report() || self.loaded_target.as_ref() != Some(&target) {
            return false;
        }
        let Some(overlay) = &self.overlay else {
            return false;
        };
        let report = match overlay.page {
            DetailPage::Report if overlay.report == Some(index) => {
                self.inbox_report(index).cloned()
            }
            DetailPage::Evidence(shown) if shown == index => None,
            _ => return false,
        };
        let reference = report.as_ref().map(GitHubReport::reference).or_else(|| {
            self.selected_row()?
                .evidence
                .get(index)
                .map(|evidence| evidence.report)
        });
        let Some(source) =
            reference.and_then(|reference| data.report_source(target.cwd, settings, reference))
        else {
            return false;
        };
        let draft = self.draft.clone();
        let (tx, result) = oneshot::channel();
        let task = handle.spawn(async move {
            let checked = match report {
                Some(report) => source.review_draft(observer.as_ref(), report, draft).await,
                None => source.review(observer.as_ref()).await,
            };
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
            && self.error.is_none()
            && self.source_links_enabled()
            && self.loaded.as_ref().is_some_and(Loaded::can_send_report)
    }

    pub fn set_destination(&mut self, destination: String) {
        self.destination = destination;
        self.review_destination = None;
    }

    pub fn set_review_destination(&mut self, label: String) {
        self.review_destination = Some(label);
    }

    pub fn fail_delivery(&mut self, message: String) {
        self.set_page(DetailPage::Review(ReviewPage::DeliveryFailed(message)));
    }

    pub fn verify_delivery(&mut self, report: ReportHandoff, cwd: PathBuf, handle: &Handle) {
        let (tx, result) = oneshot::channel();
        let task = handle.spawn(async move {
            let _ = tx.send(report.verify_for(&cwd).await);
        });
        self.set_page(DetailPage::Review(ReviewPage::Sending(ReviewJob {
            result,
            task,
            spinner: SpinnerState::new(),
        })));
    }

    pub fn poll_delivery(&mut self) -> Option<Result<VerifiedReport, String>> {
        let DetailPage::Review(ReviewPage::Sending(job)) = &mut self.overlay.as_mut()?.page else {
            return None;
        };
        match job.result.try_recv() {
            Ok(result) => Some(result),
            Err(oneshot::error::TryRecvError::Empty) => None,
            Err(oneshot::error::TryRecvError::Closed) => {
                Some(Err("Report verification interrupted. Try again.".into()))
            }
        }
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
        checked.into_handoff(human_approved)
    }

    pub fn close(&mut self) {
        self.dismiss_overlay();
        self.pointer = None;
        self.pressed = None;
        self.dismissed_on_press = false;
        self.hits.clear();
        self.panel_rects.clear();
        self.feedback = None;
        self.configuration_scroll = 0;
        if self.loaded.as_ref().is_some_and(|data| data.private) {
            self.loaded = None;
            self.loaded_target = None;
        }
    }

    pub fn invalidate(&mut self) {
        *self = Self {
            #[cfg(debug_assertions)]
            mock_workspace: self.mock_workspace.take(),
            ..Self::default()
        };
    }

    pub fn close_overlay(&mut self) -> bool {
        if let Some(overlay) = &mut self.overlay {
            match overlay.page {
                DetailPage::Summary
                | DetailPage::History
                | DetailPage::ReportList
                | DetailPage::Metric => {
                    self.dismiss_overlay();
                    return true;
                }
                DetailPage::Report => {
                    overlay.page = DetailPage::ReportList;
                    overlay.scroll = overlay.report.take().unwrap_or_default();
                    self.draft = None;
                }
                DetailPage::EditReport | DetailPage::Review(_) if overlay.report.is_some() => {
                    overlay.page = DetailPage::Report;
                    overlay.scroll = 0;
                    self.editor = None;
                }
                _ => {
                    overlay.page = DetailPage::Summary;
                    overlay.scroll = 0;
                }
            }
            self.detail_box = DetailBox::default();
            self.hits.clear();
            self.focus = None;
            self.pressed = None;
            true
        } else {
            false
        }
    }

    fn dismiss_overlay(&mut self) {
        self.focus = self.overlay.take().and_then(|overlay| {
            matches!(overlay.page, DetailPage::Metric)
                .then_some(Action::ExplainMetric(overlay.panel))
        });
        self.detail_box = DetailBox::default();
        self.feedback = None;
        self.draft = None;
        self.editor = None;
        self.hits.clear();
        self.pressed = None;
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Action> {
        if self.editor.is_some() && self.edit_key(key) {
            return None;
        }
        if key.code == KeyCode::Char('h') && key.modifiers == KeyModifiers::CONTROL {
            if self
                .overlay
                .as_ref()
                .is_some_and(|overlay| matches!(overlay.page, DetailPage::Metric))
            {
                return Some(Action::Back);
            }
            return match (self.overlay.is_none(), self.focus) {
                (
                    true,
                    Some(
                        Action::ExplainMetric(panel)
                        | Action::Detail(panel, _)
                        | Action::PrepareRow(panel, _)
                        | Action::RowPage(panel, _),
                    ),
                ) => Some(Action::ExplainMetric(panel)),
                _ => None,
            };
        }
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
            KeyCode::PageDown | KeyCode::PageUp => {
                Some(Action::ScrollDashboard(if key.code == KeyCode::PageDown {
                    i16::MAX
                } else {
                    i16::MIN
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
                    && self.overlay.as_ref().is_some_and(|overlay| {
                        !matches!(overlay.page, DetailPage::Summary | DetailPage::ReportList)
                    })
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
            self.detail_box.cancel_selection();
        }
    }

    pub fn captures_mouse(&self) -> bool {
        self.overlay.is_some() || self.dismissed_on_press
    }

    pub fn mouse(&mut self, mouse: &MouseEvent, copy: impl FnOnce(&str)) -> Option<Action> {
        self.pointer = Some(Position::new(mouse.x, mouse.y));
        let at = self.pointer?;
        if mouse.button == MouseButton::Left {
            if self.dismissed_on_press {
                match mouse.event_type {
                    MouseEventType::Down => self.dismissed_on_press = false,
                    MouseEventType::Up => {
                        self.dismissed_on_press = false;
                        return None;
                    }
                    MouseEventType::Drag => return None,
                    _ => {}
                }
            }
            if self.overlay.is_some()
                && let Some(text) = self.detail_box.select(mouse)
            {
                self.pressed = None;
                copy(&text);
                return None;
            }
            if self.overlay.is_some() && !self.detail_box.area.contains(at) {
                match mouse.event_type {
                    MouseEventType::Down => {
                        self.dismiss_overlay();
                        // The release belongs to this dismissal, even after a redraw.
                        self.dismissed_on_press = true;
                        return None;
                    }
                    MouseEventType::Up => {
                        self.pressed = None;
                        return None;
                    }
                    _ => {}
                }
            }
        }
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
                    .map(|(_, action)| *action);
                let Some(action) = action else {
                    if self.overlay.is_none()
                        && let Some((_, index, _)) = self
                            .panel_rects
                            .iter()
                            .find(|(rect, _, _)| rect.contains(at))
                    {
                        self.focus = Some(Action::ExplainMetric(*index));
                    }
                    return None;
                };
                if matches!(
                    action,
                    Action::SaveRule
                        | Action::ApproveReport
                        | Action::SendToAgent(_)
                        | Action::ExportIssues
                        | Action::ExportReport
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
                if self.configuration_scroll != 0 {
                    return Some(Action::ScrollDashboard(if down { 3 } else { -3 }));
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
                if down && total_visible > 0 && self.panel_start + total_visible < Metric::ALL.len()
                {
                    return Some(Action::PanelWindow(self.panel_start + step));
                }
                if !down && self.panel_start > 0 {
                    return Some(Action::PanelWindow(self.panel_start.saturating_sub(step)));
                }
                down.then_some(Action::ScrollDashboard(3))
            }
            _ => None,
        }
    }

    pub fn activate(&mut self, action: Action) {
        match action {
            Action::ScrollDashboard(delta) => {
                self.configuration_scroll = self
                    .configuration_scroll
                    .saturating_add_signed(delta)
                    .min(self.configuration_scroll_limit);
            }
            Action::PanelWindow(start) => {
                self.panel_start = start.min(Metric::ALL.len() - self.panel_window.1)
            }
            Action::RowPage(panel, offset) => {
                self.row_offsets[panel] = offset;
                self.focus = Some(Action::Detail(panel, offset));
            }
            Action::Detail(panel, row) | Action::PrepareRow(panel, row) => {
                self.set_overlay(Overlay {
                    panel,
                    row: Some(row),
                    report: None,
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
                report: None,
                page: DetailPage::Metric,
                scroll: 0,
            }),
            Action::History => self.set_overlay(Overlay {
                panel: 0,
                row: None,
                report: None,
                page: DetailPage::History,
                scroll: 0,
            }),
            Action::ReportList => self.set_overlay(Overlay {
                panel: 0,
                row: None,
                report: None,
                page: DetailPage::ReportList,
                scroll: 0,
            }),
            Action::Report(index) => {
                if self.inbox_report(index).is_some() {
                    self.draft = None;
                    self.set_overlay(Overlay {
                        panel: 0,
                        row: None,
                        report: Some(index),
                        page: DetailPage::Report,
                        scroll: 0,
                    });
                }
            }
            Action::EditReport => {
                if let Some(report) = self.selected_report() {
                    let mut editor = Box::new(PromptView::new());
                    editor.set_draft(self.draft.clone().unwrap_or_else(|| report.draft_text()));
                    self.set_page(DetailPage::EditReport);
                    self.editor = Some(editor);
                    self.focus = None;
                }
            }
            Action::SaveDraft => {
                if let Some(editor) = self.editor.take() {
                    self.draft = Some(editor.input);
                    self.set_page(DetailPage::Report);
                }
            }
            Action::ResetDraft => {
                self.draft = None;
                self.set_page(DetailPage::Report);
            }
            Action::OpenReportSource => {
                if self.source_links_enabled()
                    && let Some(report) = self.selected_report()
                {
                    self.feedback = Some(if open::that_detached(report.source_url()).is_ok() {
                        "Opened in your browser.".into()
                    } else {
                        "Could not open your browser.".into()
                    });
                }
            }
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
                    self.detail_box.cancel_selection();
                }
            }
            Action::Refresh
            | Action::ExportIssues
            | Action::ExportReport
            | Action::Back
            | Action::SendToAgent(_)
            | Action::ApproveReport
            | Action::OpenIssueSettings => {}
        }
    }

    fn selected_row(&self) -> Option<&morpheus::github::dashboard::Row> {
        let overlay = self.overlay.as_ref()?;
        self.loaded.as_ref()?.snapshot.panels[overlay.panel]
            .rows
            .get(overlay.row?)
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

    fn selected_report(&self) -> Option<&GitHubReport> {
        self.inbox_report(self.overlay.as_ref()?.report?)
    }

    pub fn export_issues(&self) -> std::io::Result<PathBuf> {
        let data = self.loaded.as_ref().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "No issue snapshot is available.",
            )
        })?;
        issues::export_issues(data)
    }

    pub fn export_report(&self) -> std::io::Result<PathBuf> {
        let report = self.selected_report().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "No report is selected.")
        })?;
        issues::export_report(report)
    }

    pub fn paste_draft(&mut self, text: &str) {
        if let Some(editor) = &mut self.editor {
            editor.paste_plain_text(text);
        }
    }

    fn edit_key(&mut self, key: KeyEvent) -> bool {
        if key.code == KeyCode::Char('v') && key.modifiers == KeyModifiers::CONTROL {
            if let Some(text) = crate::util::selection::clipboard_text() {
                self.paste_draft(&text);
            }
            return true;
        }
        let editor = self.editor.as_mut().expect("only called while editing");
        if key.modifiers == KeyModifiers::CONTROL {
            match key.code {
                KeyCode::Char('s') => self.activate(Action::SaveDraft),
                KeyCode::Char('a') => {
                    editor.sel_start = Some(0);
                    editor.sel_end = Some(editor.input.len());
                }
                KeyCode::Char('z') => {
                    editor.clear_selection();
                    editor.undo();
                }
                KeyCode::Char('y') => {
                    editor.clear_selection();
                    editor.redo();
                }
                _ => return false,
            }
            return true;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL)
        {
            return false;
        }
        if editor.has_selection() {
            editor.clear_selection();
            match key.code {
                KeyCode::Char(ch) => {
                    editor.set_draft(ch.to_string());
                    return true;
                }
                KeyCode::Backspace | KeyCode::Delete => {
                    editor.clear_all();
                    return true;
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Enter if self.focus.is_none() => editor.insert_newline(),
            KeyCode::Char(ch) => editor.type_char(ch),
            KeyCode::Backspace => editor.backspace(),
            KeyCode::Delete => editor.delete(),
            KeyCode::Up => editor.cursor_up(editor.input_text_width.get()),
            KeyCode::Down => editor.cursor_down(editor.input_text_width.get()),
            KeyCode::Left => {
                editor.cursor_pos = editor
                    .input
                    .floor_char_boundary(editor.cursor_pos.saturating_sub(1))
            }
            KeyCode::Right => {
                editor.cursor_pos = editor
                    .input
                    .ceil_char_boundary((editor.cursor_pos + 1).min(editor.input.len()))
            }
            KeyCode::Home => {
                editor.cursor_pos = editor.input[..editor.cursor_pos]
                    .rfind('\n')
                    .map_or(0, |index| index + 1)
            }
            KeyCode::End => {
                editor.cursor_pos += editor.input[editor.cursor_pos..]
                    .find('\n')
                    .unwrap_or(editor.input.len() - editor.cursor_pos)
            }
            _ => return false,
        }
        true
    }

    fn set_overlay(&mut self, overlay: Overlay) {
        self.overlay = Some(overlay);
        self.detail_box = DetailBox::default();
        self.pressed = None;
        self.feedback = None;
        self.hits.clear();
        self.focus = Some(Action::Back);
    }

    pub fn handles_shortcut(&self, key: KeyEvent) -> bool {
        key.modifiers == KeyModifiers::CONTROL
            && (key.code == KeyCode::Char('h')
                || self.editor.is_some()
                    && matches!(key.code, KeyCode::Char('a' | 's' | 'v' | 'y' | 'z')))
    }

    fn set_page(&mut self, page: DetailPage) {
        if let Some(mut overlay) = self.overlay.take() {
            overlay.page = page;
            overlay.scroll = 0;
            self.set_overlay(overlay);
        }
    }

    fn prepare(&mut self) {
        let Some(row) = self.selected_row() else {
            return;
        };
        match &row.action {
            RowAction::None => {}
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
