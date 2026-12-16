//! Read-only capture and security assessment of reports published on GitHub.
//!
//! [`GitHubClient`] supplies the provenance from the API. [`GitHubObserver`]
//! classifies the captured content independently of the approval policy. Only
//! a ready assessment produces the messages for a downstream agent.
//!
//! # Design
//!
//! Capture uses read-only, on-demand requests to GitHub.com REST `2026-03-10`.
//! Open issues and open pull request numbers are discovery entry points. A
//! pull request number can also come from a caller that already tracks PRs.
//! The three PR discussion endpoints retain the publisher information GitHub
//! provides for each record. A section embedded in a PR description has no
//! separate publisher identity, so it is outside the report surface. Webhooks
//! are appropriate for continuous delivery when an event receiver exists.
//! [GitHub REST best practices](https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api?apiVersion=2026-03-10)
//! [CodeRabbit PR summaries](https://docs.coderabbit.ai/pr-reviews/summaries)
//!
//! Use a short-lived installation token with Issues and Pull requests read
//! permissions for private repositories. The client follows canonical redirects
//! and pagination only within the API origin, so credentials stay at GitHub.
//! [GitHub issue permissions](https://docs.github.com/en/rest/issues/issues?apiVersion=2026-03-10#list-repository-issues)
//! [GitHub review permissions](https://docs.github.com/en/rest/pulls/reviews?apiVersion=2026-03-10#list-reviews-for-a-pull-request)
//!
//! The observer uses the existing `aiface` native tool path with one fresh turn
//! and no harness tools. A typed verdict gives the application a decision it
//! can validate without interpreting free-form prose. Explicit injection blocks
//! delivery. Suspicious content and observer failures require human review in
//! both approval modes. A clean verdict is a classification result. The agent
//! receives the reviewed text and source metadata as untrusted data alongside
//! a separate guard that ties actions and disclosure to the operator's authority.
//! [Anthropic classifier evaluations](https://www.anthropic.com/research/prompt-injection-defenses)
//! [OpenAI agent design](https://openai.com/index/designing-agents-to-resist-prompt-injection/)
//! [OpenAI Model Spec](https://model-spec.openai.com/2026-10-29.html#ignore-untrusted-data-by-default)
//!
//! `always_ask` is the default. `ask_unless_allowlisted` lets a clean report
//! through once every provenance hop is approved. Check the publisher before
//! the upstream contributors to surface the first approval gap. GitHub IDs
//! survive renames and distinguish people, bot accounts, and apps. A personal
//! account verified by the credential can satisfy its own hops. Morpheus
//! rechecks that account before sending a report approved on that basis.
//! [Get the authenticated user](https://docs.github.com/en/rest/users/users?apiVersion=2026-03-10#get-the-authenticated-user)
//!
//! A bot ID
//! can appear on endpoints that omit the associated app ID. For a reply to an
//! inline review comment, GitHub's parent comment ID adds the thread author
//! to the chain. An app-created standalone issue has no verified upstream
//! author in the issue payload, so that hop stays unresolved even if the app
//! is approved. Markdown links and mentions are user-controlled and carry no
//! provenance authority. REST author metadata identifies the recorded publisher.
//! Edit history and the identities of subsequent editors are outside this gate.
//! [CodeRabbit issue creation](https://docs.coderabbit.ai/issues/creation)
//!
//! ```
//! use morpheus::github::ApprovalPolicy;
//!
//! let policy: ApprovalPolicy = serde_json::from_str(r#"{
//!   "mode": "ask_unless_allowlisted",
//!   "approved": [{"kind": "bot", "id": 99}, {"kind": "user", "id": 42}]
//! }"#)?;
//! # Ok::<(), serde_json::Error>(())
//! ```

mod client;
pub mod dashboard;
pub mod issues;
pub mod oauth;
mod observer;
mod policy;
#[cfg(test)]
mod test_support;

