//! Persistence seam for job records.
//!
//! Issue #18 owns the concrete SQLite schema and migrations. The job manager
//! depends only on this trait so the schema can satisfy it without the jobs
//! module owning tables. [`MemoryJobStore`] is the in-memory implementation
//! used by tests and by callers that do not need restart durability yet.

use std::collections::HashMap;
use std::error::Error;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::JobId;
use super::spec::JobSpec;
use super::status::{JobExit, JobProgress, JobRecord, JobResourceUsage, JobState};
use crate::data::Database;

/// Result type used by [`JobStore`] implementations.
pub type StoreResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

/// Durable storage contract for [`JobRecord`]s.
///
/// Implementations must persist enough state for [`crate::jobs::JobManager::recover`]
/// to re-adopt running jobs (pid + process start time) or mark them `lost`.
/// The record's `spec` may contain caller metadata; stores should treat it as
/// opaque and must not log secret material (ADR-0005).
pub trait JobStore: Send {
    /// Inserts or replaces the record for `record.id`.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be persisted.
    fn upsert(&mut self, record: &JobRecord) -> StoreResult<()>;

    /// Returns the record for `id`, if present.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read.
    fn get(&mut self, id: &JobId) -> StoreResult<Option<JobRecord>>;

    /// Returns all records known to the store.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read.
    fn list(&mut self) -> StoreResult<Vec<JobRecord>>;

    /// Returns records that are not in a terminal state.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read.
    fn unfinished(&mut self) -> StoreResult<Vec<JobRecord>> {
        let mut records = self.list()?;
        records.retain(|record| !record.state.is_terminal());
        Ok(records)
    }
}

/// In-memory [`JobStore`] for tests and non-durable callers.
#[derive(Debug, Default)]
pub struct MemoryJobStore {
    records: HashMap<JobId, JobRecord>,
}

impl MemoryJobStore {
    /// Creates an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl JobStore for MemoryJobStore {
    fn upsert(&mut self, record: &JobRecord) -> StoreResult<()> {
        self.records.insert(record.id.clone(), record.clone());
        Ok(())
    }

    fn get(&mut self, id: &JobId) -> StoreResult<Option<JobRecord>> {
        Ok(self.records.get(id).cloned())
    }

    fn list(&mut self) -> StoreResult<Vec<JobRecord>> {
        let mut records: Vec<JobRecord> = self.records.values().cloned().collect();
        records.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(records)
    }
}

// ---------------------------------------------------------------------------
// SQLite-backed store on the schema-v1 `jobs` table (issue #18)
// ---------------------------------------------------------------------------
//
// The `jobs` table owns user-facing metadata (kind, session, status,
// progress, cancel flag, timestamps); the execution fields the manager needs
// for re-adoption — spec, pid, process start time, log dir, exit, resources —
// ride in `detail` as a versioned JSON payload. Rows written by other layers
// lack the `v` marker and are ignored by this store.

const JOB_KIND: &str = "process";
const DETAIL_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct JobDetail {
    v: u32,
    spec: JobSpec,
    pid: Option<u32>,
    /// Process start time as unix milliseconds; pairs with `pid` to defeat
    /// PID reuse during re-adoption.
    process_start_time_ms: Option<i64>,
    log_dir: PathBuf,
    started_at_ms: Option<i64>,
    progress: JobProgress,
    exit: Option<JobExit>,
    resources: Option<JobResourceUsage>,
    error: Option<String>,
}

impl JobDetail {
    fn from_record(record: &JobRecord) -> Self {
        Self {
            v: DETAIL_VERSION,
            spec: record.spec.clone(),
            pid: record.pid,
            process_start_time_ms: record.process_start_time.map(system_time_to_ms),
            log_dir: record.log_dir.clone(),
            started_at_ms: record.started_at.map(system_time_to_ms),
            progress: record.progress.clone(),
            exit: record.exit,
            resources: record.resources,
            error: record.error.clone(),
        }
    }
}

/// [`JobStore`] implementation on the schema-v1 `jobs` table.
///
/// Owns a [`Database`] handle; construct with [`SqliteJobStore::new`] after
/// [`Database::migrate`]. Writes go through `BEGIN IMMEDIATE` transactions
/// per the spike #10 discipline.
pub struct SqliteJobStore {
    db: Database,
}

