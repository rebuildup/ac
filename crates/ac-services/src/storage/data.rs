//! Persistent state: SQLite metadata plus regular files as the source of
//! truth for editable content (C-11, ADR-0003).
//!
//! Concurrency discipline follows `docs/spikes/platform/10-daemon-architecture-comparison.md`:
//! WAL journal mode, `BEGIN IMMEDIATE` for write transactions, and bounded
//! retry on `SQLITE_BUSY`. This module owns the connection, the migration
//! mechanism, and the schema itself; [`crate::repos`] and
//! [`crate::events`] build the typed layer on top.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, ErrorCode, Transaction, TransactionBehavior};
use thiserror::Error;

/// How long SQLite waits for a contended lock before reporting `SQLITE_BUSY`.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Extra app-level retries on top of `busy_timeout`, covering transient
/// `SQLITE_BUSY` / `SQLITE_BUSY_SNAPSHOT` outcomes the handler does not
/// absorb.
const WRITE_RETRIES: u32 = 3;
const WRITE_RETRY_DELAY: Duration = Duration::from_millis(10);

/// Ordered schema migrations, applied via `PRAGMA user_version`.
///
/// Each entry is one schema version; append new versions at the end and
/// never edit an applied entry. Version 1 (issue #18) creates the metadata
/// schema: sessions, submission intents/results, jobs, heuristic
/// experiment/trial pointers, cache metadata, file references, and the
/// append-only event log. Large artifacts never live in the database —
/// tables store paths, sizes, and SHA-256 fingerprints only (C-11,
/// ADR-0005).
const MIGRATIONS: &[&str] = &[
    SCHEMA_V1, SCHEMA_V2, SCHEMA_V3, SCHEMA_V4, SCHEMA_V5, SCHEMA_V6, SCHEMA_V7, SCHEMA_V8,
    SCHEMA_V9,
];

/// Schema version 1. Timestamps are integer milliseconds since the Unix
/// epoch; JSON columns hold `serde_json` text.
const SCHEMA_V1: &str = "
CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('algorithm', 'heuristic')),
    contest TEXT,
    division TEXT,
    status TEXT NOT NULL,
    practice INTEGER NOT NULL DEFAULT 0,
    workspace_root TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_sessions_status ON sessions(status);

