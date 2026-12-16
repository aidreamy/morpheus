//! Fixed observations for the development dashboard.

use std::{collections::HashSet, num::NonZeroU64};

use chrono::{DateTime, Datelike, Duration, Utc};

use super::{
    Dashboard, Inbox, Metric, ReopenEvent, SampleCoverage, fixture_catalog, history::Month,
};
use crate::github::{
    GitHubActor, GitHubIdentity, GitHubReport, ProvenanceHop, ProvenanceRole, ReportKind,
    Repository,
};

struct IssueFixture {
    number: u64,
    title: &'static str,
    body: &'static str,
    open: bool,
}

const ISSUES: &[IssueFixture] = &[
    IssueFixture {
        number: 118,
        title: "[Sessions] Restore drops messages",
        body: "Regression: restore worked before the update. It swallows the error.\nExpected behavior: Messages reappear.\nSteps to reproduce: Reopen a saved session.",
        open: true,
    },
    IssueFixture {
        number: 115,
        title: "[Sessions] Resume stalls",
        body: "Regression: session resume used to work. The restore loop has unbounded retries.",
        open: true,
    },
    IssueFixture {
        number: 112,
        title: "[Sync] Duplicate entries",
        body: "Regression: sync worked correctly before reconnect support.\nExpected behavior: Each entry appears once.",
        open: true,
    },
    IssueFixture {
        number: 109,
        title: "Import files in bulk",
        body: "Support importing a directory of files.",
        open: true,
    },
    IssueFixture {
        number: 108,
        title: "Bug: Search misses folders",
        body: "Actual behavior: Some folders are skipped. The scanner ignores the error.\nSteps to reproduce: Search from a nested folder.",
        open: true,
    },
    IssueFixture {
        number: 106,
        title: "Keyboard pane navigation",
        body: "Expected behavior: Tab moves to the next pane.",
        open: true,
    },
    IssueFixture {
        number: 104,
        title: "[Export] Timestamps are omitted",
        body: "Regression: exports previously worked with timestamps. The formatter hard-codes the configuration.",
        open: false,
    },
    IssueFixture {
        number: 102,
        title: "Bug: Theme resets on resume",
        body: "Actual behavior: The theme resets after reopening the terminal.\nExpected behavior: The last theme stays selected.\nSteps to reproduce: Select a theme and restart.",
        open: true,
    },
    IssueFixture {
        number: 100,
        title: "[Search] Ranking changes",
        body: "Regression: ranking used to work for exact matches. The filter has duplicated validation.",
        open: false,
    },
    IssueFixture {
        number: 98,
        title: "Show sync progress",
        body: "Expected behavior: The status bar reports the number of completed items.",
        open: true,
    },
];

const PR_FEEDBACK: &[(u64, &str)] = &[
    (
        124,
        "The sync callback ignores the error.\nThe queue has unbounded growth.\n\n<details>\n<summary>Prompt to fix all issues</summary>\n\n```\nVerify the failure path in the sync callback. Add a focused test.\n```\n</details>",
    ),
    (
        123,
        "Reporting failures is skipped here: the handler swallows an error.\nThe adapter hard-codes the timeout.",
    ),
    (
        122,
        "The parser hard-codes the endpoint.\nTwo callers have duplicated validation.",
    ),
    (
        121,
        "This fallback ignores the exception.\nThe worker retries in an unbounded loop.",
    ),
];

