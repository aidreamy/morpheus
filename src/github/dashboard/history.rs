//! Local, repository-scoped issue measurements. The archive contains no
//! credentials, report bodies, evidence excerpts, or agent instructions.

use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io,
    num::NonZeroU64,
    path::{Path, PathBuf},
};

use chrono::{DateTime, Months, NaiveDate, Utc};
use diesel::{
    Connection, RunQueryDsl, SqliteConnection,
    connection::SimpleConnection,
    sql_query,
    sql_types::{BigInt, Integer, Text},
};
use serde::{Deserialize, Serialize};
use xxhash_rust::xxh3::xxh3_128;

use super::{Dashboard, Metric, Panel, PracticeCatalog, ReopenEvent, SampleCoverage};
use crate::github::{GitHubReport, Repository};

const SCHEMA: &str = include_str!("history.sql");
const SCHEMA_VERSION: i32 = 3;
const PRACTICE_ALIASES: &str = "
    CREATE TABLE IF NOT EXISTS practice_aliases (
        repository_id TEXT NOT NULL,
        private INTEGER NOT NULL,
        rule TEXT NOT NULL,
        statement TEXT NOT NULL,
        anchor TEXT NOT NULL,
        PRIMARY KEY (repository_id, private, rule, statement)
    );
";

#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    #[error("could not access the issue history file")]
    Io(#[from] io::Error),
    #[error("could not open the issue history database")]
    Connection(#[from] diesel::ConnectionError),
    #[error("could not query the issue history database")]
    Query(#[from] diesel::result::Error),
    #[error("could not decode the saved dashboard")]
    Snapshot(#[from] serde_json::Error),
    #[error("issue history schema {0} is unsupported")]
    UnsupportedSchema(i32),
}

#[derive(Debug)]
pub struct Observation {
    kind: &'static str,
    rule: String,
    key: String,
    statement_alias: Option<String>,
    legacy_key: Option<String>,
    date: NaiveDate,
}

impl Observation {
    pub(super) fn practice(
        rule: &str,
        report: &GitHubReport,
        statement: &str,
        time: DateTime<Utc>,
    ) -> Self {
        // Prefer an inline comment's original anchor, which survives line
        // shifts. Multiple distinct anchors in the same PR remain distinct.
        let site = report.location();
        let line = site.and_then(|site| site.original_line.or(site.line));
        let path = site.map(|site| site.path.as_str());
        let side = site.and_then(|site| site.side);
        let statement_at_site = line.is_none().then_some(statement);
        let digest = |encoded: Vec<u8>| format!("{}:{:032x}", report.number(), xxh3_128(&encoded));
        let legacy = digest(
            serde_json::to_vec(&(path, line, statement_at_site))
                .expect("practice identity is serializable"),
        );
        let key = if let Some(side) = side {
            digest(
                serde_json::to_vec(&(path, line, statement_at_site, side))
                    .expect("practice identity is serializable"),
            )
        } else {
            legacy.clone()
        };
        Self {
            kind: "practice",
            rule: rule.to_owned(),
            key,
            statement_alias: site.map(|_| {
                digest(
                    serde_json::to_vec(&(None::<&str>, None::<u64>, Some(statement)))
                        .expect("practice identity is serializable"),
                )
            }),
            legacy_key: side.map(|_| legacy),
            date: time.date_naive(),
        }
    }

    pub(super) fn regression(report: &GitHubReport, time: DateTime<Utc>) -> Self {
        Self::event("regression", report.id(), time)
    }

    pub(super) fn reopened(event: &ReopenEvent) -> Self {
        Self::event("reopening", event.id, event.time)
    }

    fn event(kind: &'static str, id: NonZeroU64, time: DateTime<Utc>) -> Self {
        Self {
            kind,
            rule: String::new(),
            key: id.to_string(),
            statement_alias: None,
            legacy_key: None,
            date: time.date_naive(),
        }
    }
}

#[derive(Debug, Default)]
pub struct Month {
    pub month: String,
    pub collections: usize,
    pub partial_reviews: usize,
    pub partial_histories: usize,
    pub practices: Vec<(String, usize)>,
    pub regressions: usize,
    pub reopenings: usize,
    pub awaiting_clarification: Option<usize>,
}

pub struct CachedDashboard {
    pub repository_id: NonZeroU64,
    pub snapshot: Dashboard,
    pub months: Vec<Month>,
}

#[derive(Deserialize, Serialize)]
struct Snapshot {
    since: i64,
    collected_at: i64,
    reviews: SampleCoverage,
    histories: SampleCoverage,
    panels: [SavedPanel; 4],
    #[serde(default)]
    practice_revision: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct SavedPanel {
    title_count: String,
    series: Vec<(String, usize)>,
}

impl Snapshot {
    fn from_dashboard(dashboard: &Dashboard) -> Self {
        Self {
            since: dashboard.since.timestamp_millis(),
            collected_at: dashboard.updated.timestamp_millis(),
            reviews: dashboard.reviews.clone(),
            histories: dashboard.histories.clone(),
            practice_revision: dashboard.practice_catalog.revision().map(str::to_owned),
            panels: std::array::from_fn(|index| {
                let panel = &dashboard.panels[index];
                let series = if index == Metric::Regressions as usize {
                    vec![(
                        "Reports".into(),
                        panel.series.iter().map(|(_, count)| count).sum(),
                    )]
                } else {
                    panel.series.clone()
                };
                SavedPanel {
                    title_count: panel.title_count.clone(),
                    series,
                }
            }),
        }
    }

    fn into_dashboard(
        self,
        repository: Repository,
        mut catalog: PracticeCatalog,
    ) -> Result<Dashboard, HistoryError> {
        let date = |milliseconds| {
            DateTime::from_timestamp_millis(milliseconds)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid snapshot date"))
        };
        let mut panels = self.panels.map(|panel| Panel {
            title_count: panel.title_count,
            series: panel.series,
            rows: Vec::new(),
        });
        if catalog.revision().is_none() || self.practice_revision.as_deref() != catalog.revision() {
            panels[Metric::Practices as usize] = Panel::unmeasured();
            catalog = catalog.awaiting_measurement();
        }
        Ok(Dashboard {
            repository,
            since: date(self.since)?,
            updated: date(self.collected_at)?,
            reviews: self.reviews,
            histories: self.histories,
            panels,
            observations: Vec::new(),
            inbox: None,
            practice_catalog: catalog,
        })
    }
}

#[derive(diesel::QueryableByName)]
struct SchemaVersion {
    #[diesel(sql_type = Integer)]
    user_version: i32,
}

#[derive(diesel::QueryableByName)]
struct StoredSnapshot {
    #[diesel(sql_type = Text)]
    repository_id: String,
    #[diesel(sql_type = Text)]
    payload: String,
}

#[derive(diesel::QueryableByName)]
struct CollectionMonth {
    #[diesel(sql_type = Text)]
    month: String,
    #[diesel(sql_type = BigInt)]
    collections: i64,
    #[diesel(sql_type = BigInt)]
    partial_reviews: i64,
    #[diesel(sql_type = BigInt)]
    partial_histories: i64,
    #[diesel(sql_type = BigInt)]
    awaiting_clarification: i64,
}

#[derive(diesel::QueryableByName)]
struct ObservationCount {
    #[diesel(sql_type = Text)]
    month: String,
    #[diesel(sql_type = Text)]
    kind: String,
    #[diesel(sql_type = Text)]
    rule: String,
    #[diesel(sql_type = BigInt)]
    count: i64,
}

pub struct HistoryStore {
    path: PathBuf,
}

impl HistoryStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("issues").join("github.sqlite3"),
        }
    }

    /// Read a public measurement before network access. Private history is
    /// returned by record after the caller has obtained a fresh measurement.
    pub fn cached_public(
        &self,
        repository: &Repository,
        catalog: &PracticeCatalog,
    ) -> Result<Option<CachedDashboard>, HistoryError> {
        if !self.path.try_exists()? {
            return Ok(None);
        }
        self.connect()?.transaction(|connection| {
            use diesel::OptionalExtension;
            let saved = sql_query(
                "SELECT snapshots.repository_id, snapshots.payload
                 FROM aliases JOIN snapshots USING (repository_id)
                 WHERE aliases.slug = ? AND snapshots.private = 0",
            )
            .bind::<Text, _>(slug(repository))
            .get_result::<StoredSnapshot>(connection)
            .optional()?;
            let Some(saved) = saved else {
                return Ok(None);
            };
            let snapshot = serde_json::from_str::<Snapshot>(&saved.payload)?
                .into_dashboard(repository.clone(), catalog.clone())?;
            Ok(Some(CachedDashboard {
                repository_id: saved.repository_id.parse().map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "invalid repository ID")
                })?,
                snapshot,
                months: months(connection, &saved.repository_id, false, catalog)?,
            }))
        })
    }

    /// Commit the coverage, unique observations, and latest chart together.
    /// An older refresh that finishes late cannot replace a newer chart.
    pub fn record(
        &self,
        repository_id: NonZeroU64,
        private: bool,
        dashboard: &Dashboard,
    ) -> Result<Vec<Month>, HistoryError> {
        let repository_id = repository_id.to_string();
        let snapshot = Snapshot::from_dashboard(dashboard);
        let payload = serde_json::to_string(&snapshot)?;
        let date = dashboard.updated.format("%Y-%m").to_string();
        self.connect()?.immediate_transaction(|connection| {
            sql_query(
                "INSERT INTO aliases (slug, repository_id, observed_at) VALUES (?, ?, ?)
                 ON CONFLICT (slug) DO UPDATE SET repository_id = excluded.repository_id,
                    observed_at = excluded.observed_at
                 WHERE excluded.observed_at > aliases.observed_at",
            )
            .bind::<Text, _>(slug(&dashboard.repository))
            .bind::<Text, _>(&repository_id)
            .bind::<BigInt, _>(snapshot.collected_at)
            .execute(connection)?;

            sql_query(
                "INSERT INTO snapshots (repository_id, captured_at, private, payload)
                 VALUES (?, ?, ?, ?)
                 ON CONFLICT (repository_id) DO UPDATE SET captured_at = excluded.captured_at,
                    private = excluded.private, payload = excluded.payload
                 WHERE excluded.captured_at > snapshots.captured_at",
            )
            .bind::<Text, _>(&repository_id)
            .bind::<BigInt, _>(snapshot.collected_at)
            .bind::<Integer, _>(i32::from(private))
            .bind::<Text, _>(&payload)
            .execute(connection)?;

            let reviews = &dashboard.reviews;
            let histories = &dashboard.histories;
            let inserted = sql_query(
                "INSERT INTO collections
                  (repository_id, captured_at, private, month, reviews_checked, reviews_total,
                   histories_checked, histories_total, review_error, history_error, clarify)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
            )
            .bind::<Text, _>(&repository_id)
            .bind::<BigInt, _>(snapshot.collected_at)
            .bind::<Integer, _>(i32::from(private))
            .bind::<Text, _>(date)
            .bind::<BigInt, _>(reviews.checked as i64)
            .bind::<BigInt, _>(reviews.candidates as i64)
            .bind::<BigInt, _>(histories.checked as i64)
            .bind::<BigInt, _>(histories.candidates as i64)
            .bind::<Integer, _>(i32::from(reviews.error.is_some()))
            .bind::<Integer, _>(i32::from(histories.error.is_some()))
            .bind::<BigInt, _>(dashboard.panels[Metric::Clarify as usize].rows.len() as i64)
            .execute(connection)?;

            for observation in dashboard.observations.iter().filter(|_| inserted != 0) {
                record_observation(connection, &repository_id, private, observation)?;
            }
            months(
                connection,
                &repository_id,
                private,
                &dashboard.practice_catalog,
            )
        })
    }

    /// Read history after the remote repository and issue access are known.
    pub fn measured_history(
        &self,
        repository_id: NonZeroU64,
        private: bool,
        catalog: &PracticeCatalog,
    ) -> Result<Vec<Month>, HistoryError> {
        self.connect()?.transaction(|connection| {
            months(connection, &repository_id.to_string(), private, catalog)
        })
    }

    fn connect(&self) -> Result<SqliteConnection, HistoryError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new();
        file.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            file.mode(0o600);
        }
        file.open(&self.path)?;
        let path = self.path.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid path for SQLite")
        })?;
        let mut connection = SqliteConnection::establish(path)?;
        connection.batch_execute("PRAGMA busy_timeout = 3000;")?;
        if schema_version(&mut connection)? != SCHEMA_VERSION {
            connection.immediate_transaction(|connection| {
                // Another process may have migrated the database while this
                // connection waited for the write lock.
                match schema_version(connection)? {
                    0 => connection.batch_execute(SCHEMA)?,
                    1 | 2 => connection
                        .batch_execute("ALTER TABLE observations DROP COLUMN source_id")?,
                    SCHEMA_VERSION => return Ok(()),
                    version => return Err(HistoryError::UnsupportedSchema(version)),
                }
                connection.batch_execute(PRACTICE_ALIASES)?;
                connection.batch_execute(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
                Ok(())
            })?;
        }
        Ok(connection)
    }
}

