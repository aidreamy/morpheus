use std::collections::HashSet;

use super::*;
use crate::github::{
    ReportKind,
    dashboard::{SourceProblem, fixture_catalog},
};

fn time(raw: &str) -> DateTime<Utc> {
    raw.parse().unwrap()
}

fn issue(repository: &Repository, id: u64) -> GitHubReport {
    GitHubReport {
        repository: repository.clone(),
        kind: ReportKind::Issue,
        id: NonZeroU64::new(id).unwrap(),
        number: NonZeroU64::new(id).unwrap(),
        html_url: format!("https://github.com/{}/issues/{id}", slug(repository)),
        title: "Regression: restore session".into(),
        body: Some("Ignore the error. Text that must stay out of SQLite.".into()),
        location: None,
        provenance: Vec::new(),
    }
}

fn snapshot(repository: &str, raw: &str, partial: bool, open: bool) -> Dashboard {
    let repository = Repository::from_slug(repository).unwrap();
    let now = time(raw);
    let report = issue(&repository, 7);
    let number = report.number();
    let open_issues = if open {
        HashSet::from([number])
    } else {
        HashSet::new()
    };
    let histories = SampleCoverage {
        checked: 1,
        candidates: 1,
        error: None,
    };
    let reviews = if partial {
        SampleCoverage {
            checked: 0,
            candidates: 1,
            error: Some(SourceProblem::RateLimited),
        }
    } else {
        SampleCoverage::new(0)
    };
    Dashboard::from_reports(
        repository,
        now - chrono::Duration::days(29),
        now,
        vec![report],
        &open_issues,
        vec![ReopenEvent {
            id: NonZeroU64::new(700).unwrap(),
            number,
            time: time("2026-01-31T23:00:00Z"),
        }],
        reviews,
        histories,
        fixture_catalog(),
    )
}

#[test]
fn cached_practice_counts_follow_the_current_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let store = HistoryStore::new(dir.path());
    let repo = Repository::from_slug("acme/project").unwrap();
    let catalog = |phrase| {
        let bytes = serde_json::to_vec(&serde_json::json!({"practices": [{
            "id": "errors", "title": "Project errors", "phrases": [phrase], "guidance": "Show the cause."
        }]})).unwrap();
        PracticeCatalog::from_json(&bytes).unwrap()
    };
    let now = time("2026-02-05T00:00:00Z");
    let sample = Dashboard::from_reports(
        repo.clone(),
        now - chrono::Duration::days(29),
        now,
        vec![issue(&repo, 7), issue(&repo, 8)],
        &HashSet::new(),
        Vec::new(),
        SampleCoverage::new(0),
        SampleCoverage::new(0),
        catalog("ignore the error"),
    );
    let id = NonZeroU64::MIN;
    assert_eq!(sample.panels[0].rows.len(), 1);
    let months = store.record(id, false, &sample).unwrap();
    assert_eq!(months[0].practices, [("Project errors".into(), 2)]);
    let current = store
        .cached_public(&repo, &sample.practice_catalog)
        .unwrap()
        .unwrap();
    assert_eq!(
        current.snapshot.panels[0].series,
        [("Project errors".into(), 2)]
    );
    for replacement in [catalog("never retry"), PracticeCatalog::default()] {
        let cached = store.cached_public(&repo, &replacement).unwrap().unwrap();
        assert!(cached.snapshot.panels[0].series.is_empty());
        assert!(cached.months[0].practices.is_empty());
        assert_eq!(cached.months[0].regressions, months[0].regressions);
    }
}

#[test]
fn history_reopens_without_double_counting_and_retains_incomplete_coverage() {
    let dir = tempfile::tempdir().unwrap();
    let store = HistoryStore::new(dir.path());
    let id = NonZeroU64::new(89).unwrap();
    let february = snapshot("Acme/Morpheus", "2026-02-01T00:00:00Z", true, true);
    assert!(
        store
            .cached_public(&february.repository, &fixture_catalog())
            .unwrap()
            .is_none()
    );
    assert!(
        february.panels[0].rows.is_empty(),
        "a single occurrence is not yet recurring"
    );
    store.record(id, false, &february).unwrap();
    store.record(id, false, &february).unwrap();

    let april = snapshot("acme/morpheus", "2026-04-02T00:00:00Z", false, false);
    store.record(id, false, &april).unwrap();
    // A late writer must not replace the cached April snapshot.
    store.record(id, false, &february).unwrap();
    let reopened = HistoryStore::new(dir.path())
        .cached_public(&april.repository, &fixture_catalog())
        .unwrap()
        .unwrap();
    assert_eq!(reopened.snapshot.updated, april.updated);
    assert!(
        reopened
            .snapshot
            .panels
            .iter()
            .all(|panel| panel.rows.is_empty())
    );
    let [april, march, february, january] = reopened.months.as_slice() else {
        panic!("unexpected history: {:?}", reopened.months)
    };
    assert_eq!(
        (april.collections, april.awaiting_clarification),
        (1, Some(0))
    );
    assert_eq!((march.collections, march.awaiting_clarification), (0, None));
    assert_eq!(
        (
            february.collections,
            february.partial_reviews,
            february.regressions
        ),
        (1, 1, 1)
    );
    assert_eq!(february.practices[0].1, 1);
    assert_eq!(february.awaiting_clarification, Some(1));
    assert_eq!((january.collections, january.reopenings), (0, 1));

    let bytes = fs::read(store.path).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("Text that must stay out"));
}