CREATE TABLE submissions (
    id TEXT PRIMARY KEY,
    session_id TEXT REFERENCES sessions(id),
    contest TEXT,
    problem TEXT,
    account TEXT,
    division TEXT,
    language TEXT NOT NULL,
    solution_ref TEXT,
    source_path TEXT,
    source_sha256 TEXT NOT NULL,
    byte_length INTEGER NOT NULL,
    state TEXT NOT NULL,
    verdict TEXT,
    official_id TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_submissions_session ON submissions(session_id);
CREATE INDEX idx_submissions_state ON submissions(state);

CREATE TABLE jobs (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    session_id TEXT REFERENCES sessions(id),
    status TEXT NOT NULL,
    progress REAL,
    cancel_requested INTEGER NOT NULL DEFAULT 0,
    detail TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    finished_at INTEGER
);
CREATE INDEX idx_jobs_status ON jobs(status);

CREATE TABLE experiments (
    id TEXT PRIMARY KEY,
    session_id TEXT REFERENCES sessions(id),
    problem TEXT NOT NULL,
    toolset TEXT NOT NULL,
    seed_set TEXT NOT NULL,
    candidates TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    finished_at INTEGER
);

CREATE TABLE trials (
    id TEXT PRIMARY KEY,
    experiment_id TEXT NOT NULL REFERENCES experiments(id),
    candidate TEXT NOT NULL,
    seed INTEGER NOT NULL,
    seed_line INTEGER,
    status TEXT NOT NULL,
    score INTEGER,
    failure TEXT,
    failure_detail TEXT,
    job_id TEXT REFERENCES jobs(id),
    duration_ms INTEGER,
    started_at INTEGER,
    finished_at INTEGER,
    UNIQUE (experiment_id, candidate, seed)
);
CREATE INDEX idx_trials_experiment ON trials(experiment_id);
CREATE INDEX idx_trials_status ON trials(status);

CREATE TABLE cache_entries (
    key TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    fetched_at INTEGER NOT NULL,
    content_hash TEXT,
    ttl_ms INTEGER,
    expires_at INTEGER,
    file_path TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_cache_expires ON cache_entries(expires_at);

CREATE TABLE file_refs (
    path TEXT PRIMARY KEY,
    sha256 TEXT NOT NULL,
    byte_length INTEGER NOT NULL,
    kind TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    type TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

/// Schema version 2 adds the submission-pipeline columns required by the
/// Issue #21 state machine: resolved language identity, attempt
/// bookkeeping, reconciliation confidence, and a partial unique index that
/// makes an accidental second in-flight submission of identical bytes
/// impossible at the storage layer as well as in the service check.
const SCHEMA_V2: &str = "
ALTER TABLE submissions ADD COLUMN language_id TEXT;
ALTER TABLE submissions ADD COLUMN language_name TEXT;
ALTER TABLE submissions ADD COLUMN attempted_at INTEGER;
ALTER TABLE submissions ADD COLUMN attempt_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE submissions ADD COLUMN last_error TEXT;
ALTER TABLE submissions ADD COLUMN match_confidence TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_submissions_inflight_source
    ON submissions(contest, problem, source_sha256)
    WHERE state IN (
        'intent', 'sending', 'accepted', 'judging',
        'unknown', 'reconciling', 'matched'
    );
";

/// Schema version 3 adds `toolsets`: lifecycle and provenance records for
/// acquired evaluation tool bundles (issue #29, H-01). The archive and
/// extracted tree stay in files; this row pins URL, SHA-256, fetch time,
/// build state, and structured failure reasons.
const SCHEMA_V3: &str = "
CREATE TABLE toolsets (
    id TEXT PRIMARY KEY,
    contest TEXT NOT NULL,
    problem TEXT NOT NULL,
    protocol TEXT NOT NULL,
    score_direction TEXT NOT NULL,
    score_kind TEXT NOT NULL,
    tools TEXT NOT NULL,
    source_url TEXT NOT NULL,
    archive_sha256 TEXT NOT NULL,
    seeds_version TEXT,
    toolchain TEXT,
    status TEXT NOT NULL,
    failure TEXT,
    failure_detail TEXT,
    install_root TEXT,
    config TEXT,
    fetched_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_toolsets_problem ON toolsets(contest, problem);
CREATE INDEX idx_toolsets_status ON toolsets(status);
";

/// Schema version 4 adds `sessions.detail`: the versioned JSON payload of
/// the full session aggregate owned by `ac-session` (issue #23). The
/// scalar columns stay as a queryable projection; `detail` is the
/// authoritative record, following the `jobs.detail` precedent. Rows
/// written without `detail` are projections owned by other layers.
const SCHEMA_V4: &str = "
ALTER TABLE sessions ADD COLUMN detail TEXT;
";

/// Schema version 5 (issue #30, H-02/H-03) does two things:
///
/// - `seed_sets`: persisted seed collections. Entries stay JSON because the
///   line ↔ seed correspondence is domain data owned by `ac-heuristic`;
///   `kind` separates train/eval seed sets, `spec` keeps the generation
///   parameters (range/values/file) for reproducibility.
/// - `trials.seed` becomes TEXT: seed values are arbitrary `u64` (spike
///   #11 §8.4) and INTEGER affinity cannot hold values above `i64::MAX`.
///   The table is rebuilt to change the column type; the decimal text form
///   keeps `UNIQUE (experiment_id, candidate, seed)` exact.
const SCHEMA_V5: &str = "
CREATE TABLE seed_sets (
    id TEXT PRIMARY KEY,
    toolset TEXT NOT NULL,
    kind TEXT NOT NULL,
    entries TEXT NOT NULL,
    origin TEXT,
    spec TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_seed_sets_toolset ON seed_sets(toolset, kind);

CREATE TABLE trials_v4 (
    id TEXT PRIMARY KEY,
    experiment_id TEXT NOT NULL REFERENCES experiments(id),
    candidate TEXT NOT NULL,
    seed TEXT NOT NULL,
    seed_line INTEGER,
    status TEXT NOT NULL,
    score INTEGER,
    failure TEXT,
    failure_detail TEXT,
    job_id TEXT REFERENCES jobs(id),
    duration_ms INTEGER,
    started_at INTEGER,
    finished_at INTEGER,
    UNIQUE (experiment_id, candidate, seed)
);
INSERT INTO trials_v4
    (id, experiment_id, candidate, seed, seed_line, status, score, failure,
     failure_detail, job_id, duration_ms, started_at, finished_at)
SELECT id, experiment_id, candidate, CAST(seed AS TEXT), seed_line, status,
       score, failure, failure_detail, job_id, duration_ms, started_at,
       finished_at
FROM trials;
DROP TABLE trials;
ALTER TABLE trials_v4 RENAME TO trials;
CREATE INDEX idx_trials_experiment ON trials(experiment_id);
CREATE INDEX idx_trials_status ON trials(status);
";

/// Schema version 6 (issue #31, H-04) adds `detail` JSON columns to
/// `experiments` and `trials`, following the `jobs.detail` /
/// `sessions.detail` precedent: the scalar columns stay a queryable
/// projection while `detail` carries the versioned payload owned by
/// `ac-heuristic` — the experiment reproducibility manifest (toolset
/// pin, seed-set pins, candidate source/build pins, environment, policy)
/// and per-trial artifact/gap metadata. Rows written without `detail`
/// are projections owned by other layers.
const SCHEMA_V6: &str = "
ALTER TABLE experiments ADD COLUMN detail TEXT;
ALTER TABLE trials ADD COLUMN detail TEXT;
";

/// Schema version 7 (issue #32, H-05/H-08) adds the candidate-selection
/// and submission-association columns:
///
/// - `experiments.promoted_candidate`: the pinned/promoted candidate id
///   whose source snapshot is the submit source. `NULL` means nothing is
///   promoted; re-promoting an earlier candidate is the supported way to
///   switch back (history stays in the `events` log).
/// - `submissions.experiment_id` / `submissions.candidate`: the
///   experiment and candidate a heuristic submission was built from, so
///   official results can be traced back to the evaluated candidate.
///   Local scores stay in `trials`; official verdicts stay on
///   `submissions` — the two are never merged (ADR-0005).
const SCHEMA_V7: &str = "
ALTER TABLE experiments ADD COLUMN promoted_candidate TEXT;
ALTER TABLE submissions ADD COLUMN experiment_id TEXT;
ALTER TABLE submissions ADD COLUMN candidate TEXT;
CREATE INDEX idx_submissions_experiment ON submissions(experiment_id);
";

/// Schema version 8 narrows the in-flight uniqueness slot for `intent`
/// records (issue #494): an intent that came back from a proven
/// non-accepting outcome carries `last_error`, and the official site
/// never acknowledged it — it must not block resubmitting identical
/// bytes. Only fresh intents (`last_error IS NULL`, i.e. created but
/// not yet resolved) keep occupying the slot, preserving the
/// concurrent-create double-submit guard.
const SCHEMA_V8: &str = "
DROP INDEX idx_submissions_inflight_source;
CREATE UNIQUE INDEX idx_submissions_inflight_source
    ON submissions(contest, problem, source_sha256)
    WHERE state IN (
        'sending', 'accepted', 'judging',
        'unknown', 'reconciling', 'matched'
    )
    OR (state = 'intent' AND last_error IS NULL);
";

/// Schema version 9 adds `submissions.unit_id` (issue #501): the stable
/// local work-unit identifier the submission intent belongs to. The
/// column is provenance — official identity stays in `contest`/`problem`
/// resolved from the unit's optional `OfficialAttachment`.
const SCHEMA_V9: &str = "
ALTER TABLE submissions ADD COLUMN unit_id TEXT;
CREATE INDEX idx_submissions_unit ON submissions(unit_id);
";

/// Errors surfaced by the data layer.
#[derive(Debug, Error)]
pub enum Error {
    /// Underlying SQLite failure.
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// Underlying I/O failure (e.g. creating the database file).
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// A migration statement failed; the schema version was not advanced.
    #[error("migration to schema version {target} failed")]
    Migration {
        /// Schema version that failed to apply.
        target: u32,
        /// Source SQLite error.
        #[source]
        source: rusqlite::Error,
    },
}

/// Handle to the local SQLite database.
///
/// All writes must go through [`Database::immediate_transaction`] so the
/// `BEGIN IMMEDIATE` + busy-retry discipline stays in one place.
pub struct Database {
    conn: Connection,
}

impl Database {
    /// Opens (or creates) the database at `path` and applies connection
    /// pragmas. Does not run migrations; call [`Database::migrate`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] or [`Error::Io`] when the file cannot be
    /// opened or a pragma cannot be applied.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let conn = Connection::open(path)?;
        Self::configure(conn)
    }

    /// Opens an in-memory database. `journal_mode=WAL` is a no-op there.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the connection cannot be configured.
    pub fn open_in_memory() -> Result<Self, Error> {
        Self::configure(Connection::open_in_memory()?)
    }

    fn configure(conn: Connection) -> Result<Self, Error> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // WAL + NORMAL: commits skip the per-transaction fsync but stay
        // durable across process/daemon crashes (WAL replay on open);
        // only an OS crash or power loss can drop the newest commits.
        // Job/session metadata is re-derivable, and the per-commit
        // fsync was a measurable latency floor on the test-management
        // path (#409).
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        Ok(Self { conn })
    }

    /// Applies pending schema migrations and returns the resulting
    /// `user_version`.
    ///
    /// Each migration runs in its own transaction together with the
    /// `user_version` bump, so a crash mid-migration never leaves a
    /// half-applied version marker.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Migration`] when a migration statement fails, or
    /// [`Error::Sqlite`] when the version cannot be read.
    pub fn migrate(&mut self) -> Result<u32, Error> {
        apply_migrations(&mut self.conn, MIGRATIONS)
    }

    /// Begins a write transaction with `BEGIN IMMEDIATE`, retrying briefly
    /// on `SQLITE_BUSY`-class errors per the spike #10 discipline.
    ///
    /// Uses [`Transaction::new_unchecked`] because the retry loop cannot
    /// return a `&mut`-borrowed transaction (NLL limitation); nesting is
    /// still impossible in practice since [`Database::conn`] only exposes a
    /// shared reference and SQLite rejects nested `BEGIN` anyway.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the transaction cannot be started
    /// after [`WRITE_RETRIES`] attempts.
    pub fn immediate_transaction(&self) -> Result<Transaction<'_>, Error> {
        let mut attempt = 0;
        loop {
            match Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate) {
                Ok(tx) => return Ok(tx),
                Err(err) if is_busy(&err) && attempt < WRITE_RETRIES => {
                    attempt += 1;
                    std::thread::sleep(WRITE_RETRY_DELAY);
                }
                Err(err) => return Err(err.into()),
            }
        }
    }

    /// Read-only access for queries that do not need the write discipline.
    ///
    /// Prefer [`Database::immediate_transaction`] for anything that writes;
    /// reads through the returned connection must not begin their own
    /// transactions that could observe torn state.
    #[must_use]
    pub fn conn(&self) -> &Connection {
        &self.conn
    }
}

/// Current time as integer milliseconds since the Unix epoch, the unit
/// used by every timestamp column in schema v1.
#[must_use]
pub(crate) fn now_unix_millis() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    i64::try_from(millis).unwrap_or(i64::MAX)
}

