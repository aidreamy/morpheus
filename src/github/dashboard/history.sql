CREATE TABLE IF NOT EXISTS aliases (
    slug TEXT PRIMARY KEY NOT NULL,
    repository_id TEXT NOT NULL,
    observed_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS snapshots (
    repository_id TEXT PRIMARY KEY NOT NULL,
    captured_at INTEGER NOT NULL,
    private INTEGER NOT NULL,
    payload TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS collections (
    repository_id TEXT NOT NULL,
    captured_at INTEGER NOT NULL,
    private INTEGER NOT NULL,
    month TEXT NOT NULL,
    reviews_checked INTEGER NOT NULL,
    reviews_total INTEGER NOT NULL,
    histories_checked INTEGER NOT NULL,
    histories_total INTEGER NOT NULL,
    review_error INTEGER NOT NULL,
    history_error INTEGER NOT NULL,
    clarify INTEGER NOT NULL,
    PRIMARY KEY (repository_id, captured_at)
);

CREATE INDEX IF NOT EXISTS collections_by_month ON collections (repository_id, month);

CREATE TABLE IF NOT EXISTS observations (
    repository_id TEXT NOT NULL,
    private INTEGER NOT NULL,
    kind TEXT NOT NULL,
    rule TEXT NOT NULL,
    occurrence TEXT NOT NULL,
    source_id TEXT NOT NULL,
    date TEXT NOT NULL,
    PRIMARY KEY (repository_id, private, kind, rule, occurrence)
);

PRAGMA user_version = 1;