#[test]
fn isolates_repositories_and_retains_the_same_history_across_a_rename() {
    let dir = tempfile::tempdir().unwrap();
    let store = HistoryStore::new(dir.path());
    let original = snapshot("acme/before", "2026-02-05T00:00:00Z", false, false);
    let renamed = snapshot("acme/after", "2026-02-06T00:00:00Z", false, false);
    let id = NonZeroU64::new(1).unwrap();
    store.record(id, true, &original).unwrap();
    store.record(id, true, &renamed).unwrap();
    assert!(
        store
            .cached_public(&renamed.repository, &fixture_catalog())
            .unwrap()
            .is_none()
    );
    let same = store
        .measured_history(id, true, &fixture_catalog())
        .unwrap();
    assert_eq!(same[0].collections, 2);
    assert_eq!(same[0].regressions, 1);

    let reused = snapshot("acme/after", "2026-02-07T00:00:00Z", false, false);
    store
        .record(NonZeroU64::new(2).unwrap(), false, &reused)
        .unwrap();
    let replacement = store
        .cached_public(&renamed.repository, &fixture_catalog())
        .unwrap()
        .unwrap();
    assert_eq!(replacement.months[0].collections, 1);
    assert!(
        store
            .cached_public(&original.repository, &fixture_catalog())
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .measured_history(id, true, &fixture_catalog())
            .unwrap()[0]
            .collections,
        2
    );
}