impl SqliteJobStore {
    /// Wraps an open, migrated [`Database`].
    #[must_use]
    pub fn new(db: Database) -> Self {
        Self { db }
    }
}

impl JobStore for SqliteJobStore {
    fn upsert(&mut self, record: &JobRecord) -> StoreResult<()> {
        let detail = serde_json::to_string(&JobDetail::from_record(record))?;
        let status = job_state_name(record.state);
        let progress = record.progress.percent.map(|percent| percent / 100.0);
        let created_ms = system_time_to_ms(record.created_at);
        let finished_ms = record.finished_at.map(system_time_to_ms);
        let updated_ms = finished_ms.unwrap_or_else(crate::data::now_unix_millis);
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "INSERT INTO jobs
             (id, kind, session_id, status, progress, cancel_requested, detail,
              created_at, updated_at, finished_at)
             VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                 status = excluded.status,
                 progress = excluded.progress,
                 cancel_requested = excluded.cancel_requested,
                 detail = excluded.detail,
                 updated_at = excluded.updated_at,
                 finished_at = excluded.finished_at",
            params![
                record.id.as_str(),
                JOB_KIND,
                status,
                progress,
                i64::from(record.cancel_requested),
                detail,
                created_ms,
                updated_ms,
                finished_ms,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn get(&mut self, id: &JobId) -> StoreResult<Option<JobRecord>> {
        let row = self
            .db
            .conn()
            .query_row(
                "SELECT id, status, progress, cancel_requested, detail,
                        created_at, updated_at, finished_at
                 FROM jobs WHERE id = ?1",
                [id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<f64>>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, Option<i64>>(7)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            id,
            status,
            progress,
            cancel_requested,
            detail,
            created_ms,
            _updated_ms,
            finished_ms,
        )) = row
        else {
            return Ok(None);
        };
        record_from_row(
            id,
            &status,
            progress,
            cancel_requested != 0,
            detail.as_deref(),
            created_ms,
            finished_ms,
        )
    }

    fn list(&mut self) -> StoreResult<Vec<JobRecord>> {
        let mut stmt = self.db.conn().prepare(
            "SELECT id, status, progress, cancel_requested, detail,
                    created_at, updated_at, finished_at
             FROM jobs ORDER BY created_at, id",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<f64>>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, Option<i64>>(7)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut records = Vec::new();
        for (
            id,
            status,
            progress,
            cancel_requested,
            detail,
            created_ms,
            _updated_ms,
            finished_ms,
        ) in rows
        {
            // Rows owned by other layers carry no execution payload; skip them.
            if let Some(record) = record_from_row(
                id,
                &status,
                progress,
                cancel_requested != 0,
                detail.as_deref(),
                created_ms,
                finished_ms,
            )? {
                records.push(record);
            }
        }
        Ok(records)
    }
}

fn record_from_row(
    id: String,
    status: &str,
    column_progress: Option<f64>,
    cancel_requested: bool,
    detail: Option<&str>,
    created_ms: i64,
    finished_ms: Option<i64>,
) -> StoreResult<Option<JobRecord>> {
    let Some(detail) = detail else {
        return Ok(None);
    };
    let detail: JobDetail = serde_json::from_str(detail)?;
    if detail.v != DETAIL_VERSION {
        return Ok(None);
    }
    let state = job_state_from_name(status).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("unknown job status {status:?}"),
        )
    })?;
    let mut progress = detail.progress;
    if progress.percent.is_none() {
        progress.percent = column_progress.map(|value| value * 100.0);
    }
    Ok(Some(JobRecord {
        id: JobId::new(id),
        spec: detail.spec,
        state,
        pid: detail.pid,
        process_start_time: detail.process_start_time_ms.map(ms_to_system_time),
        log_dir: detail.log_dir,
        created_at: ms_to_system_time(created_ms),
        started_at: detail.started_at_ms.map(ms_to_system_time),
        finished_at: finished_ms.map(ms_to_system_time),
        exit: detail.exit,
        resources: detail.resources,
        progress,
        cancel_requested,
        error: detail.error,
    }))
}