fn is_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(code, _)
            if matches!(
                code.code,
                ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked
            )
    )
}

fn apply_migrations(conn: &mut Connection, migrations: &[&str]) -> Result<u32, Error> {
    let mut version: u32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    for sql in migrations.iter().skip(version as usize) {
        version += 1;
        let target = version;
        let result = (|| -> Result<(), rusqlite::Error> {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", target)?;
            tx.commit()
        })();
        result.map_err(|source| Error::Migration { target, source })?;
    }
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_in_memory_sets_wal_and_foreign_keys() {
        let db = Database::open_in_memory().expect("open in-memory db");
        let journal: String = db
            .conn()
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("read journal_mode");
        // In-memory databases report "memory"; the pragma was still applied.
        assert!(journal == "memory" || journal.eq_ignore_ascii_case("wal"));
        let fk: i64 = db
            .conn()
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .expect("read foreign_keys");
        assert_eq!(fk, 1);
    }

    #[test]
    fn migrate_applies_schema_v1_and_is_idempotent() {
        let mut db = Database::open_in_memory().expect("open in-memory db");
        assert_eq!(db.migrate().expect("migrate"), 9);
        assert_eq!(db.migrate().expect("migrate again"), 9);
    }

    #[test]
    fn migrations_apply_in_order_and_are_idempotent() {
        let migrations = [
            "CREATE TABLE first (id INTEGER PRIMARY KEY);",
            "CREATE TABLE second (id INTEGER PRIMARY KEY);",
        ];
        let mut conn = Connection::open_in_memory().expect("conn");
        conn.busy_timeout(BUSY_TIMEOUT).expect("busy_timeout");

        assert_eq!(
            apply_migrations(&mut conn, &migrations).expect("first run"),
            2
        );
        assert_eq!(
            apply_migrations(&mut conn, &migrations).expect("second run"),
            2
        );

        let version: u32 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("user_version");
        assert_eq!(version, 2);
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('first', 'second')",
                [],
                |row| row.get(0),
            )
            .expect("count tables");
        assert_eq!(count, 2);
    }

    #[test]
    fn failed_migration_does_not_advance_version() {
        let migrations = [
            "CREATE TABLE ok (id INTEGER PRIMARY KEY);",
            "THIS IS NOT SQL;",
        ];
        let mut conn = Connection::open_in_memory().expect("conn");
        conn.busy_timeout(BUSY_TIMEOUT).expect("busy_timeout");

        let err = apply_migrations(&mut conn, &migrations).expect_err("must fail");
        assert!(matches!(err, Error::Migration { target: 2, .. }));
        let version: u32 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("user_version");
        assert_eq!(version, 1, "first migration must stay applied");
    }

    #[test]
    fn immediate_transaction_commits_and_rolls_back() {
        let db = Database::open_in_memory().expect("open in-memory db");
        {
            let tx = db.immediate_transaction().expect("begin immediate");
            tx.execute("CREATE TABLE t (v INTEGER)", [])
                .expect("create table");
            tx.execute("INSERT INTO t VALUES (1)", []).expect("insert");
            tx.commit().expect("commit");
        }
        {
            let tx = db.immediate_transaction().expect("begin immediate");
            tx.execute("INSERT INTO t VALUES (2)", []).expect("insert");
            tx.rollback().expect("rollback");
        }
        let count: i64 = db
            .conn()
            .query_row("SELECT COUNT(*) FROM t", [], |row| row.get(0))
            .expect("count");
        assert_eq!(count, 1);
    }

    #[test]
    fn open_creates_file_database() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.db");
        let mut db = Database::open(&path).expect("open file db");
        assert_eq!(db.migrate().expect("migrate"), 9);
        let journal: String = db
            .conn()
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("journal_mode");
        assert_eq!(journal.to_ascii_lowercase(), "wal");
        assert!(path.exists());
    }
}
