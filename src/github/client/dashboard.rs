use std::collections::HashSet;

use chrono::{Days, SecondsFormat};

use super::*;
use crate::github::dashboard::{
    Dashboard, ReopenEvent, SampleCoverage, SourceProblem, WINDOW_DAYS,
};

const PULL_REQUEST_LIMIT: usize = 16;
const ISSUE_HISTORY_LIMIT: usize = 40;
// Public unauthenticated requests share GitHub's 60/hour IP budget. Leave
// room for issue discovery and pagination even when all candidates are busy.
const PUBLIC_PULL_REQUEST_LIMIT: usize = 8;
const PUBLIC_ISSUE_HISTORY_LIMIT: usize = 24;

impl GitHubClient {
    pub async fn repository_metadata(
        &self,
        repository: &Repository,
    ) -> Result<super::super::RepositoryMetadata, GitHubClientError> {
        let url = self.endpoint(repository, &[]);
        Ok(self.get(url).await?.json().await?)
    }

    pub async fn check_pull_request_access(
        &self,
        repository_id: NonZeroU64,
    ) -> Result<(), GitHubClientError> {
        let mut url = self.repository_endpoint(repository_id, &["pulls"]);
        url.query_pairs_mut().append_pair("per_page", "1");
        self.get(url).await?;
        Ok(())
    }

    /// Read recent activity once. GitHub's ordered issues feed includes PRs,
    /// so a single discovery request supplies both sets of candidates.
    pub async fn dashboard(
        &self,
        repository: &Repository,
        repository_id: NonZeroU64,
        now: DateTime<Utc>,
    ) -> Result<Dashboard, GitHubClientError> {
        let since = now
            .date_naive()
            .checked_sub_days(Days::new(WINDOW_DAYS - 1))
            .and_then(|day| day.and_hms_opt(0, 0, 0))
            .map_or(now, |time| time.and_utc());
        let base = self.repository_endpoint(repository_id, &[]);
        let mut url = Self::extend_endpoint(base.clone(), &["issues"]);
        url.query_pairs_mut()
            .append_pair("state", "all")
            .append_pair("sort", "updated")
            .append_pair("direction", "desc")
            .append_pair("since", &since.to_rfc3339_opts(SecondsFormat::Secs, true));
        let mut seen = HashSet::new();
        let (pulls, issues): (Vec<_>, Vec<_>) = self
            .pages::<Issue>(url)
            .await?
            .into_iter()
            .filter(|issue| seen.insert(issue.number))
            .partition(|issue| issue.pull_request.is_some());

        let mut reviews = SampleCoverage::new(pulls.len());
        let mut histories = SampleCoverage::new(issues.len());
        let mut reports = Vec::new();
        let mut reopens = Vec::new();
        let mut open_issues = HashSet::new();

        for issue in &issues {
            if issue.state.as_deref() == Some("open") {
                open_issues.insert(issue.number);
            }
        }
        let (pull_limit, history_limit) = if self.authenticated() {
            (PULL_REQUEST_LIMIT, ISSUE_HISTORY_LIMIT)
        } else {
            (PUBLIC_PULL_REQUEST_LIMIT, PUBLIC_ISSUE_HISTORY_LIMIT)
        };
        for pull in pulls.into_iter().take(pull_limit) {
            let details = PullRequest {
                title: pull.title,
                user: pull.publication.user,
            };
            match self
                .collect_pull_reports(
                    repository,
                    base.clone(),
                    pull.number,
                    details,
                    Some(since..=now),
                )
                .await
            {
                Ok(items) => {
                    reviews.checked += 1;
                    reports.extend(items);
                }
                Err(error @ GitHubClientError::RepositoryUnverified) => return Err(error),
                Err(error) => {
                    let problem = SourceProblem::from_request(&error, self.authenticated());
                    reviews.error = Some(problem);
                    if matches!(error, GitHubClientError::RateLimited) && !issues.is_empty() {
                        histories.error = Some(problem);
                    }
                    break;
                }
            }
        }
        for issue in issues.iter().take(if histories.error.is_some() {
            0
        } else {
            history_limit
        }) {
            match self
                .reopen_events(base.clone(), issue.number, since, now)
                .await
            {
                Ok(events) => {
                    histories.checked += 1;
                    reopens.extend(events);
                }
                Err(error @ GitHubClientError::RepositoryUnverified) => return Err(error),
                Err(error) => {
                    histories.error =
                        Some(SourceProblem::from_request(&error, self.authenticated()));
                    break;
                }
            }
        }
        reports.extend(
            issues
                .into_iter()
                .map(|issue| issue.into_report(repository)),
        );
        Ok(Dashboard::from_reports(
            repository.clone(),
            since,
            now,
            reports,
            &open_issues,
            reopens,
            reviews,
            histories,
        ))
    }

    async fn reopen_events(
        &self,
        base: Url,
        number: NonZeroU64,
        since: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<Vec<ReopenEvent>, GitHubClientError> {
        #[derive(Deserialize)]
        struct IssueEvent {
            id: NonZeroU64,
            event: String,
            created_at: DateTime<Utc>,
        }

        let url = Self::extend_endpoint(base, &["issues", &number.to_string(), "events"]);
        let events = self.pages::<IssueEvent>(url).await?;
        Ok(events
            .into_iter()
            .filter(|event| event.event == "reopened" && (since..=now).contains(&event.created_at))
            .map(|event| ReopenEvent {
                id: event.id,
                number,
                time: event.created_at,
            })
            .collect())
    }
}
