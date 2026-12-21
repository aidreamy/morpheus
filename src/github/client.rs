use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU64,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use reqwest::{Client, Response, StatusCode, Url, header, redirect};
use serde::{Deserialize, de::DeserializeOwned};
use thiserror::Error;

use super::{
    DiffSide, GitHubActor, GitHubIdentity, GitHubReport, ProvenanceHop, ProvenanceRole, ReportKind,
    ReportLocation, ReportRef, Repository,
};

const API_URL: &str = "https://api.github.com/";
const API_VERSION: &str = "2026-03-10";
const GET_TIMEOUT: Duration = Duration::from_secs(30);
const GET_RETRY_BUDGET: Duration = Duration::from_secs(45);
const GET_RETRY_DELAYS_MS: [u64; 2] = [500, 1_000];
// Dashboard sampling fans out into several reads. Share extra attempts across
// the collection so a service outage cannot multiply retries by its fan-out.
const COLLECTION_EXTRA_ATTEMPTS: usize = 4;
static API_TRANSPORT: OnceLock<Option<Client>> = OnceLock::new();

mod dashboard;

#[derive(Debug, Error)]
pub enum GitHubClientError {
    #[error("invalid GitHub repository owner or name")]
    InvalidRepository,
    #[error("invalid GitHub access token")]
    InvalidToken,
    #[error("GitHub request returned HTTP {0}")]
    Http(StatusCode),
    #[error("GitHub request limit reached")]
    RateLimited,
    #[error("invalid or repeated GitHub pagination link")]
    InvalidPagination,
    #[error("GitHub response was not bound to the requested repository")]
    RepositoryUnverified,
    #[error("GitHub request failed: {0}")]
    Request(#[from] reqwest::Error),
    #[error("GitHub HTTPS transport could not be initialized")]
    TransportUnavailable,
}

/// GitHub.com REST client. Capture runs only when called by the host.
#[derive(Clone)]
pub struct GitHubClient {
    http: Client,
    base: Url,
    authorization: Option<header::HeaderValue>,
    extra_attempts: Option<Arc<AtomicUsize>>,
}

impl GitHubClient {
    /// Use `None` for public repositories. For private ones, the caller can
    /// supply a short-lived installation token or a fine-grained token.
    pub fn new(token: Option<&str>) -> Result<Self, GitHubClientError> {
        let base = Url::parse(API_URL).expect("valid GitHub API URL");
        Self::with_transport(base, Self::live_transport()?.clone(), token)
    }

    pub(super) fn with_read_retries(mut self) -> Self {
        self.extra_attempts = Some(Arc::new(AtomicUsize::new(0)));
        self
    }

    pub(super) fn live_transport() -> Result<&'static Client, GitHubClientError> {
        API_TRANSPORT
            .get_or_init(|| {
                let base = Url::parse(API_URL).expect("valid GitHub API URL");
                Self::build_transport(&base).ok()
            })
            .as_ref()
            .ok_or(GitHubClientError::TransportUnavailable)
    }

    #[cfg(test)]
    fn with_base(base: Url, token: Option<&str>) -> Result<Self, GitHubClientError> {
        let http = Self::build_transport(&base)?;
        Self::with_transport(base, http, token)
    }