pub fn sample() -> (Dashboard, Vec<Month>) {
    let repository = Repository::from_slug("fixtures/issues-demo").expect("valid fixture slug");
    let now: DateTime<Utc> = "2026-12-07T12:00:00Z".parse().expect("valid fixture date");
    let since: DateTime<Utc> = "2026-11-08T00:00:00Z".parse().expect("valid fixture date");

    let mut open_issues = HashSet::new();
    let mut reports = Vec::new();
    for item in ISSUES {
        let number = id(item.number);
        if item.open {
            open_issues.insert(number);
        }
        reports.push(report(
            &repository,
            ReportKind::Issue,
            number,
            number,
            item.title,
            item.body,
        ));
    }
    for &(number, feedback) in PR_FEEDBACK {
        reports.push(report(
            &repository,
            ReportKind::PullRequestReview,
            id(number + 1_000),
            id(number),
            "Mock review feedback",
            feedback,
        ));
    }
    let inbox = Inbox {
        reports: reports
            .iter()
            .filter(|report| {
                report.kind() != ReportKind::Issue || open_issues.contains(&report.number())
            })
            .cloned()
            .collect(),
        pulls: SampleCoverage {
            checked: PR_FEEDBACK.len(),
            candidates: PR_FEEDBACK.len(),
            error: None,
        },
        discovery_error: None,
    };

    // Leave the second week empty so the zero baseline is visible.
    let reopenings: Vec<_> = [
        (1, 118),
        (15, 115),
        (16, 118),
        (17, 112),
        (20, 108),
        (22, 115),
        (25, 102),
        (28, 118),
        (29, 104),
        (29, 112),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (day, issue))| ReopenEvent {
        id: id(2_000 + index as u64),
        number: id(issue),
        time: since + Duration::days(day),
    })
    .collect();
    let december_reopenings = reopenings
        .iter()
        .filter(|event| event.time.month() == now.month())
        .count();
    let mut dashboard = Dashboard::from_reports(
        repository,
        since,
        now,
        reports,
        &open_issues,
        reopenings,
        SampleCoverage {
            checked: PR_FEEDBACK.len(),
            candidates: PR_FEEDBACK.len() + 1,
            error: None,
        },
        SampleCoverage {
            checked: ISSUES.len(),
            candidates: ISSUES.len(),
            error: None,
        },
        fixture_catalog(),
    );
    dashboard.inbox = Some(inbox);
    let history = vec![
        Month {
            month: now.format("%Y-%m").to_string(),
            collections: 4,
            partial_reviews: 1,
            practices: dashboard.panels[Metric::Practices as usize].series.clone(),
            regressions: dashboard.panels[Metric::Regressions as usize].rows.len(),
            reopenings: december_reopenings,
            awaiting_clarification: Some(dashboard.panels[Metric::Clarify as usize].rows.len()),
            ..Month::default()
        },
        Month {
            month: "2026-11".into(),
            collections: 9,
            partial_histories: 2,
            practices: vec![
                ("Silently ignored errors".into(), 14),
                ("Unbounded work".into(), 7),
            ],
            regressions: 8,
            reopenings: 7,
            awaiting_clarification: Some(11),
            ..Month::default()
        },
        Month {
            month: "2026-10".into(),
            ..Month::default()
        },
    ];
    (dashboard, history)
}

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("nonzero fixture ID")
}

fn report(
    repository: &Repository,
    kind: ReportKind,
    id: NonZeroU64,
    number: NonZeroU64,
    title: &str,
    body: &str,
) -> GitHubReport {
    let resource = if kind == ReportKind::Issue {
        "issues"
    } else {
        "pull"
    };
    GitHubReport {
        repository: repository.clone(),
        kind,
        id,
        number,
        html_url: format!(
            "https://github.com/{}/{}/{resource}/{number}",
            repository.owner(),
            repository.name()
        ),
        title: title.into(),
        body: Some(body.into()),
        location: None,
        provenance: vec![ProvenanceHop {
            role: ProvenanceRole::Publisher,
            actor: Some(if kind == ReportKind::Issue {
                GitHubActor {
                    identity: GitHubIdentity::User(self::id(1)),
                    name: "demo-maintainer".into(),
                }
            } else {
                GitHubActor {
                    identity: GitHubIdentity::Bot(self::id(2)),
                    name: "coderabbitai[bot]".into(),
                }
            }),
        }],
    }
}
