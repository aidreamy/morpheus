use std::collections::HashSet;

use chrono::{Days, SecondsFormat};

use super::*;
use crate::github::dashboard::{
    Dashboard, Inbox, PracticeCatalog, ReopenEvent, SampleCoverage, SourceProblem, WINDOW_DAYS,
};

const PULL_REQUEST_LIMIT: usize = 16;
const ISSUE_HISTORY_LIMIT: usize = 40;
// Public unauthenticated requests share GitHub's 60/hour IP budget. Leave
// room for issue discovery and pagination even when all candidates are busy.
const PUBLIC_PULL_REQUEST_LIMIT: usize = 8;
const PUBLIC_ISSUE_HISTORY_LIMIT: usize = 24;
const PULL_REQUEST_BATCH_SIZE: usize = 3;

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

    /// Read open reports for triage and recent activity for the charts.
    /// GitHub's issues feed includes pull requests and their authors.
    pub async fn dashboard(
        &self,
        repository: &Repository,
        repository_id: NonZeroU64,
        now: DateTime<Utc>,
    ) -> Result<Dashboard, GitHubClientError> {
        self.dashboard_with_catalog(repository, repository_id, now, PracticeCatalog::default())
            .await
    }

    pub(in crate::github) async fn dashboard_with_catalog(
        &self,
        repository: &Repository,
        repository_id: NonZeroU64,
        now: DateTime<Utc>,
        catalog: PracticeCatalog,
    ) -> Result<Dashboard, GitHubClientError> {
        let since = now
            .date_naive()
            .checked_sub_days(Days::new(WINDOW_DAYS - 1))
            .and_then(|day| day.and_hms_opt(0, 0, 0))
            .map_or(now, |time| time.and_utc());
        let base = self.repository_endpoint(repository_id, &[]);
        let issue_url = |state| {
            let mut url = Self::extend_endpoint(base.clone(), &["issues"]);
            url.query_pairs_mut()
                .append_pair("state", state)
                .append_pair("sort", "updated")
                .append_pair("direction", "desc");
            url
        };
        let mut open = Vec::new();
        let mut recent = Vec::new();
        let open_error = self
            .collect_pages::<Issue>(issue_url("open"), &mut open)
            .await
            .err();
        if open_error.as_ref().is_some_and(|error| {
            matches!(error, GitHubClientError::RepositoryUnverified)
                || open.is_empty()
                    && matches!(
                        error,
                        GitHubClientError::RateLimited
                            | GitHubClientError::Http(
                                StatusCode::UNAUTHORIZED
                                    | StatusCode::FORBIDDEN
                                    | StatusCode::NOT_FOUND
                            )
                    )
        }) {
            return Err(open_error.unwrap());
        }
        let mut rate_limited = matches!(open_error, Some(GitHubClientError::RateLimited));
        let mut url = issue_url("all");
        url.query_pairs_mut()
            .append_pair("since", &since.to_rfc3339_opts(SecondsFormat::Secs, true));
        let recent_error = if rate_limited {
            Some(GitHubClientError::RateLimited)
        } else {
            self.collect_pages::<Issue>(url, &mut recent).await.err()
        };
        if matches!(recent_error, Some(GitHubClientError::RepositoryUnverified)) {
            return Err(GitHubClientError::RepositoryUnverified);
        }
        if open_error.is_some()
            && open.is_empty()
            && recent.is_empty()
            && let Some(error) = recent_error
        {
            return Err(error);
        }
        rate_limited |= matches!(recent_error, Some(GitHubClientError::RateLimited));
        let source_problem =
            |error: &GitHubClientError| SourceProblem::from_request(error, self.authenticated());
        let mut seen = HashSet::new();
        let (recent_pulls, issues): (Vec<_>, Vec<_>) = recent
            .into_iter()
            .filter(|issue| seen.insert(issue.number))
            .partition(|issue| issue.pull_request.is_some());

        let mut reviews = SampleCoverage::new(recent_pulls.len());
        let mut histories = SampleCoverage::new(issues.len());
        reviews.error = recent_error.as_ref().map(source_problem);
        histories.error = reviews.error;
        let mut reports = Vec::new();
        let mut reopens = Vec::new();
        let open_issues = issues
            .iter()
            .filter(|issue| issue.state.as_deref() == Some("open"))
            .map(|issue| issue.number)
            .collect();
        let (pull_limit, history_limit) = if self.authenticated() {
            (PULL_REQUEST_LIMIT, ISSUE_HISTORY_LIMIT)
        } else {
            (PUBLIC_PULL_REQUEST_LIMIT, PUBLIC_ISSUE_HISTORY_LIMIT)
        };
        seen.clear();
        let (open_pulls, inbox_issues): (Vec<_>, Vec<_>) = open
            .into_iter()
            .filter(|issue| seen.insert(issue.number))
            .partition(|issue| issue.pull_request.is_some());
        let mut inbox = Inbox {
            pulls: SampleCoverage::new(open_pulls.len()),
            reports: inbox_issues
                .into_iter()
                .map(|issue| issue.into_report(repository))
                .collect(),
            discovery_error: open_error.as_ref().map(source_problem),
        };
        let open_numbers: HashSet<_> = open_pulls.iter().map(|pull| pull.number).collect();
        let sampled: HashSet<_> = recent_pulls
            .iter()
            .take(pull_limit)
            .map(|pull| pull.number)
            .collect();
        let mut candidates: Vec<_> = open_pulls
            .into_iter()
            .chain(
                recent_pulls
                    .into_iter()
                    .take(pull_limit)
                    .filter(|pull| !open_numbers.contains(&pull.number)),
            )
            .collect();
        candidates.sort_by_key(|pull| !sampled.contains(&pull.number));

        // A small repo uses the same serial request pattern as a single
        // report. Scan larger backlogs in bounded batches to limit latency.
        let batch_size = if candidates.len() > pull_limit {
            PULL_REQUEST_BATCH_SIZE
        } else {
            1
        };
        let mut authorization_error = None;
        let mut candidates = candidates.into_iter().peekable();
        while !rate_limited && authorization_error.is_none() && candidates.peek().is_some() {
            let mut requests = tokio::task::JoinSet::new();
            for (index, pull) in candidates.by_ref().take(batch_size).enumerate() {
                let number = pull.number;
                let open = open_numbers.contains(&number);
                let details = PullRequest {
                    title: pull.title,
                    user: pull.publication.user,
                };
                let client = self.clone();
                let base = base.clone();
                let repository = repository.clone();
                requests.spawn(async move {
                    let result = client
                        .collect_pull_reports(
                            &repository,
                            base,
                            number,
                            details,
                            (!open).then_some(since),
                            None,
                        )
                        .await;
                    (index, number, open, result)
                });
            }
            let mut results = requests.join_all().await;
            results.sort_by_key(|(index, ..)| *index);
            for (_, number, open, result) in results {
                let sampled = sampled.contains(&number);
                let (items, error) = result?;
                inbox.pulls.checked += usize::from(open && error.is_none());
                reviews.checked += usize::from(sampled && error.is_none());
                for item in items {
                    if sampled
                        && item
                            .updated
                            .is_some_and(|date| (since..=now).contains(&date))
                        && item.submitted.is_none_or(|date| date <= now)
                    {
                        reports.push(item.report.clone());
                    }
                    if open {
                        inbox.reports.push(item.report);
                    }
                }
                if let Some(error) = error {
                    let problem = source_problem(&error);
                    if open {
                        inbox.pulls.error.get_or_insert(problem);
                    }
                    if sampled {
                        reviews.error.get_or_insert(problem);
                    }
                    rate_limited |= matches!(error, GitHubClientError::RateLimited);
                    if matches!(error, GitHubClientError::Http(StatusCode::UNAUTHORIZED)) {
                        authorization_error = Some(problem);
                    }
                }
            }
        }
        let stopped = authorization_error
            .or_else(|| rate_limited.then(|| source_problem(&GitHubClientError::RateLimited)));
        if let Some(problem) = stopped {
            if inbox.pulls.checked < inbox.pulls.candidates {
                inbox.pulls.error = Some(problem);
            }
            if reviews.checked < reviews.candidates.min(pull_limit) {
                reviews.error = Some(problem);
            }
            if !issues.is_empty() {
                histories.error = Some(problem);
            }
        }
        for issue in issues
            .iter()
            .take(if stopped.is_some() { 0 } else { history_limit })
        {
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
        let mut dashboard = Dashboard::from_reports(
            repository.clone(),
            since,
            now,
            reports,
            &open_issues,
            reopens,
            reviews,
            histories,
            catalog,
        );
        let mut report_ids = HashSet::new();
        inbox
            .reports
            .retain(|report| report_ids.insert((report.kind(), report.id())));
        dashboard.inbox = Some(inbox);
        Ok(dashboard)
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