    fn build_transport(base: &Url) -> Result<Client, reqwest::Error> {
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::ACCEPT,
            header::HeaderValue::from_static("application/vnd.github+json"),
        );
        headers.insert(
            "x-github-api-version",
            header::HeaderValue::from_static(API_VERSION),
        );
        let api = base.clone();
        Client::builder()
            .user_agent(concat!("morpheus/", env!("CARGO_PKG_VERSION")))
            .default_headers(headers)
            .timeout(GET_TIMEOUT)
            .retry(reqwest::retry::never())
            .redirect(redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() < 10 && same_api(&api, attempt.url()) {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .build()
    }

    fn with_transport(
        base: Url,
        http: Client,
        token: Option<&str>,
    ) -> Result<Self, GitHubClientError> {
        let authorization = token
            .map(|token| {
                if token.is_empty() || token.bytes().any(|byte| byte.is_ascii_whitespace()) {
                    return Err(GitHubClientError::InvalidToken);
                }
                let mut value = header::HeaderValue::from_str(&format!("Bearer {token}"))
                    .map_err(|_| GitHubClientError::InvalidToken)?;
                value.set_sensitive(true);
                Ok(value)
            })
            .transpose()?;
        Ok(Self {
            http,
            base,
            authorization,
            extra_attempts: None,
        })
    }

    fn authenticated(&self) -> bool {
        self.authorization.is_some()
    }

    /// Resolve the personal account represented by this client's credential.
    pub async fn authenticated_user_id(&self) -> Result<Option<NonZeroU64>, GitHubClientError> {
        if !self.authenticated() {
            return Ok(None);
        }
        let url = Self::extend_endpoint(self.base.clone(), &["user"]);
        let response = self.get(url.clone()).await?;
        // A public profile reached through a redirect does not prove who
        // authenticated the request.
        if response.url() != &url {
            return Ok(None);
        }
        let account: Account = response.json().await?;
        Ok(if account.kind == AccountKind::User {
            account.id
        } else {
            None
        })
    }

    /// Capture open issues, including issues published by apps. GitHub also
    /// returns pull requests from this endpoint, so filter by its PR marker.
    pub async fn list_issues(
        &self,
        repository: &Repository,
    ) -> Result<Vec<GitHubReport>, GitHubClientError> {
        let url = self.endpoint(repository, &["issues"]);
        let issues = self.pages::<Issue>(url).await?;
        Ok(issues
            .into_iter()
            .filter(|issue| issue.pull_request.is_none())
            .map(|issue| issue.into_report(repository))
            .collect())
    }

    /// Discover open pull requests without fetching every discussion.
    pub async fn list_open_pull_requests(
        &self,
        repository: &Repository,
    ) -> Result<Vec<NonZeroU64>, GitHubClientError> {
        #[derive(Deserialize)]
        struct PullRequestNumber {
            number: NonZeroU64,
        }
        let url = self.endpoint(repository, &["pulls"]);
        let pulls = self.pages::<PullRequestNumber>(url).await?;
        Ok(pulls.into_iter().map(|pull| pull.number).collect())
    }

    /// Capture discussion comments, submitted reviews with a body, and inline
    /// comments. The parent PR supplies the upstream author for each report.
    pub async fn pull_request_reports(
        &self,
        repository: &Repository,
        number: NonZeroU64,
    ) -> Result<Vec<GitHubReport>, GitHubClientError> {
        let number_segment = number.to_string();
        let url = self.endpoint(repository, &["pulls", &number_segment]);
        let pull: PullRequest = self.get(url).await?.json().await?;
        let (reports, error) = self
            .collect_pull_reports(
                repository,
                self.endpoint(repository, &[]),
                number,
                pull,
                None,
                None,
            )
            .await?;
        match error {
            Some(error) => Err(error),
            None => Ok(reports.into_iter().map(|item| item.report).collect()),
        }
    }

    /// Refresh a selected report using the same repository and provenance
    /// boundary as the dashboard. Deleted reports and unpublished drafts
    /// cannot be delegated from an old dashboard row.
    pub async fn report(
        &self,
        repository: &Repository,
        repository_id: NonZeroU64,
        reference: ReportRef,
    ) -> Result<Option<GitHubReport>, GitHubClientError> {
        let number = reference.number.to_string();
        if reference.kind == ReportKind::Issue {
            let url = self.repository_endpoint(repository_id, &["issues", &number]);
            let issue: Issue = self.get(url).await?.json().await?;
            if issue.pull_request.is_some() {
                return Ok(None);
            }
            let report = issue.into_report(repository);
            return Ok((report.reference() == reference).then_some(report));
        }

        let url = self.repository_endpoint(repository_id, &["pulls", &number]);
        let pull: PullRequest = self.get(url).await?.json().await?;
        let (reports, error) = self
            .collect_pull_reports(
                repository,
                self.repository_endpoint(repository_id, &[]),
                reference.number,
                pull,
                None,
                Some(reference.kind),
            )
            .await?;
        if let Some(error) = error {
            return Err(error);
        }
        Ok(reports
            .into_iter()
            .map(|item| item.report)
            .find(|report| report.reference() == reference))
    }

    async fn collect_pull_reports(
        &self,
        repository: &Repository,
        base: Url,
        number: NonZeroU64,
        pull: PullRequest,
        since: Option<DateTime<Utc>>,
        selected: Option<ReportKind>,
    ) -> Result<(Vec<PublishedReport>, Option<GitHubClientError>), GitHubClientError> {
        let number_segment = number.to_string();
        let author = pull.user.as_ref().and_then(Account::actor);
        let url = |resource, collection| {
            Self::extend_endpoint(base.clone(), &[resource, &number_segment, collection])
        };
        let mut discussion_url = url("issues", "comments");
        if let Some(since) = since {
            discussion_url
                .query_pairs_mut()
                .append_pair("since", &since.to_rfc3339());
        }
        // Collect all inline roots, including older parents of recent replies.
        // Read review states afterwards so drafts created during the read
        // cannot slip past an earlier list of review states.
        let mut error = None;
        let mut discussion = Vec::new();
        let mut inline = Vec::new();
        let mut reviews = Vec::new();
        for (kind, url, publications) in [
            (
                ReportKind::PullRequestComment,
                discussion_url,
                &mut discussion,
            ),
            (
                ReportKind::PullRequestReviewComment,
                url("pulls", "comments"),
                &mut inline,
            ),
            (
                ReportKind::PullRequestReview,
                url("pulls", "reviews"),
                &mut reviews,
            ),
        ] {
            // Inline reports need a submitted review and their thread root.
            if selected.is_some_and(|selected| {
                kind != selected
                    && (selected, kind)
                        != (
                            ReportKind::PullRequestReviewComment,
                            ReportKind::PullRequestReview,
                        )
            }) {
                continue;
            }
            match self
                .collect_pages::<PullRequestPublication>(url, publications)
                .await
            {
                Ok(()) => {}
                Err(error @ GitHubClientError::RepositoryUnverified) => return Err(error),
                Err(limited @ GitHubClientError::RateLimited) => {
                    error = Some(limited);
                    break;
                }
                Err(problem) => {
                    error.get_or_insert(problem);
                }
            }
        }
        let submitted: HashMap<_, _> = reviews
            .iter()
            .filter(|review| {
                review
                    .state
                    .as_deref()
                    .is_some_and(|state| state != "PENDING")
            })
            .map(|review| (review.publication.id, review.submitted_at))
            .collect();
        inline.retain(|item| {
            item.pull_request_review_id
                .is_none_or(|id| submitted.contains_key(&id))
        });

        let mut reports = Vec::new();
        for (kind, items) in [
            (ReportKind::PullRequestComment, discussion),
            (ReportKind::PullRequestReview, reviews),
            (ReportKind::PullRequestReviewComment, inline),
        ] {
            if selected.is_some_and(|selected| kind != selected) {
                continue;
            }
            let thread_authors: HashMap<_, _> = items
                .iter()
                .filter(|item| {
                    kind == ReportKind::PullRequestReviewComment && item.in_reply_to_id.is_none()
                })
                .map(|item| (item.publication.id, item.publication.provenance()))
                .collect();
            for item in items {
                if item.state.as_deref() == Some("PENDING")
                    || item
                        .publication
                        .body
                        .as_deref()
                        .is_none_or(|body| body.trim().is_empty())
                {
                    continue;
                }
                let mut provenance = item.publication.provenance();
                if kind == ReportKind::PullRequestReviewComment
                    && let Some(parent_id) = item.in_reply_to_id
                {
                    // GitHub links inline replies directly to the top-level
                    // comment. An unavailable parent is an unresolved hop.
                    if let Some(parent) = thread_authors.get(&parent_id) {
                        provenance.extend(parent.iter().map(|hop| ProvenanceHop {
                            role: ProvenanceRole::ReviewThreadAuthor,
                            actor: hop.actor.clone(),
                        }));
                    } else {
                        provenance.push(ProvenanceHop {
                            role: ProvenanceRole::ReviewThreadAuthor,
                            actor: None,
                        });
                    }
                }
                provenance.push(ProvenanceHop {
                    role: ProvenanceRole::PullRequestAuthor,
                    actor: author.clone(),
                });
                let updated = item.updated_at.or(item.submitted_at).or(item.created_at);
                let submitted = item
                    .pull_request_review_id
                    .and_then(|id| submitted.get(&id).copied().flatten());
                let report = GitHubReport {
                    repository: repository.clone(),
                    kind,
                    id: item.publication.id,
                    number,
                    html_url: item.publication.html_url,
                    title: pull.title.clone(),
                    body: item.publication.body,
                    location: item.path.map(|path| ReportLocation {
                        path,
                        line: item.line,
                        original_line: item.original_line,
                        side: item.side,
                    }),
                    provenance,
                };
                reports.push(PublishedReport {
                    report,
                    updated,
                    submitted,
                });
            }
        }
        Ok((reports, error))
    }

    fn endpoint(&self, repository: &Repository, suffix: &[&str]) -> Url {
        Self::extend_endpoint(
            Self::extend_endpoint(
                self.base.clone(),
                &["repos", &repository.owner, &repository.name],
            ),
            suffix,
        )
    }

    fn repository_endpoint(&self, id: NonZeroU64, suffix: &[&str]) -> Url {
        Self::extend_endpoint(
            Self::extend_endpoint(self.base.clone(), &["repositories", &id.to_string()]),
            suffix,
        )
    }

    fn extend_endpoint(mut url: Url, suffix: &[&str]) -> Url {
        url.path_segments_mut()
            .expect("GitHub API URL has path segments")
            .pop_if_empty()
            .extend(suffix.iter().copied());
        url
    }

    async fn get(&self, url: Url) -> Result<Response, GitHubClientError> {
        let mut request = self.http.get(url.clone());
        if let Some(value) = &self.authorization {
            request = request.header(header::AUTHORIZATION, value.clone());
        }
        let response = if let Some(budget) = &self.extra_attempts {
            Self::get_with_retry(request, budget).await?
        } else {
            request.send().await?
        };
        if self.bound_endpoint(&url) && response.url().path() != url.path() {
            return Err(GitHubClientError::RepositoryUnverified);
        }
        if !response.status().is_success() {
            let status = response.status();
            if status == StatusCode::TOO_MANY_REQUESTS
                || (status == StatusCode::FORBIDDEN && forbidden_rate_limit(response).await)
            {
                return Err(GitHubClientError::RateLimited);
            }
            return Err(GitHubClientError::Http(status));
        }
        Ok(response)
    }

    async fn get_with_retry(
        request: reqwest::RequestBuilder,
        budget: &AtomicUsize,
    ) -> reqwest::Result<Response> {
        let deadline = Instant::now() + GET_RETRY_BUDGET;
        let mut delays = GET_RETRY_DELAYS_MS.into_iter();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let result = request
                .try_clone()
                .expect("GET requests have no body")
                .timeout(GET_TIMEOUT.min(remaining))
                .send()
                .await;
            let transient = match &result {
                Ok(response) => {
                    matches!(
                        response.status(),
                        StatusCode::REQUEST_TIMEOUT
                            | StatusCode::BAD_GATEWAY
                            | StatusCode::SERVICE_UNAVAILABLE
                            | StatusCode::GATEWAY_TIMEOUT
                            | StatusCode::INTERNAL_SERVER_ERROR
                    ) && !response.headers().contains_key(header::RETRY_AFTER)
                        && response
                            .headers()
                            .get("x-ratelimit-remaining")
                            .is_none_or(|value| value != "0")
                }
                Err(error) => error.is_connect() || error.is_timeout(),
            };
            let Some(backoff) = delays.next().filter(|_| transient) else {
                return result;
            };
            let mut random = [0_u8; 2];
            let delay = if getrandom::fill(&mut random).is_ok() {
                backoff / 2 + u64::from(u16::from_ne_bytes(random)) % (backoff / 2)
            } else {
                backoff
            };
            let delay = Duration::from_millis(delay);
            if deadline.saturating_duration_since(Instant::now()) <= delay
                || budget.fetch_add(1, Ordering::Relaxed) >= COLLECTION_EXTRA_ATTEMPTS
            {
                return result;
            }
            drop(result);
            tokio::time::sleep(delay).await;
        }
    }