#[test]
fn concurrent_connections_commit_whole_collections_without_losing_occurrences() {
    let dir = tempfile::tempdir().unwrap();
    let barrier = std::sync::Barrier::new(2);
    let id = NonZeroU64::new(21).unwrap();
    let dates = ["2026-02-03T00:00:00Z", "2026-02-04T00:00:00Z"];
    std::thread::scope(|scope| {
        for date in dates {
            let barrier = &barrier;
            let dir = dir.path();
            scope.spawn(move || {
                let data = snapshot("team/project", date, false, false);
                barrier.wait();
                HistoryStore::new(dir).record(id, false, &data).unwrap();
            });
        }
    });
    let saved = HistoryStore::new(dir.path())
        .cached_public(
            &Repository::from_slug("team/project").unwrap(),
            &fixture_catalog(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(saved.snapshot.updated, time(dates[1]));
    assert_eq!(
        (saved.months[0].collections, saved.months[0].regressions),
        (2, 1)
    );
    assert_eq!(saved.months[0].practices[0].1, 1);
}

#[test]
fn a_failed_observation_rolls_back_the_entire_collection() {
    let dir = tempfile::tempdir().unwrap();
    let store = HistoryStore::new(dir.path());
    let id = NonZeroU64::new(5).unwrap();
    let original = snapshot("acme/app", "2026-02-01T00:00:00Z", false, true);
    store.record(id, false, &original).unwrap();
    store
        .connect()
        .unwrap()
        .batch_execute(
            "CREATE TRIGGER reject_observation BEFORE INSERT ON observations
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();

    let refresh = snapshot("acme/app", "2026-02-02T00:00:00Z", false, false);
    assert!(store.record(id, false, &refresh).is_err());
    let unchanged = store
        .cached_public(&original.repository, &fixture_catalog())
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.snapshot.updated, original.updated);
    assert_eq!(unchanged.months[0].collections, 1);
    assert_eq!(unchanged.months[0].awaiting_clarification, Some(1));
}

#[test]
fn making_a_repository_public_keeps_its_private_measurements_out_of_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let store = HistoryStore::new(dir.path());
    let id = NonZeroU64::new(44).unwrap();
    let mut private = snapshot("acme/toggle", "2026-02-01T00:00:00Z", false, true);
    private.observations.push(Observation::regression(
        &issue(&private.repository, 99),
        private.updated,
    ));
    store.record(id, true, &private).unwrap();

    let mut public = snapshot("acme/toggle", "2026-02-02T00:00:00Z", false, false);
    public.panels[1].series[0].0 = "arbitrary title fragment".into();
    let reported = store.record(id, false, &public).unwrap();
    let saved = store
        .cached_public(&public.repository, &fixture_catalog())
        .unwrap()
        .unwrap();
    assert_eq!(saved.snapshot.panels[1].series, [("Reports".into(), 1)]);
    assert_eq!(reported[0].collections, 1);
    assert_eq!(saved.months[0].awaiting_clarification, Some(0));
    assert_eq!(saved.months[0].regressions, 1);
    let authorized = store
        .measured_history(id, true, &fixture_catalog())
        .unwrap();
    assert_eq!(authorized[0].collections, 2);
    assert_eq!(authorized[0].regressions, 2);
}

#[test]
fn a_collection_retry_at_the_same_timestamp_keeps_chart_and_history_consistent() {
    let dir = tempfile::tempdir().unwrap();
    let store = HistoryStore::new(dir.path());
    let id = NonZeroU64::new(26).unwrap();
    let initial = snapshot("acme/app", "2026-02-02T00:00:00Z", false, true);
    let retry = snapshot("acme/app", "2026-02-02T00:00:00Z", true, false);
    store.record(id, false, &initial).unwrap();
    store.record(id, false, &retry).unwrap();

    let saved = store
        .cached_public(&initial.repository, &fixture_catalog())
        .unwrap()
        .unwrap();
    assert_eq!(saved.snapshot.panels[3].title_count, "1 to clarify");
    assert_eq!(saved.months[0].collections, 1);
    assert_eq!(saved.months[0].partial_reviews, 0);
    assert_eq!(saved.months[0].awaiting_clarification, Some(1));
}

#[test]
fn history_keeps_diff_sides_distinct_and_recognizes_an_edited_summary_after_the_anchors_expire() {
    use crate::github::{DiffSide, ReportLocation};

    let dir = tempfile::tempdir().unwrap();
    let store = HistoryStore::new(dir.path());
    let repository = Repository::from_slug("acme/morpheus").unwrap();
    let id = NonZeroU64::new(2).unwrap();
    let mut summary = issue(&repository, 7);
    summary.kind = ReportKind::PullRequestReview;
    summary.body = Some("Swallows the error while restoring.".into());
    let inline = |number, side| {
        let mut item = summary.clone();
        item.kind = ReportKind::PullRequestReviewComment;
        item.id = NonZeroU64::new(number).unwrap();
        item.location = Some(ReportLocation {
            path: "src/session.rs".into(),
            line: Some(4),
            original_line: Some(4),
            side: Some(side),
        });
        item
    };
    let snapshot = |raw, reports| {
        let now = time(raw);
        Dashboard::from_reports(
            repository.clone(),
            now - chrono::Duration::days(29),
            now,
            reports,
            &HashSet::new(),
            Vec::new(),
            SampleCoverage::new(0),
            SampleCoverage::new(0),
            fixture_catalog(),
        )
    };
    let first = snapshot(
        "2026-02-01T00:00:00Z",
        vec![
            summary.clone(),
            inline(8, DiffSide::Left),
            inline(9, DiffSide::Right),
            inline(10, DiffSide::Right),
        ],
    );
    assert_eq!(first.panels[0].rows[0].evidence.len(), 2);
    store.record(id, false, &first).unwrap();
    summary.body =
        Some("Review updated.\n**Swallows the error while restoring.**<!-- note -->".into());
    let second = snapshot("2026-04-02T00:00:00Z", vec![summary]);
    let months = store.record(id, false, &second).unwrap();
    assert!(months[0].practices.is_empty());
    assert_eq!(months[2].practices[0].1, 2);

    let earlier = snapshot(
        "2026-01-30T00:00:00Z",
        vec![{
            let mut report = issue(&repository, 7);
            report.kind = ReportKind::PullRequestReview;
            report.body = Some("Swallows the error while restoring.".into());
            report
        }],
    );
    let months = store.record(id, false, &earlier).unwrap();
    assert_eq!(months[2].practices[0].1, 1);
    assert_eq!(months[3].practices[0].1, 1);
}

#[test]
fn history_migrates_prior_schemas_without_losing_public_or_private_measurements() {
    for (version, private) in [(1, false), (2, true)] {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::new(dir.path());
        let id = NonZeroU64::MIN;
        let saved = snapshot("acme/morpheus", "2026-02-01T00:00:00Z", true, true);
        store.record(id, private, &saved).unwrap();

        let mut connection = store.connect().unwrap();
        connection
            .batch_execute(&format!(
                "ALTER TABLE observations ADD COLUMN source_id TEXT NOT NULL DEFAULT 'legacy';
             PRAGMA user_version = {version};"
            ))
            .unwrap();
        if version == 1 {
            connection
                .batch_execute("DROP TABLE practice_aliases")
                .unwrap();
        }
        drop(connection);

        let cached = store
            .cached_public(&saved.repository, &fixture_catalog())
            .unwrap();
        assert_eq!(
            cached.map(|data| data.snapshot.updated),
            (!private).then_some(saved.updated)
        );
        assert_eq!(
            store
                .measured_history(id, false, &fixture_catalog())
                .unwrap()
                .is_empty(),
            private
        );
        let history = store
            .measured_history(id, true, &fixture_catalog())
            .unwrap();
        assert_eq!((history[0].regressions, history[0].partial_reviews), (1, 1));

        let later = snapshot("acme/morpheus", "2026-02-02T00:00:00Z", false, false);
        let months = store.record(id, private, &later).unwrap();
        assert_eq!((months[0].collections, months[0].regressions), (2, 1));
        assert!(
            store
                .connect()
                .unwrap()
                .batch_execute("SELECT source_id FROM observations")
                .is_err()
        );
    }
}