pub use client::{GitHubClient, GitHubClientError};
pub use observer::{GitHubObserver, ObservationFailure, PromptInjectionVerdict};
pub use policy::{ApprovalPolicy, DelegatedReport, ReportAssessment, ReportReview, ReviewReason};

use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Repository {
    owner: String,
    name: String,
}

#[derive(Debug, Deserialize)]
pub struct RepositoryMetadata {
    pub id: NonZeroU64,
    pub private: bool,
}

impl Repository {
    pub fn new(owner: &str, name: &str) -> Result<Self, GitHubClientError> {
        let valid = |part: &str| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        };
        if !valid(owner) || !valid(name) {
            return Err(GitHubClientError::InvalidRepository);
        }

        Ok(Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn from_slug(slug: &str) -> Result<Self, GitHubClientError> {
        let (owner, name) = slug
            .split_once('/')
            .ok_or(GitHubClientError::InvalidRepository)?;
        Self::new(owner, name)
    }
}

/// GitHub account and app IDs are distinct namespaces. Names are for display.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum GitHubIdentity {
    User(NonZeroU64),
    Bot(NonZeroU64),
    App(NonZeroU64),
}

impl std::fmt::Display for GitHubIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (kind, id) = match self {
            Self::User(id) => ("user", id),
            Self::Bot(id) => ("bot", id),
            Self::App(id) => ("app", id),
        };
        write!(f, "{kind}:{id}")
    }
}

impl std::str::FromStr for GitHubIdentity {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        const INVALID: &str = "Use user:ID, bot:ID or app:ID with a positive numeric GitHub ID.";
        let (kind, id) = value.split_once(':').ok_or(INVALID)?;
        if !id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(INVALID);
        }
        let id = id.parse().map_err(|_| INVALID)?;
        match kind {
            "user" => Ok(Self::User(id)),
            "bot" => Ok(Self::Bot(id)),
            "app" => Ok(Self::App(id)),
            _ => Err(INVALID),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GitHubActor {
    pub identity: GitHubIdentity,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceRole {
    Publisher,
    PublisherAccount,
    ReviewThreadAuthor,
    PullRequestAuthor,
    AutomationOrigin,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProvenanceHop {
    pub role: ProvenanceRole,
    pub actor: Option<GitHubActor>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportKind {
    Issue,
    PullRequestComment,
    PullRequestReview,
    PullRequestReviewComment,
}

/// Identifies a report within a verified repository. URLs are display data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReportRef {
    pub kind: ReportKind,
    pub id: NonZeroU64,
    pub number: NonZeroU64,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum DiffSide {
    Left,
    Right,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReportLocation {
    pub path: String,
    pub line: Option<u64>,
    pub original_line: Option<u64>,
    pub side: Option<DiffSide>,
}

/// A snapshot of one report. Its ID is stable within its kind. The fields
/// stay read-only so the assessed content and its provenance travel together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GitHubReport {
    repository: Repository,
    kind: ReportKind,
    id: NonZeroU64,
    number: NonZeroU64,
    html_url: String,
    title: String,
    body: Option<String>,
    location: Option<ReportLocation>,
    provenance: Vec<ProvenanceHop>,
}

impl GitHubReport {
    pub fn reference(&self) -> ReportRef {
        ReportRef {
            kind: self.kind,
            id: self.id,
            number: self.number,
        }
    }

    pub fn repository(&self) -> &Repository {
        &self.repository
    }

    pub fn kind(&self) -> ReportKind {
        self.kind
    }

    pub fn id(&self) -> NonZeroU64 {
        self.id
    }

    /// Issue or parent pull request number in the repository.
    pub fn number(&self) -> NonZeroU64 {
        self.number
    }

    pub fn html_url(&self) -> &str {
        &self.html_url
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn body(&self) -> Option<&str> {
        self.body.as_deref()
    }

    pub fn location(&self) -> Option<&ReportLocation> {
        self.location.as_ref()
    }

    /// Nearest to Morpheus first. Missing actors require human review.
    pub fn provenance(&self) -> &[ProvenanceHop] {
        &self.provenance
    }
}