    fn bound_endpoint(&self, url: &Url) -> bool {
        url.path()
            .strip_prefix(self.base.path())
            .is_some_and(|path| path.starts_with("repositories/"))
    }

    async fn pages<T: DeserializeOwned>(&self, url: Url) -> Result<Vec<T>, GitHubClientError> {
        let mut items = Vec::new();
        self.collect_pages(url, &mut items).await?;
        Ok(items)
    }

    async fn collect_pages<T: DeserializeOwned>(
        &self,
        mut url: Url,
        items: &mut Vec<T>,
    ) -> Result<(), GitHubClientError> {
        url.query_pairs_mut().append_pair("per_page", "100");
        let bound_path = self.bound_endpoint(&url).then(|| url.path().to_owned());
        let mut next = Some(url);
        let mut visited = HashSet::new();

        while let Some(url) = next {
            if !same_api(&self.base, &url) || !visited.insert(url.clone()) {
                return Err(GitHubClientError::InvalidPagination);
            }
            if bound_path.as_ref().is_some_and(|path| url.path() != path) {
                return Err(GitHubClientError::RepositoryUnverified);
            }
            let response = self.get(url).await?;
            let link = next_page(&response);
            items.extend(response.json::<Vec<T>>().await?);
            next = link?;
        }

        Ok(())
    }
}