fn job_state_name(state: JobState) -> &'static str {
    match state {
        JobState::Queued => "queued",
        JobState::Running => "running",
        JobState::Succeeded => "succeeded",
        JobState::Failed => "failed",
        JobState::Cancelled => "cancelled",
        JobState::Lost => "lost",
    }
}

fn job_state_from_name(name: &str) -> Option<JobState> {
    match name {
        "queued" => Some(JobState::Queued),
        "running" => Some(JobState::Running),
        "succeeded" => Some(JobState::Succeeded),
        "failed" => Some(JobState::Failed),
        "cancelled" => Some(JobState::Cancelled),
        "lost" => Some(JobState::Lost),
        _ => None,
    }
}

fn system_time_to_ms(time: SystemTime) -> i64 {
    let millis = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    i64::try_from(millis).unwrap_or(i64::MAX)
}

fn ms_to_system_time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::JobState;
    use crate::jobs::spec::JobSpec;

    fn record(id: &str, state: JobState) -> JobRecord {
        let mut record = JobRecord::queued(
            JobId::new(id),
            JobSpec::new("true"),
            std::path::PathBuf::from("/tmp"),
        );
        record.state = state;
        record
    }

    #[test]
    fn memory_store_roundtrips_and_filters_unfinished() {
        let mut store = MemoryJobStore::new();
        store
            .upsert(&record("a", JobState::Queued))
            .expect("upsert");
        store
            .upsert(&record("b", JobState::Running))
            .expect("upsert");
        store
            .upsert(&record("c", JobState::Succeeded))
            .expect("upsert");

        assert_eq!(
            store.get(&JobId::new("b")).expect("get").unwrap().state,
            JobState::Running
        );
        let unfinished = store.unfinished().expect("unfinished");
        assert_eq!(unfinished.len(), 2);
        assert!(unfinished.iter().all(|r| !r.state.is_terminal()));
    }

    fn sqlite_store() -> SqliteJobStore {
        let mut db = Database::open_in_memory().expect("open db");
        db.migrate().expect("migrate");
        SqliteJobStore::new(db)
    }

    #[test]
    fn sqlite_store_roundtrips_execution_fields() {
        let mut store = sqlite_store();
        let mut record = record("j-sqlite", JobState::Running);
        record.pid = Some(4321);
        record.process_start_time =
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000));
        record.started_at = Some(SystemTime::now());
        record.log_dir = PathBuf::from("/tmp/jobs/j-sqlite");
        store.upsert(&record).expect("upsert running");

        let mut finished = record.clone();
        finished.state = JobState::Succeeded;
        finished.finished_at = Some(SystemTime::now());
        finished.exit = Some(JobExit {
            code: Some(0),
            signal: None,
        });
        finished.resources = Some(JobResourceUsage {
            wall_time: Duration::from_millis(12),
            ..JobResourceUsage::default()
        });
        store.upsert(&finished).expect("upsert finished");

        let got = store
            .get(&JobId::new("j-sqlite"))
            .expect("get")
            .expect("present");
        assert_eq!(got.state, JobState::Succeeded);
        assert_eq!(got.pid, Some(4321));
        assert_eq!(
            got.process_start_time,
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        );
        assert_eq!(got.spec.program, std::path::PathBuf::from("true"));
        assert_eq!(got.log_dir, PathBuf::from("/tmp/jobs/j-sqlite"));
        assert_eq!(got.exit.expect("exit").code, Some(0));
        assert_eq!(
            got.resources.expect("resources").wall_time,
            Duration::from_millis(12)
        );
        assert!(got.finished_at.is_some());
        assert_eq!(store.unfinished().expect("unfinished").len(), 0);
    }

    #[test]
    fn sqlite_store_skips_foreign_job_rows() {
        let mut store = sqlite_store();
        store
            .upsert(&record("j-mine", JobState::Queued))
            .expect("upsert");
        store
            .db
            .conn()
            .execute(
                "INSERT INTO jobs (id, kind, status, created_at, updated_at)
                 VALUES ('j-foreign', 'evaluate', 'running', 0, 0)",
                [],
            )
            .expect("insert foreign row");

        let listed = store.list().expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, JobId::new("j-mine"));
        assert!(store.get(&JobId::new("j-foreign")).expect("get").is_none());
    }
}