fn schema_version(connection: &mut SqliteConnection) -> Result<i32, HistoryError> {
    Ok(sql_query("PRAGMA user_version")
        .get_result::<SchemaVersion>(connection)?
        .user_version)
}

fn record_observation(
    connection: &mut SqliteConnection,
    repository_id: &str,
    private: bool,
    observation: &Observation,
) -> Result<(), HistoryError> {
    use diesel::OptionalExtension;

    #[derive(diesel::QueryableByName)]
    struct StoredDate {
        #[diesel(sql_type = Text)]
        date: String,
    }

    let private = i32::from(private);
    let delete_practice = |connection: &mut SqliteConnection, key: &str| {
        sql_query(
            "DELETE FROM observations WHERE repository_id = ? AND private = ?
            AND kind = 'practice' AND rule = ? AND occurrence = ? RETURNING date",
        )
        .bind::<Text, _>(repository_id)
        .bind::<Integer, _>(private)
        .bind::<Text, _>(observation.rule.as_str())
        .bind::<Text, _>(key)
        .get_result::<StoredDate>(connection)
        .optional()
    };
    let mut date = observation.date.to_string();
    if let Some(statement) = &observation.statement_alias {
        sql_query(
            "INSERT INTO practice_aliases (repository_id, private, rule, statement, anchor)
            VALUES (?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
        )
        .bind::<Text, _>(repository_id)
        .bind::<Integer, _>(private)
        .bind::<Text, _>(observation.rule.as_str())
        .bind::<Text, _>(statement)
        .bind::<Text, _>(&observation.key)
        .execute(connection)?;
        // If the summary was seen first, move its first date to this anchor.
        if let Some(previous) = delete_practice(connection, statement)? {
            date = date.min(previous.date);
        }
    } else if observation.kind == "practice" {
        // An older summary can arrive after another collection records its anchor.
        // Preserve the earliest observed date regardless of completion order.
        let updated = sql_query(
            "UPDATE observations SET date = MIN(date, ?) WHERE repository_id = ?
             AND private = ? AND kind = 'practice' AND rule = ?
             AND occurrence = (SELECT anchor FROM practice_aliases WHERE repository_id = ?
                 AND private = ? AND rule = ? AND statement = ?)",
        )
        .bind::<Text, _>(&date)
        .bind::<Text, _>(repository_id)
        .bind::<Integer, _>(private)
        .bind::<Text, _>(observation.rule.as_str())
        .bind::<Text, _>(repository_id)
        .bind::<Integer, _>(private)
        .bind::<Text, _>(observation.rule.as_str())
        .bind::<Text, _>(&observation.key)
        .execute(connection)?;
        if updated > 0 {
            return Ok(());
        }
    }
    if let Some(legacy) = &observation.legacy_key
        && let Some(previous) = delete_practice(connection, legacy)?
    {
        date = date.min(previous.date);
        sql_query(
            "UPDATE practice_aliases SET anchor = ? WHERE repository_id = ?
            AND private = ? AND rule = ? AND anchor = ?",
        )
        .bind::<Text, _>(&observation.key)
        .bind::<Text, _>(repository_id)
        .bind::<Integer, _>(private)
        .bind::<Text, _>(observation.rule.as_str())
        .bind::<Text, _>(legacy)
        .execute(connection)?;
    }
    sql_query(
        "INSERT INTO observations (repository_id, private, kind, rule, occurrence, date)
         VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT (repository_id, private, kind, rule, occurrence)
         DO UPDATE SET date = excluded.date WHERE excluded.date < observations.date",
    )
    .bind::<Text, _>(repository_id)
    .bind::<Integer, _>(private)
    .bind::<Text, _>(observation.kind)
    .bind::<Text, _>(observation.rule.as_str())
    .bind::<Text, _>(&observation.key)
    .bind::<Text, _>(&date)
    .execute(connection)?;
    Ok(())
}

fn slug(repository: &Repository) -> String {
    format!("{}/{}", repository.owner(), repository.name()).to_ascii_lowercase()
}

fn months(
    connection: &mut SqliteConnection,
    repository_id: &str,
    include_private: bool,
    catalog: &PracticeCatalog,
) -> Result<Vec<Month>, HistoryError> {
    let collections = sql_query(
        "WITH monthly AS (
            SELECT month, COUNT(*) AS collections,
                SUM(reviews_checked < reviews_total OR review_error != 0) AS partial_reviews,
                SUM(histories_checked < histories_total OR history_error != 0) AS partial_histories,
                MAX(captured_at) AS latest
            FROM collections WHERE repository_id = ? AND (private = 0 OR ? = 1) GROUP BY month
        )
        SELECT monthly.month, monthly.collections, monthly.partial_reviews,
            monthly.partial_histories, collections.clarify AS awaiting_clarification
        FROM monthly JOIN collections ON collections.captured_at = monthly.latest
            AND collections.repository_id = ?",
    )
    .bind::<Text, _>(repository_id)
    .bind::<Integer, _>(i32::from(include_private))
    .bind::<Text, _>(repository_id)
    .load::<CollectionMonth>(connection)?;
    let mut result: BTreeMap<_, _> = collections
        .into_iter()
        .map(|row| {
            (
                row.month.clone(),
                Month {
                    month: row.month,
                    collections: row.collections as usize,
                    partial_reviews: row.partial_reviews as usize,
                    partial_histories: row.partial_histories as usize,
                    awaiting_clarification: Some(row.awaiting_clarification as usize),
                    ..Month::default()
                },
            )
        })
        .collect();
    let observations = sql_query(
        "WITH visible AS (
             SELECT min(date) AS date, kind, rule FROM observations
             WHERE repository_id = ? AND (private = 0 OR ? = 1) GROUP BY kind, rule, occurrence
         )
         SELECT substr(date, 1, 7) AS month, kind, rule, COUNT(*) AS count
         FROM visible GROUP BY month, kind, rule
         ORDER BY count DESC, rule",
    )
    .bind::<Text, _>(repository_id)
    .bind::<Integer, _>(i32::from(include_private))
    .load::<ObservationCount>(connection)?;
    for row in observations {
        let practice = if row.kind == "practice" {
            let Some(title) = catalog.title_for(&row.rule) else {
                continue;
            };
            Some(title)
        } else {
            None
        };
        let month = result.entry(row.month.clone()).or_insert_with(|| Month {
            month: row.month,
            ..Month::default()
        });
        let count = row.count as usize;
        match row.kind.as_str() {
            "practice" => {
                if let Some(title) = practice {
                    month.practices.push((title.to_owned(), count));
                }
            }
            "regression" => month.regressions = count,
            "reopening" => month.reopenings = count,
            _ => {}
        }
    }
    let parse_month =
        |month: &String| NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d").ok();
    if let Some((mut first, last)) = result
        .first_key_value()
        .and_then(|(first, _)| parse_month(first))
        .zip(
            result
                .last_key_value()
                .and_then(|(last, _)| parse_month(last)),
        )
    {
        while first < last {
            let month = first.format("%Y-%m").to_string();
            result.entry(month.clone()).or_insert_with(|| Month {
                month,
                ..Month::default()
            });
            first = first
                .checked_add_months(Months::new(1))
                .expect("before last saved month");
        }
    }
    Ok(result.into_values().rev().collect())
}

#[cfg(test)]
mod tests;