struct PublishedReport {
    report: GitHubReport,
    updated: Option<DateTime<Utc>>,
    submitted: Option<DateTime<Utc>>,
}

async fn forbidden_rate_limit(mut response: Response) -> bool {
    let headers = response.headers();
    if headers.contains_key(header::RETRY_AFTER)
        || headers
            .get("x-ratelimit-remaining")
            .is_some_and(|remaining| remaining == "0")
    {
        return true;
    }

    // Secondary limits can omit both signals. Read only a small error body
    // for classification, and leave all server-supplied text at this boundary.
    const ERROR_BODY_LIMIT: usize = 8 * 1024;
    #[derive(Deserialize)]
    struct ForbiddenBody {
        message: String,
    }
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        if chunk.len() > ERROR_BODY_LIMIT - body.len() {
            return false;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice::<ForbiddenBody>(&body)
        .is_ok_and(|error| error.message.to_ascii_lowercase().contains("rate limit"))
}

fn same_api(base: &Url, url: &Url) -> bool {
    base.origin() == url.origin() && url.username().is_empty() && url.password().is_none()
}

fn next_page(response: &Response) -> Result<Option<Url>, GitHubClientError> {
    for value in response.headers().get_all(header::LINK) {
        let mut links = value
            .to_str()
            .map_err(|_| GitHubClientError::InvalidPagination)?
            .trim();
        while !links.is_empty() {
            let (target, relations) = links
                .strip_prefix('<')
                .and_then(|link| link.split_once('>'))
                .ok_or(GitHubClientError::InvalidPagination)?;
            let (parameters, remaining) = relations.split_once(',').unwrap_or((relations, ""));
            if parameters
                .split(';')
                .any(|param| param.trim() == r#"rel="next""#)
            {
                return response
                    .url()
                    .join(target)
                    .map(Some)
                    .map_err(|_| GitHubClientError::InvalidPagination);
            }
            links = remaining.trim_start();
        }
    }
    Ok(None)
}

#[derive(Deserialize)]
struct Account {
    id: Option<NonZeroU64>,
    login: String,
    #[serde(rename = "type")]
    kind: AccountKind,
}

#[derive(Deserialize, PartialEq, Eq)]
enum AccountKind {
    User,
    Bot,
    #[serde(other)]
    Unknown,
}

impl Account {
    fn actor(&self) -> Option<GitHubActor> {
        let id = self.id?;
        let identity = match self.kind {
            AccountKind::User => GitHubIdentity::User(id),
            AccountKind::Bot => GitHubIdentity::Bot(id),
            AccountKind::Unknown => return None,
        };
        Some(GitHubActor {
            identity,
            name: self.login.clone(),
        })
    }
}

#[derive(Deserialize)]
struct App {
    id: Option<NonZeroU64>,
    slug: Option<String>,
    name: String,
}

#[derive(Deserialize)]
struct Publication {
    id: NonZeroU64,
    user: Option<Account>,
    html_url: String,
    body: Option<String>,
    performed_via_github_app: Option<App>,
}

impl Publication {
    fn is_automated(&self) -> bool {
        self.performed_via_github_app.is_some()
            || self
                .user
                .as_ref()
                .is_some_and(|user| user.kind == AccountKind::Bot)
    }

    fn provenance(&self) -> Vec<ProvenanceHop> {
        let account = self.user.as_ref().and_then(Account::actor);
        let Some(app) = &self.performed_via_github_app else {
            return vec![ProvenanceHop {
                role: ProvenanceRole::Publisher,
                actor: account,
            }];
        };

        let mut hops = vec![ProvenanceHop {
            role: ProvenanceRole::Publisher,
            actor: app.id.map(|id| GitHubActor {
                identity: GitHubIdentity::App(id),
                name: app.slug.as_ref().unwrap_or(&app.name).clone(),
            }),
        }];
        // An App token publishes as its bot account. An App acting on
        // behalf of a person has a second principal to verify.
        if !matches!(
            account.as_ref().map(|actor| actor.identity),
            Some(GitHubIdentity::Bot(_))
        ) {
            hops.push(ProvenanceHop {
                role: ProvenanceRole::PublisherAccount,
                actor: account,
            });
        }
        hops
    }
}

#[derive(Deserialize)]
struct Issue {
    #[serde(flatten)]
    publication: Publication,
    title: String,
    number: NonZeroU64,
    pull_request: Option<serde::de::IgnoredAny>,
    state: Option<String>,
}

impl Issue {
    fn into_report(self, repository: &Repository) -> GitHubReport {
        let mut provenance = self.publication.provenance();
        // The issue identifies the publisher. An app's upstream conversation
        // is outside the provenance that this payload can attest.
        if self.publication.is_automated() {
            provenance.push(ProvenanceHop {
                role: ProvenanceRole::AutomationOrigin,
                actor: None,
            });
        }
        GitHubReport {
            repository: repository.clone(),
            kind: ReportKind::Issue,
            id: self.publication.id,
            number: self.number,
            html_url: self.publication.html_url,
            title: self.title,
            body: self.publication.body,
            location: None,
            provenance,
        }
    }
}

#[derive(Deserialize)]
struct PullRequest {
    title: String,
    user: Option<Account>,
}

#[derive(Deserialize)]
struct PullRequestPublication {
    #[serde(flatten)]
    publication: Publication,
    state: Option<String>,
    path: Option<String>,
    line: Option<u64>,
    original_line: Option<u64>,
    side: Option<DiffSide>,
    in_reply_to_id: Option<NonZeroU64>,
    pull_request_review_id: Option<NonZeroU64>,
    created_at: Option<DateTime<Utc>>,
    updated_at: Option<DateTime<Utc>>,
    submitted_at: Option<DateTime<Utc>>,
}

#[cfg(test)]
pub(super) mod tests;
