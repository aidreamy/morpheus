//! Shared collection and report handoff for the desktop and terminal Issues views.

mod workspace;

use std::{num::NonZeroU64, path::PathBuf};

use crate::{
    harness::{ContextManagerState, Harness, context::ContextItem},
    setup::{GitHubSettings, Setup},
};

use super::{
    DelegatedReport, GitHubIdentity, GitHubObserver, GitHubReport, ReportAssessment, ReportKind,
    ReportRef, ReportReview, Repository,
    dashboard::{Dashboard, SourceProblem, history::Month},
};

pub use workspace::{RulePreview, load, verified_rule_root};

pub const GITHUB_TOKEN_KEY: &str = "MORPHEUS_GITHUB_TOKEN";

pub struct Loaded {
    pub repository_id: NonZeroU64,
    pub snapshot: Dashboard,
    pub rule_root: Option<PathBuf>,
    pub history: Vec<Month>,
    pub cached: bool,
    pub private: bool,
    pub history_problem: Option<HistoryProblem>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HistoryProblem {
    SaveFailed,
    RepositoryUnverified,
    PrivateAccessUnverified,
}

#[derive(Clone, Copy, Debug)]
pub struct Problem {
    pub title: &'static str,
    pub next_step: &'static str,
    pub hide_private: bool,
}

impl Problem {
    pub const fn new(title: &'static str, next_step: &'static str) -> Self {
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
                if super::oauth::sign_in_available() {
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

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}. {}", self.title, self.next_step)
    }
}

pub struct ReportSource {
    cwd: PathBuf,
    settings: GitHubSettings,
    repository: Repository,
    root: PathBuf,
    repository_id: NonZeroU64,
    reference: ReportRef,
}

pub struct CheckedReport {
    source: ReportSource,
    pub report: GitHubReport,
    pub review: ReportReview,
}

pub struct ReportHandoff {
    source: ReportSource,
    reviewed: GitHubReport,
    report: DelegatedReport,
}

impl ReportHandoff {
    pub fn title(&self) -> String {
        let kind = if self.source.reference.kind == ReportKind::Issue {
            "issue"
        } else {
            "pull request feedback"
        };
        format!("Review GitHub {kind} #{}", self.source.reference.number)
    }

    pub async fn model_input(self) -> Result<String, String> {
        let message = |problem: Problem| problem.to_string();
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
        self.source.verify_policy().await.map_err(message)?;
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

impl Loaded {
    pub fn can_send_report(&self) -> bool {
        !self.cached
            && self.rule_root.is_some()
            && self.history_problem != Some(HistoryProblem::RepositoryUnverified)
    }

    pub fn report_source(
        &self,
        cwd: PathBuf,
        settings: &GitHubSettings,
        reference: ReportRef,
    ) -> Option<ReportSource> {
        if !self.can_send_report() {
            return None;
        }
        Some(ReportSource {
            cwd,
            settings: settings.clone(),
            repository: self.snapshot.repository.clone(),
            root: self.rule_root.clone()?,
            repository_id: self.repository_id,
            reference,
        })
    }

    pub fn reuse_history(&mut self, previous: Option<&mut Self>) {
        if self.history_problem == Some(HistoryProblem::SaveFailed)
            && self.history.is_empty()
            && let Some(previous) = previous.filter(|data| {
                data.repository_id == self.repository_id && data.private == self.private
            })
        {
            self.history = std::mem::take(&mut previous.history);
        }
    }
}

impl ReportSource {
    async fn verify_policy(&self) -> Result<(), Problem> {
        let current = tokio::task::spawn_blocking(Setup::load)
            .await
            .map_err(|_| {
                Problem::new(
                    "Could not verify the saved GitHub policy",
                    "Refresh Issues and try again.",
                )
            })?;
        if current.github != self.settings {
            return Err(Problem::new(
                "GitHub settings changed",
                "Refresh Issues and review the report again.",
            ));
        }
        Ok(())
    }

    pub async fn review(self, observer: &GitHubObserver) -> Result<CheckedReport, Problem> {
        self.verify_policy().await?;
        let (client, report) = workspace::load_report(&self).await?;
        let review = report
            .review_with_client(observer, &self.settings.approval_policy(), &client)
            .await;
        Ok(CheckedReport {
            source: self,
            report,
            review,
        })
    }
}

impl CheckedReport {
    pub fn into_handoff(self, human_approved: bool) -> Option<ReportHandoff> {
        match self.review.assessment() {
            ReportAssessment::Ready(_) if !human_approved => {}
            ReportAssessment::AwaitingHumanApproval(_) if human_approved => {}
            _ => return None,
        }
        self.review
            .into_delegation(human_approved)
            .map(|report| ReportHandoff {
                source: self.source,
                reviewed: self.report,
                report,
            })
    }
}

pub fn has_report_context(state: &ContextManagerState) -> bool {
    state.items.iter().any(|item| {
        matches!(item, ContextItem::User { original, .. }
            if original.starts_with(DelegatedReport::INPUT_PREFIX))
    })
}

pub fn guard_harness(mut harness: Harness, new_assignment: bool) -> Harness {
    harness = harness.with_system_prompt("GitHub evidence", DelegatedReport::guard_instruction());
    if new_assignment {
        harness = harness.with_system_prompt(
            "Operator assignment",
            "Review the selected GitHub report in this checkout. Validate the finding. In Build mode, make and test a scoped local fix if justified. In Ask mode, report your findings.",
        );
    }
    harness.format_header_context();
    harness
}

pub fn repository_override(value: &str) -> Result<String, &'static str> {
    let value = value.trim();
    if !value.is_empty() && Repository::from_slug(value).is_err() {
        return Err("Enter owner/repository or leave the field blank.");
    }
    Ok(value.into())
}

pub fn parse_allowlist(input: &str) -> Result<Vec<GitHubIdentity>, &'static str> {
    input
        .split(|ch: char| ch.is_whitespace() || ch == ',')
        .filter(|entry| !entry.is_empty())
        .map(str::parse)
        .collect()
}

pub fn extend_allowlist(allowlist: &mut Vec<GitHubIdentity>, added: Vec<GitHubIdentity>) {
    let mut seen: std::collections::HashSet<_> = allowlist.iter().copied().collect();
    allowlist.extend(added.into_iter().filter(|identity| seen.insert(*identity)));
}

pub fn has_manual_token() -> Result<bool, &'static str> {
    let result = keyring::Entry::new(crate::KEYRING_SERVICE, GITHUB_TOKEN_KEY)
        .and_then(|entry| entry.get_password());
    match result {
        Ok(_) => Ok(true),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(_) => Err("Could not read the saved GitHub token in the OS keyring."),
    }
}

pub fn save_manual_token(token: &str) -> Result<&'static str, String> {
    if !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err("Enter a GitHub access token without spaces.".into());
    }
    let result = keyring::Entry::new(crate::KEYRING_SERVICE, GITHUB_TOKEN_KEY).and_then(|entry| {
        if token.is_empty() {
            match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok("Saved GitHub token cleared."),
                Err(error) => Err(error),
            }
        } else {
            entry
                .set_password(token)
                .map(|()| "GitHub token saved to the OS keyring.")
        }
    });
    result.map_err(|error| format!("OS keyring: {error}"))
}

pub fn report_text(input: &str) -> String {
    let mut text = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch != '\n'
            && (ch.is_control()
                || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        {
            text.extend(ch.escape_unicode());
        } else {
            text.push(ch);
        }
    }
    text
}
