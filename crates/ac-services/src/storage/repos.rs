//! Typed repository layer over the schema v1 tables (issue #18, C-11).
//!
//! Responsibilities and non-responsibilities:
//!
//! - Records here are **persistence DTOs**: opaque string identifiers and
//!   primitive fields. Domain types (`ac_session::ContestSession`,
//!   `ac_algorithm::Submission`, `ac_heuristic::Trial`, …) are owned by
//!   their crates and mapped at the session/engine boundary (issue #17+).
//!   `ac-services` must not depend on domain crates (architecture.md §7).
//! - Lifecycle semantics — valid state transitions, contest/division
//!   resolution, submission state machine enforcement — live in the
//!   session and domain layers, not here. Repositories store and query.
//! - Every write goes through [`Database::immediate_transaction`]; reads
//!   use the shared connection. Timestamps (`created_at`, `updated_at`)
//!   are stamped by the repository, not the caller.
//!
//! File-SoT discipline (ADR-0005): tables store paths, byte lengths, and
//! SHA-256 fingerprints only. No column holds file contents; blob storage
//! is impossible by schema design.

use std::path::Path;

use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::data::{Database, Error, now_unix_millis};
use crate::files::{self, FileFingerprint};

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

/// Persisted form of a competition session (metadata only; the workspace
/// directory itself is a normal file tree).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    /// Session identifier (opaque; assigned by the session layer).
    pub id: String,
    /// Competition domain: `algorithm` or `heuristic`.
    pub kind: String,
    /// `AtCoder` contest slug when tied to a contest.
    pub contest: Option<String>,
    /// Division within the contest, when applicable.
    pub division: Option<String>,
    /// Lifecycle status (`active`, `finished`, `abandoned`, … owned by #17).
    pub status: String,
    /// Practice/virtual-participation flag.
    pub practice: bool,
    /// Workspace root path; editable sources live under it as files.
    pub workspace_root: String,
    /// Creation time, unix milliseconds.
    pub created_at: i64,
    /// Last mutation time, unix milliseconds.
    pub updated_at: i64,
}

/// CRUD for [`SessionRecord`].
pub struct SessionRepo<'a> {
    db: &'a Database,
}

impl<'a> SessionRepo<'a> {
    pub(crate) fn new(db: &'a Database) -> Self {
        Self { db }
    }

    /// Inserts a session. `created_at`/`updated_at` are stamped by the
    /// repository.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] on constraint violation or I/O failure.
    pub fn insert(&self, record: &SessionRecord) -> Result<(), Error> {
        let now = now_unix_millis();
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "INSERT INTO sessions
             (id, kind, contest, division, status, practice, workspace_root, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            params![
                record.id,
                record.kind,
                record.contest,
                record.division,
                record.status,
                i64::from(record.practice),
                record.workspace_root,
                now,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Fetches a session by id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn get(&self, id: &str) -> Result<Option<SessionRecord>, Error> {
        self.db
            .conn()
            .query_row(
                "SELECT id, kind, contest, division, status, practice, workspace_root,
                        created_at, updated_at
                 FROM sessions WHERE id = ?1",
                [id],
                row_to_session,
            )
            .optional()
            .map_err(Error::from)
    }

    /// Lists sessions, optionally filtered by status, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn list(&self, status: Option<&str>) -> Result<Vec<SessionRecord>, Error> {
        let mut stmt = self.db.conn().prepare(
            "SELECT id, kind, contest, division, status, practice, workspace_root,
                    created_at, updated_at
             FROM sessions
             WHERE (?1 IS NULL OR status = ?1)
             ORDER BY created_at, id",
        )?;
        let rows = stmt
            .query_map([status], row_to_session)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Updates the lifecycle status of a session.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn set_status(&self, id: &str, status: &str) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE sessions SET status = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, status, now_unix_millis()],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn row_to_session(row: &Row<'_>) -> rusqlite::Result<SessionRecord> {
    Ok(SessionRecord {
        id: row.get(0)?,
        kind: row.get(1)?,
        contest: row.get(2)?,
        division: row.get(3)?,
        status: row.get(4)?,
        practice: row.get::<_, i64>(5)? != 0,
        workspace_root: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

// ---------------------------------------------------------------------------
// Submission intents and results
// ---------------------------------------------------------------------------

/// Persisted form of a submission intent/result record.
///
/// `state` follows the submission state machine owned by issue #21
/// (`intent`, `sending`, `accepted`, `judging`, `unknown`, `reconciling`,
/// `matched`, `not_accepted`, `final`). The repository only stores the
/// position; transition rules live in [`crate::submit`].
/// `source_sha256` + `byte_length` + `source_path` pin the exact byte
/// string that was (or will be) sent — preview, test, copy, and submit
/// all refer to this fingerprint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubmissionRecord {
    /// Submission identifier (opaque; assigned by the submit layer).
    pub id: String,
    /// Owning session, when known. Provenance only — work-unit identity
    /// lives in [`Self::unit_id`].
    pub session_id: Option<String>,
    /// Stable local work-unit identifier (schema v9); `None` for
    /// submissions created before binding resolution or outside a unit.
    pub unit_id: Option<String>,
    /// Contest slug the submission targets.
    pub contest: Option<String>,
    /// Problem identifier within the contest.
    pub problem: Option<String>,
    /// `AtCoder` account the submission is attributed to.
    pub account: Option<String>,
    /// Division within the contest, when applicable.
    pub division: Option<String>,
    /// Language query/pattern the caller asked for.
    pub language: String,
    /// Official `data.LanguageId` resolved at submit time.
    pub language_id: Option<String>,
    /// Official language display name resolved at submit time.
    pub language_name: Option<String>,
    /// Reference to the solution snapshot being submitted.
    pub solution_ref: Option<String>,
    /// Path of the fixed byte-string artifact (the file is the source of
    /// truth; only the path is stored).
    pub source_path: Option<String>,
    /// SHA-256 of the exact bytes sent or intended.
    pub source_sha256: String,
    /// Byte length of the fixed byte string.
    pub byte_length: i64,
    /// Current state-machine position.
    pub state: String,
    /// Final judge verdict once the state reaches `final`.
    pub verdict: Option<String>,
    /// Official `AtCoder` submission id once accepted.
    pub official_id: Option<String>,
    /// First POST attempt time, unix milliseconds.
    pub attempted_at: Option<i64>,
    /// Number of POST attempts started.
    pub attempt_count: i64,
    /// Last send/reconcile error text, when the pipeline could not prove
    /// acceptance or rejection.
    pub last_error: Option<String>,
    /// Reconciliation confidence (`hash`, `metadata`) once matched.
    pub match_confidence: Option<String>,
    /// Heuristic experiment this submission was built from (schema v7);
    /// `None` for algorithm submissions and unlinked sends.
    pub experiment_id: Option<String>,
    /// Heuristic candidate whose pinned source was submitted (schema v7).
    pub candidate: Option<String>,
    /// Intent creation time, unix milliseconds.
    pub created_at: i64,
    /// Last state change, unix milliseconds.
    pub updated_at: i64,
}

const SUBMISSION_COLUMNS: &str = "id, session_id, unit_id, contest, problem, account, division,
     language, language_id, language_name, solution_ref, source_path,
     source_sha256, byte_length, state, verdict, official_id, attempted_at,
     attempt_count, last_error, match_confidence, experiment_id, candidate,
     created_at, updated_at";

/// CRUD for [`SubmissionRecord`].
pub struct SubmissionRepo<'a> {
    db: &'a Database,
}

impl<'a> SubmissionRepo<'a> {
    pub(crate) fn new(db: &'a Database) -> Self {
        Self { db }
    }

    /// Inserts a submission intent. Timestamps are repository-stamped.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] on constraint violation or I/O failure.
    pub fn insert(&self, record: &SubmissionRecord) -> Result<(), Error> {
        let now = now_unix_millis();
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "INSERT INTO submissions
             (id, session_id, unit_id, contest, problem, account, division, language,
              language_id, language_name, solution_ref, source_path,
              source_sha256, byte_length, state, verdict, official_id,
              attempted_at, attempt_count, last_error, match_confidence,
              experiment_id, candidate, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                     ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?24)",
            params![
                record.id,
                record.session_id,
                record.unit_id,
                record.contest,
                record.problem,
                record.account,
                record.division,
                record.language,
                record.language_id,
                record.language_name,
                record.solution_ref,
                record.source_path,
                record.source_sha256,
                record.byte_length,
                record.state,
                record.verdict,
                record.official_id,
                record.attempted_at,
                record.attempt_count,
                record.last_error,
                record.match_confidence,
                record.experiment_id,
                record.candidate,
                now,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Fetches a submission by id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn get(&self, id: &str) -> Result<Option<SubmissionRecord>, Error> {
        self.db
            .conn()
            .query_row(
                &format!("SELECT {SUBMISSION_COLUMNS} FROM submissions WHERE id = ?1"),
                [id],
                row_to_submission,
            )
            .optional()
            .map_err(Error::from)
    }

    /// Lists submissions for a session (`None` lists all), oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn list_by_session(
        &self,
        session_id: Option<&str>,
    ) -> Result<Vec<SubmissionRecord>, Error> {
        let mut stmt = self.db.conn().prepare(&format!(
            "SELECT {SUBMISSION_COLUMNS} FROM submissions
             WHERE (?1 IS NULL OR session_id = ?1)
             ORDER BY created_at, id"
        ))?;
        let rows = stmt
            .query_map([session_id], row_to_submission)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Lists submissions linked to a work unit (`unit_id` on the
    /// record, #535), oldest first. Official-less and local-only
    /// submissions may carry `unit_id` without a `session_id`, so unit
    /// history is looked up independently of sessions.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn list_by_unit(&self, unit_id: &str) -> Result<Vec<SubmissionRecord>, Error> {
        let mut stmt = self.db.conn().prepare(&format!(
            "SELECT {SUBMISSION_COLUMNS} FROM submissions
             WHERE unit_id = ?1 ORDER BY created_at, id"
        ))?;
        let rows = stmt
            .query_map([unit_id], row_to_submission)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Lists submissions linked to a heuristic experiment (schema v7),
    /// oldest first. This is the official-result → candidate association
    /// lookup; local scores stay in `trials`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn list_by_experiment(&self, experiment_id: &str) -> Result<Vec<SubmissionRecord>, Error> {
        let mut stmt = self.db.conn().prepare(&format!(
            "SELECT {SUBMISSION_COLUMNS} FROM submissions
             WHERE experiment_id = ?1 ORDER BY created_at, id"
        ))?;
        let rows = stmt
            .query_map([experiment_id], row_to_submission)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Lists submissions currently in any of `states`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails or `states` is empty.
    pub fn list_by_states(&self, states: &[&str]) -> Result<Vec<SubmissionRecord>, Error> {
        if states.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = states.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
        let sql = format!(
            "SELECT {SUBMISSION_COLUMNS} FROM submissions
             WHERE state IN ({placeholders}) ORDER BY created_at, id"
        );
        let mut stmt = self.db.conn().prepare(&sql)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(states.iter()), row_to_submission)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Moves a submission to `state`, stamping `updated_at`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn set_state(&self, id: &str, state: &str) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE submissions SET state = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, state, now_unix_millis()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Starts one POST attempt: moves to `sending`, stamps `attempted_at`,
    /// increments `attempt_count`, and clears the previous error.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn begin_send(&self, id: &str, attempted_at: i64) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE submissions
             SET state = 'sending', attempted_at = ?2,
                 attempt_count = attempt_count + 1, last_error = NULL,
                 updated_at = ?3
             WHERE id = ?1",
            params![id, attempted_at, now_unix_millis()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Moves a submission to `state` and records the latest error text.
    /// Used when the pipeline returns an intent to `intent` after a
    /// rejected/pre-send outcome, or parks an `unknown` outcome in
    /// `reconciling` with diagnostics.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn note_error(&self, id: &str, state: &str, error: &str) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE submissions
             SET state = ?2, last_error = ?3, updated_at = ?4
             WHERE id = ?1",
            params![id, state, error, now_unix_millis()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Records an outcome: new state plus optional verdict and official id.
    /// Used for `accepted`/`judging`/`final`/`matched`/`not_accepted`
    /// transitions.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn record_result(
        &self,
        id: &str,
        state: &str,
        verdict: Option<&str>,
        official_id: Option<&str>,
    ) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE submissions
             SET state = ?2, verdict = ?3, official_id = ?4, updated_at = ?5
             WHERE id = ?1",
            params![id, state, verdict, official_id, now_unix_millis()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Records the reconciliation confidence for a matched submission.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn set_match_confidence(&self, id: &str, confidence: &str) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE submissions SET match_confidence = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, confidence, now_unix_millis()],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn row_to_submission(row: &Row<'_>) -> rusqlite::Result<SubmissionRecord> {
    Ok(SubmissionRecord {
        id: row.get(0)?,
        session_id: row.get(1)?,
        unit_id: row.get(2)?,
        contest: row.get(3)?,
        problem: row.get(4)?,
        account: row.get(5)?,
        division: row.get(6)?,
        language: row.get(7)?,
        language_id: row.get(8)?,
        language_name: row.get(9)?,
        solution_ref: row.get(10)?,
        source_path: row.get(11)?,
        source_sha256: row.get(12)?,
        byte_length: row.get(13)?,
        state: row.get(14)?,
        verdict: row.get(15)?,
        official_id: row.get(16)?,
        attempted_at: row.get(17)?,
        attempt_count: row.get(18)?,
        last_error: row.get(19)?,
        match_confidence: row.get(20)?,
        experiment_id: row.get(21)?,
        candidate: row.get(22)?,
        created_at: row.get(23)?,
        updated_at: row.get(24)?,
    })
}

// ---------------------------------------------------------------------------
// Jobs
// ---------------------------------------------------------------------------

/// Persisted form of a managed job (C-06 metadata; execution lives in the
/// jobs module owned by issue #20).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobRecord {
    /// Job identifier (opaque; `ac_services::jobs::JobId` at the boundary).
    pub id: String,
    /// Job kind (e.g. `compile`, `evaluate`, `record`).
    pub kind: String,
    /// Owning session, when known.
    pub session_id: Option<String>,
    /// Lifecycle status (`queued`, `running`, `succeeded`, `failed`,
    /// `cancelled`, `lost`, … owned by #20).
    pub status: String,
    /// Progress in `0.0..=1.0`, when reported.
    pub progress: Option<f64>,
    /// Cooperative-cancel request flag.
    pub cancel_requested: bool,
    /// Structured job detail as JSON (limits, command, log refs).
    pub detail: Option<serde_json::Value>,
    /// Creation time, unix milliseconds.
    pub created_at: i64,
    /// Last mutation time, unix milliseconds.
    pub updated_at: i64,
    /// Terminal time, unix milliseconds; `None` while unfinished.
    pub finished_at: Option<i64>,
}

const JOB_COLUMNS: &str = "id, kind, session_id, status, progress, cancel_requested, detail,
     created_at, updated_at, finished_at";

/// CRUD for [`JobRecord`].
pub struct JobRepo<'a> {
    db: &'a Database,
}

impl<'a> JobRepo<'a> {
    pub(crate) fn new(db: &'a Database) -> Self {
        Self { db }
    }

    /// Inserts a job. Timestamps are repository-stamped.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] on constraint violation or I/O failure.
    pub fn insert(&self, record: &JobRecord) -> Result<(), Error> {
        let now = now_unix_millis();
        let detail = record
            .detail
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(to_sql_err)?;
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "INSERT INTO jobs
             (id, kind, session_id, status, progress, cancel_requested, detail,
              created_at, updated_at, finished_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9)",
            params![
                record.id,
                record.kind,
                record.session_id,
                record.status,
                record.progress,
                i64::from(record.cancel_requested),
                detail,
                now,
                record.finished_at,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Fetches a job by id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn get(&self, id: &str) -> Result<Option<JobRecord>, Error> {
        self.db
            .conn()
            .query_row(
                &format!("SELECT {JOB_COLUMNS} FROM jobs WHERE id = ?1"),
                [id],
                row_to_job,
            )
            .optional()
            .map_err(Error::from)
    }

    /// Lists jobs, optionally filtered by status, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn list(&self, status: Option<&str>) -> Result<Vec<JobRecord>, Error> {
        let mut stmt = self.db.conn().prepare(&format!(
            "SELECT {JOB_COLUMNS} FROM jobs
                 WHERE (?1 IS NULL OR status = ?1)
                 ORDER BY created_at, id"
        ))?;
        let rows = stmt
            .query_map([status], row_to_job)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Lists unfinished jobs (`finished_at IS NULL`) — the set a daemon
    /// restart reconciles (spike #10 §4: re-adopt or mark `lost`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn list_unfinished(&self) -> Result<Vec<JobRecord>, Error> {
        let mut stmt = self.db.conn().prepare(&format!(
            "SELECT {JOB_COLUMNS} FROM jobs WHERE finished_at IS NULL ORDER BY created_at, id"
        ))?;
        let rows = stmt
            .query_map([], row_to_job)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Updates status and progress in one write.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn set_status(&self, id: &str, status: &str, progress: Option<f64>) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE jobs SET status = ?2, progress = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, status, progress, now_unix_millis()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Sets the cooperative-cancel flag.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn request_cancel(&self, id: &str) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE jobs SET cancel_requested = 1, updated_at = ?2 WHERE id = ?1",
            params![id, now_unix_millis()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Marks a job finished: terminal status plus `finished_at`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn finish(&self, id: &str, status: &str, progress: Option<f64>) -> Result<(), Error> {
        let now = now_unix_millis();
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE jobs
             SET status = ?2, progress = ?3, finished_at = ?4, updated_at = ?4
             WHERE id = ?1",
            params![id, status, progress, now],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn row_to_job(row: &Row<'_>) -> rusqlite::Result<JobRecord> {
    let detail_text: Option<String> = row.get(6)?;
    let detail =
        detail_text.map(|text| serde_json::from_str(&text).unwrap_or(serde_json::Value::Null));
    Ok(JobRecord {
        id: row.get(0)?,
        kind: row.get(1)?,
        session_id: row.get(2)?,
        status: row.get(3)?,
        progress: row.get(4)?,
        cancel_requested: row.get::<_, i64>(5)? != 0,
        detail,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
        finished_at: row.get(9)?,
    })
}

// ---------------------------------------------------------------------------
// Heuristic experiments and trials (metadata pointers; H-03/H-04/H-10)
// ---------------------------------------------------------------------------

/// Persisted form of a heuristic [`Experiment`]: pointers to the problem,
/// toolset, seed set, and candidate snapshots. Actual artifacts stay in
/// files; this row is the reproducibility anchor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExperimentRecord {
    /// Experiment identifier (opaque; `ac_heuristic::ExperimentId` at the boundary).
    pub id: String,
    /// Owning session, when known.
    pub session_id: Option<String>,
    /// Problem under evaluation.
    pub problem: String,
    /// Evaluation toolset reference.
    pub toolset: String,
    /// Seed set reference.
    pub seed_set: String,
    /// Candidate identifiers evaluated, in registration order.
    pub candidates: Vec<String>,
    /// Lifecycle status (`planned`, `running`, `completed`, `failed`,
    /// `cancelled`).
    pub status: String,
    /// Definition time, unix milliseconds.
    pub created_at: i64,
    /// Terminal time, unix milliseconds; `None` while unfinished.
    pub finished_at: Option<i64>,
    /// Versioned experiment payload as JSON (schema v6): the
    /// reproducibility manifest owned by `ac-heuristic` — toolset pin,
    /// seed-set pins, candidate source/build pins, environment, and
    /// policy. `None` for projection-only rows.
    pub detail: Option<serde_json::Value>,
    /// Promoted (pinned) candidate id, schema v7. `None` means no
    /// candidate is currently selected; re-promoting an earlier
    /// candidate is how selection switches back.
    pub promoted_candidate: Option<String>,
}

/// CRUD for [`ExperimentRecord`].
pub struct ExperimentRepo<'a> {
    db: &'a Database,
}

impl<'a> ExperimentRepo<'a> {
    pub(crate) fn new(db: &'a Database) -> Self {
        Self { db }
    }

    /// Inserts an experiment. Timestamps are repository-stamped.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] on constraint violation or I/O failure.
    pub fn insert(&self, record: &ExperimentRecord) -> Result<(), Error> {
        let now = now_unix_millis();
        let candidates = serde_json::to_string(&record.candidates).map_err(to_sql_err)?;
        let detail = record
            .detail
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(to_sql_err)?;
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "INSERT INTO experiments
             (id, session_id, problem, toolset, seed_set, candidates, status,
              created_at, finished_at, detail, promoted_candidate)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                record.id,
                record.session_id,
                record.problem,
                record.toolset,
                record.seed_set,
                candidates,
                record.status,
                now,
                record.finished_at,
                detail,
                record.promoted_candidate,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Fetches an experiment by id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn get(&self, id: &str) -> Result<Option<ExperimentRecord>, Error> {
        self.db
            .conn()
            .query_row(
                "SELECT id, session_id, problem, toolset, seed_set, candidates, status,
                        created_at, finished_at, detail, promoted_candidate
                 FROM experiments WHERE id = ?1",
                [id],
                row_to_experiment,
            )
            .optional()
            .map_err(Error::from)
    }

    /// Lists experiments for a session (`None` lists all), oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn list_by_session(
        &self,
        session_id: Option<&str>,
    ) -> Result<Vec<ExperimentRecord>, Error> {
        let mut stmt = self.db.conn().prepare(
            "SELECT id, session_id, problem, toolset, seed_set, candidates, status,
                    created_at, finished_at, detail, promoted_candidate
             FROM experiments
             WHERE (?1 IS NULL OR session_id = ?1)
             ORDER BY created_at, id",
        )?;
        let rows = stmt
            .query_map([session_id], row_to_experiment)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Marks an experiment finished with a terminal status.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn finish(&self, id: &str, status: &str) -> Result<(), Error> {
        let now = now_unix_millis();
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE experiments SET status = ?2, finished_at = ?3 WHERE id = ?1",
            params![id, status, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Moves an experiment back to a non-terminal status, clearing
    /// `finished_at`. Used to resume a persisted experiment.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn set_status(&self, id: &str, status: &str) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE experiments SET status = ?2, finished_at = NULL WHERE id = ?1",
            params![id, status],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Replaces the experiment's `detail` JSON payload. `None` clears it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn set_detail(&self, id: &str, detail: Option<&serde_json::Value>) -> Result<(), Error> {
        let detail = detail
            .map(serde_json::to_string)
            .transpose()
            .map_err(to_sql_err)?;
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE experiments SET detail = ?2 WHERE id = ?1",
            params![id, detail],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Sets (or clears, with `None`) the promoted candidate of an
    /// experiment. Promotion history is recorded by the caller in the
    /// `events` log; this column holds only the current selection.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn set_promoted(&self, id: &str, candidate: Option<&str>) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE experiments SET promoted_candidate = ?2 WHERE id = ?1",
            params![id, candidate],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn row_to_experiment(row: &Row<'_>) -> rusqlite::Result<ExperimentRecord> {
    let candidates_text: String = row.get(5)?;
    let candidates: Vec<String> = serde_json::from_str(&candidates_text).unwrap_or_default();
    let detail_text: Option<String> = row.get(9)?;
    let detail =
        detail_text.map(|text| serde_json::from_str(&text).unwrap_or(serde_json::Value::Null));
    Ok(ExperimentRecord {
        id: row.get(0)?,
        session_id: row.get(1)?,
        problem: row.get(2)?,
        toolset: row.get(3)?,
        seed_set: row.get(4)?,
        candidates,
        status: row.get(6)?,
        created_at: row.get(7)?,
        finished_at: row.get(8)?,
        detail,
        promoted_candidate: row.get(10)?,
    })
}

/// Persisted form of a heuristic [`Trial`]: one candidate on one seed.
/// Persisting the seed × candidate product is what makes interruption and
/// partial resume natural (H-10); `job_id` links to the executing job.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrialRecord {
    /// Trial identifier (opaque; `ac_heuristic::TrialId` at the boundary).
    pub id: String,
    /// Owning experiment.
    pub experiment_id: String,
    /// Candidate evaluated.
    pub candidate: String,
    /// Seed value used, decimal `u64` text. TEXT storage (schema v4)
    /// preserves the full `u64` range that official seed files allow.
    pub seed: String,
    /// `seeds.txt` line number the seed came from, when applicable.
    pub seed_line: Option<i64>,
    /// Lifecycle status (`pending`, `running`, `completed`, `failed`,
    /// `cancelled`).
    pub status: String,
    /// Raw score reported by the official tool; validity is carried by
    /// `failure`, never inferred from the value.
    pub score: Option<i64>,
    /// Coarse failure classification.
    pub failure: Option<String>,
    /// Raw failure message from the official tool or harness.
    pub failure_detail: Option<String>,
    /// Job executing the trial, once dispatched.
    pub job_id: Option<String>,
    /// Wall-clock evaluation duration, milliseconds.
    pub duration_ms: Option<i64>,
    /// Execution start, unix milliseconds.
    pub started_at: Option<i64>,
    /// Execution end, unix milliseconds.
    pub finished_at: Option<i64>,
    /// Per-trial artifact/gap metadata as JSON (schema v6): output/log
    /// pointers with fingerprints, truncation flags, and explicit gap
    /// markers written by the retention policy. `None` until recorded.
    pub detail: Option<serde_json::Value>,
}

const TRIAL_COLUMNS: &str = "id, experiment_id, candidate, seed, seed_line, status, score, failure,
     failure_detail, job_id, duration_ms, started_at, finished_at, detail";

/// CRUD for [`TrialRecord`].
pub struct TrialRepo<'a> {
    db: &'a Database,
}

impl<'a> TrialRepo<'a> {
    pub(crate) fn new(db: &'a Database) -> Self {
        Self { db }
    }

    /// Inserts a trial. `(experiment_id, candidate, seed)` is unique;
    /// re-registering the same product is a constraint error — look the
    /// trial up instead of overwriting results.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] on constraint violation or I/O failure.
    pub fn insert(&self, record: &TrialRecord) -> Result<(), Error> {
        let detail = record
            .detail
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(to_sql_err)?;
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "INSERT INTO trials
             (id, experiment_id, candidate, seed, seed_line, status, score,
              failure, failure_detail, job_id, duration_ms, started_at, finished_at,
              detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                record.id,
                record.experiment_id,
                record.candidate,
                record.seed,
                record.seed_line,
                record.status,
                record.score,
                record.failure,
                record.failure_detail,
                record.job_id,
                record.duration_ms,
                record.started_at,
                record.finished_at,
                detail,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Fetches a trial by id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn get(&self, id: &str) -> Result<Option<TrialRecord>, Error> {
        self.db
            .conn()
            .query_row(
                &format!("SELECT {TRIAL_COLUMNS} FROM trials WHERE id = ?1"),
                [id],
                row_to_trial,
            )
            .optional()
            .map_err(Error::from)
    }

    /// Lists all trials of an experiment — the resume set for partial
    /// re-execution (H-10).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn list_by_experiment(&self, experiment_id: &str) -> Result<Vec<TrialRecord>, Error> {
        let mut stmt = self.db.conn().prepare(&format!(
            "SELECT {TRIAL_COLUMNS} FROM trials WHERE experiment_id = ?1
             ORDER BY candidate, seed"
        ))?;
        let rows = stmt
            .query_map([experiment_id], row_to_trial)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Lists trials in a given status across experiments.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn list_by_status(&self, status: &str) -> Result<Vec<TrialRecord>, Error> {
        let mut stmt = self.db.conn().prepare(&format!(
            "SELECT {TRIAL_COLUMNS} FROM trials WHERE status = ?1 ORDER BY id"
        ))?;
        let rows = stmt
            .query_map([status], row_to_trial)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Marks a trial running under `job_id`, stamping `started_at`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn mark_running(&self, id: &str, job_id: &str) -> Result<(), Error> {
        let now = now_unix_millis();
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE trials
             SET status = 'running', job_id = ?2, started_at = ?3
             WHERE id = ?1",
            params![id, job_id, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Records a terminal outcome: status plus score/failure detail and
    /// `finished_at`. `score` may accompany a failure — validity is read
    /// from `failure`, not the value.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    #[allow(clippy::too_many_arguments)]
    pub fn record_outcome(
        &self,
        id: &str,
        status: &str,
        score: Option<i64>,
        failure: Option<&str>,
        failure_detail: Option<&str>,
        duration_ms: Option<i64>,
    ) -> Result<(), Error> {
        let now = now_unix_millis();
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE trials
             SET status = ?2, score = ?3, failure = ?4, failure_detail = ?5,
                 duration_ms = ?6, finished_at = ?7
             WHERE id = ?1",
            params![id, status, score, failure, failure_detail, duration_ms, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Returns a non-terminal trial to `pending`, clearing its job link and
    /// outcome fields. Used when resuming after a lost or interrupted run:
    /// the stale `running` row must not keep pointing at a dead job.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn requeue(&self, id: &str) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE trials
             SET status = 'pending', job_id = NULL, started_at = NULL,
                 finished_at = NULL, score = NULL, failure = NULL,
                 failure_detail = NULL, duration_ms = NULL
             WHERE id = ?1",
            params![id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Replaces the trial's `detail` JSON payload. `None` clears it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn set_detail(&self, id: &str, detail: Option<&serde_json::Value>) -> Result<(), Error> {
        let detail = detail
            .map(serde_json::to_string)
            .transpose()
            .map_err(to_sql_err)?;
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE trials SET detail = ?2 WHERE id = ?1",
            params![id, detail],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn row_to_trial(row: &Row<'_>) -> rusqlite::Result<TrialRecord> {
    let detail_text: Option<String> = row.get(13)?;
    let detail =
        detail_text.map(|text| serde_json::from_str(&text).unwrap_or(serde_json::Value::Null));
    Ok(TrialRecord {
        id: row.get(0)?,
        experiment_id: row.get(1)?,
        candidate: row.get(2)?,
        seed: row.get(3)?,
        seed_line: row.get(4)?,
        status: row.get(5)?,
        score: row.get(6)?,
        failure: row.get(7)?,
        failure_detail: row.get(8)?,
        job_id: row.get(9)?,
        duration_ms: row.get(10)?,
        started_at: row.get(11)?,
        finished_at: row.get(12)?,
        detail,
    })
}

// ---------------------------------------------------------------------------
// Cache metadata (C-01 shared cache; content stays in files)
// ---------------------------------------------------------------------------

/// Persisted cache entry metadata. The fetched payload itself lives at
/// `file_path` (or is re-fetchable); only provenance — URL, fetch time,
/// content hash, TTL — is stored here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CacheEntry {
    /// Cache key.
    pub key: String,
    /// Source URL the entry was fetched from.
    pub url: String,
    /// Fetch time, unix milliseconds (provenance per ADR-0005).
    pub fetched_at: i64,
    /// SHA-256 of the cached content, when known.
    pub content_hash: Option<String>,
    /// Time-to-live in milliseconds; `None` means no expiry.
    pub ttl_ms: Option<i64>,
    /// Absolute expiry time, unix milliseconds; derived from
    /// `fetched_at + ttl_ms` when set.
    pub expires_at: Option<i64>,
    /// Path of the cached content file, when stored locally.
    pub file_path: Option<String>,
    /// Creation time, unix milliseconds.
    pub created_at: i64,
    /// Last mutation time, unix milliseconds.
    pub updated_at: i64,
}

/// CRUD for [`CacheEntry`].
pub struct CacheRepo<'a> {
    db: &'a Database,
}

impl<'a> CacheRepo<'a> {
    pub(crate) fn new(db: &'a Database) -> Self {
        Self { db }
    }

    /// Inserts or replaces a cache entry. Timestamps are
    /// repository-stamped; `fetched_at` is caller-supplied provenance.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] on failure.
    pub fn upsert(&self, entry: &CacheEntry) -> Result<(), Error> {
        let now = now_unix_millis();
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "INSERT INTO cache_entries
             (key, url, fetched_at, content_hash, ttl_ms, expires_at, file_path,
              created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
             ON CONFLICT(key) DO UPDATE SET
               url = excluded.url,
               fetched_at = excluded.fetched_at,
               content_hash = excluded.content_hash,
               ttl_ms = excluded.ttl_ms,
               expires_at = excluded.expires_at,
               file_path = excluded.file_path,
               updated_at = excluded.updated_at",
            params![
                entry.key,
                entry.url,
                entry.fetched_at,
                entry.content_hash,
                entry.ttl_ms,
                entry.expires_at,
                entry.file_path,
                now,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Fetches a cache entry by key.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn get(&self, key: &str) -> Result<Option<CacheEntry>, Error> {
        self.db
            .conn()
            .query_row(
                "SELECT key, url, fetched_at, content_hash, ttl_ms, expires_at, file_path,
                        created_at, updated_at
                 FROM cache_entries WHERE key = ?1",
                [key],
                row_to_cache,
            )
            .optional()
            .map_err(Error::from)
    }

    /// Lists all cache entries, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn list(&self) -> Result<Vec<CacheEntry>, Error> {
        let mut stmt = self.db.conn().prepare(
            "SELECT key, url, fetched_at, content_hash, ttl_ms, expires_at, file_path,
                    created_at, updated_at
             FROM cache_entries ORDER BY created_at, key",
        )?;
        let rows = stmt
            .query_map([], row_to_cache)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Deletes an entry by key.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the delete fails.
    pub fn delete(&self, key: &str) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute("DELETE FROM cache_entries WHERE key = ?1", [key])?;
        tx.commit()?;
        Ok(())
    }

    /// Deletes entries whose `expires_at` is at or before `now_ms`
    /// (unix milliseconds). Entries without expiry are kept. This is the
    /// retention sweep for the shared cache.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the delete fails.
    pub fn delete_expired(&self, now_ms: i64) -> Result<usize, Error> {
        let tx = self.db.immediate_transaction()?;
        let removed = tx.execute(
            "DELETE FROM cache_entries WHERE expires_at IS NOT NULL AND expires_at <= ?1",
            [now_ms],
        )?;
        tx.commit()?;
        Ok(removed)
    }
}

fn row_to_cache(row: &Row<'_>) -> rusqlite::Result<CacheEntry> {
    Ok(CacheEntry {
        key: row.get(0)?,
        url: row.get(1)?,
        fetched_at: row.get(2)?,
        content_hash: row.get(3)?,
        ttl_ms: row.get(4)?,
        expires_at: row.get(5)?,
        file_path: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

// ---------------------------------------------------------------------------
// File references (file-SoT metadata)
// ---------------------------------------------------------------------------

/// Metadata for one file source-of-truth artifact: path, SHA-256, and byte
/// length. The file itself is never stored in the database.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileRefRecord {
    /// Absolute path of the artifact.
    pub path: String,
    /// SHA-256 of the contents at registration time.
    pub sha256: String,
    /// Size in bytes at registration time.
    pub byte_length: i64,
    /// Artifact kind (e.g. `source`, `output`, `recording`, `cache`).
    pub kind: String,
    /// Registration time, unix milliseconds.
    pub created_at: i64,
    /// Last update time, unix milliseconds.
    pub updated_at: i64,
}

/// CRUD for [`FileRefRecord`], plus fingerprint verification.
pub struct FileRefRepo<'a> {
    db: &'a Database,
}

impl<'a> FileRefRepo<'a> {
    pub(crate) fn new(db: &'a Database) -> Self {
        Self { db }
    }

    /// Fingerprints `path` and inserts or updates its file reference.
    /// Re-registering refreshes the hash — use [`FileRefRepo::verify`] to
    /// detect drift afterwards.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the file cannot be read, or
    /// [`Error::Sqlite`] on database failure.
    pub fn register(&self, path: &Path, kind: &str) -> Result<FileRefRecord, Error> {
        let FileFingerprint {
            sha256,
            byte_length,
        } = files::fingerprint_file(path)?;
        let byte_length = i64::try_from(byte_length).map_err(|_| {
            Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "file too large to record",
            ))
        })?;
        let path_string = path.to_string_lossy().into_owned();
        let now = now_unix_millis();
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "INSERT INTO file_refs (path, sha256, byte_length, kind, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(path) DO UPDATE SET
               sha256 = excluded.sha256,
               byte_length = excluded.byte_length,
               kind = excluded.kind,
               updated_at = excluded.updated_at",
            params![path_string, sha256, byte_length, kind, now],
        )?;
        tx.commit()?;
        self.get(&path_string)?
            .ok_or_else(|| Error::Sqlite(rusqlite::Error::QueryReturnedNoRows))
    }

    /// Fetches a file reference by path.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn get(&self, path: &str) -> Result<Option<FileRefRecord>, Error> {
        self.db
            .conn()
            .query_row(
                "SELECT path, sha256, byte_length, kind, created_at, updated_at
                 FROM file_refs WHERE path = ?1",
                [path],
                row_to_file_ref,
            )
            .optional()
            .map_err(Error::from)
    }

    /// Lists all file references, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn list(&self) -> Result<Vec<FileRefRecord>, Error> {
        let mut stmt = self.db.conn().prepare(
            "SELECT path, sha256, byte_length, kind, created_at, updated_at
             FROM file_refs ORDER BY created_at, path",
        )?;
        let rows = stmt
            .query_map([], row_to_file_ref)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Removes a file reference. Does not delete the file itself — the
    /// file is the source of truth and its lifecycle is the caller's.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the delete fails.
    pub fn remove(&self, path: &str) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute("DELETE FROM file_refs WHERE path = ?1", [path])?;
        tx.commit()?;
        Ok(())
    }

    /// Verifies that the file at `path` still matches its recorded
    /// fingerprint. Returns `None` when no reference exists, `Some(false)`
    /// on drift or a missing file.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn verify(&self, path: &Path) -> Result<Option<bool>, Error> {
        let Some(record) = self.get(&path.to_string_lossy())? else {
            return Ok(None);
        };
        let expected = FileFingerprint {
            sha256: record.sha256,
            byte_length: u64::try_from(record.byte_length).unwrap_or(0),
        };
        match files::verify_file(path, &expected) {
            Ok(matches) => Ok(Some(matches)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Some(false)),
            Err(err) => Err(Error::Io(err)),
        }
    }
}

fn row_to_file_ref(row: &Row<'_>) -> rusqlite::Result<FileRefRecord> {
    Ok(FileRefRecord {
        path: row.get(0)?,
        sha256: row.get(1)?,
        byte_length: row.get(2)?,
        kind: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
    })
}

// ---------------------------------------------------------------------------
// Evaluation toolsets (H-01 acquisition provenance; issue #29)
// ---------------------------------------------------------------------------

/// Persisted form of an acquired evaluation toolset. Domain mapping to
/// `ac_heuristic::toolset::EvaluationToolset` happens at the engine
/// boundary; this row additionally carries acquisition lifecycle
/// (`status`, `failure`, `failure_detail`, `install_root`) so failed or
/// partial preparations stay diagnosable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolsetRecord {
    /// Toolset identifier (same value as the domain `EvaluationToolsetId`).
    pub id: String,
    /// Contest slug (e.g. `ahc074`).
    pub contest: String,
    /// Problem identifier within the contest.
    pub problem: String,
    /// Execution protocol (`batch` / `interactive`).
    pub protocol: String,
    /// Score direction (`max` / `min`).
    pub score_direction: String,
    /// Score expression kind (`absolute` / `relative`).
    pub score_kind: String,
    /// Present official tools, serialized as a JSON array.
    pub tools: serde_json::Value,
    /// Archive URL the tools were fetched from.
    pub source_url: String,
    /// SHA-256 (lowercase hex) of the fetched archive.
    pub archive_sha256: String,
    /// Version identifier of the shipped seeds file, when known.
    pub seeds_version: Option<String>,
    /// Toolchain/build metadata as JSON (rustc/cargo versions, build
    /// command), when recorded.
    pub toolchain: Option<serde_json::Value>,
    /// Lifecycle status (`acquiring`, `building`, `ready`, `failed`).
    pub status: String,
    /// Coarse failure classification (stage/kind), when `status` is
    /// `failed`.
    pub failure: Option<String>,
    /// Raw failure detail (stderr tail, parse message), when failed.
    pub failure_detail: Option<String>,
    /// Root of the extracted/built tool tree on disk.
    pub install_root: Option<String>,
    /// Contest-specific configuration (limits, visualizer fallback) as
    /// JSON, when supplied.
    pub config: Option<serde_json::Value>,
    /// Archive fetch time, unix milliseconds (provenance).
    pub fetched_at: Option<i64>,
    /// Registration time, unix milliseconds.
    pub created_at: i64,
    /// Last mutation time, unix milliseconds.
    pub updated_at: i64,
}

const TOOLSET_COLUMNS: &str = "id, contest, problem, protocol, score_direction, score_kind,
     tools, source_url, archive_sha256, seeds_version, toolchain, status, failure,
     failure_detail, install_root, config, fetched_at, created_at, updated_at";

/// CRUD for [`ToolsetRecord`].
pub struct ToolsetRepo<'a> {
    db: &'a Database,
}

impl<'a> ToolsetRepo<'a> {
    pub(crate) fn new(db: &'a Database) -> Self {
        Self { db }
    }

    /// Inserts a toolset record. Timestamps are repository-stamped.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] on constraint violation or failure.
    pub fn insert(&self, record: &ToolsetRecord) -> Result<(), Error> {
        self.write(record, false)
    }

    /// Inserts or replaces a toolset record by id. Used by preparation
    /// flows that derive the id from archive content: re-preparing the
    /// same distribution refreshes provenance and lifecycle state.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] on failure.
    pub fn upsert(&self, record: &ToolsetRecord) -> Result<(), Error> {
        self.write(record, true)
    }

    fn write(&self, record: &ToolsetRecord, replace: bool) -> Result<(), Error> {
        const COLUMNS: &str = "(id, contest, problem, protocol, score_direction, score_kind, tools,
             source_url, archive_sha256, seeds_version, toolchain, status, failure,
             failure_detail, install_root, config, fetched_at, created_at, updated_at)";
        const VALUES: &str = "VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
             ?15, ?16, ?17, ?18, ?18)";
        const CONFLICT: &str = "ON CONFLICT(id) DO UPDATE SET
             contest = excluded.contest,
             problem = excluded.problem,
             protocol = excluded.protocol,
             score_direction = excluded.score_direction,
             score_kind = excluded.score_kind,
             tools = excluded.tools,
             source_url = excluded.source_url,
             archive_sha256 = excluded.archive_sha256,
             seeds_version = excluded.seeds_version,
             toolchain = excluded.toolchain,
             status = excluded.status,
             failure = excluded.failure,
             failure_detail = excluded.failure_detail,
             install_root = excluded.install_root,
             config = excluded.config,
             fetched_at = excluded.fetched_at,
             updated_at = excluded.updated_at";
        let sql = format!(
            "INSERT INTO toolsets {COLUMNS} {VALUES}{}",
            if replace {
                format!(" {CONFLICT}")
            } else {
                String::new()
            }
        );
        let now = now_unix_millis();
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            &sql,
            params![
                record.id,
                record.contest,
                record.problem,
                record.protocol,
                record.score_direction,
                record.score_kind,
                serde_json::to_string(&record.tools).map_err(to_sql_err)?,
                record.source_url,
                record.archive_sha256,
                record.seeds_version,
                record
                    .toolchain
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()
                    .map_err(to_sql_err)?,
                record.status,
                record.failure,
                record.failure_detail,
                record.install_root,
                record
                    .config
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()
                    .map_err(to_sql_err)?,
                record.fetched_at,
                now,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Fetches a toolset by id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn get(&self, id: &str) -> Result<Option<ToolsetRecord>, Error> {
        self.db
            .conn()
            .query_row(
                &format!("SELECT {TOOLSET_COLUMNS} FROM toolsets WHERE id = ?1"),
                [id],
                row_to_toolset,
            )
            .optional()
            .map_err(Error::from)
    }

    /// Lists toolsets for a contest (`None` lists all), oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn list_by_contest(&self, contest: Option<&str>) -> Result<Vec<ToolsetRecord>, Error> {
        let mut stmt = self.db.conn().prepare(&format!(
            "SELECT {TOOLSET_COLUMNS} FROM toolsets
             WHERE (?1 IS NULL OR contest = ?1)
             ORDER BY created_at, id"
        ))?;
        let rows = stmt
            .query_map([contest], row_to_toolset)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Updates lifecycle state: status plus optional failure classification
    /// and detail. Pass `None` fields to clear them.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the update fails.
    pub fn set_status(
        &self,
        id: &str,
        status: &str,
        failure: Option<&str>,
        failure_detail: Option<&str>,
    ) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "UPDATE toolsets
             SET status = ?2, failure = ?3, failure_detail = ?4, updated_at = ?5
             WHERE id = ?1",
            params![id, status, failure, failure_detail, now_unix_millis()],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn row_to_toolset(row: &Row<'_>) -> rusqlite::Result<ToolsetRecord> {
    let tools_text: String = row.get(6)?;
    let tools: serde_json::Value =
        serde_json::from_str(&tools_text).unwrap_or(serde_json::Value::Null);
    let toolchain_text: Option<String> = row.get(10)?;
    let toolchain =
        toolchain_text.map(|text| serde_json::from_str(&text).unwrap_or(serde_json::Value::Null));
    let config_text: Option<String> = row.get(15)?;
    let config =
        config_text.map(|text| serde_json::from_str(&text).unwrap_or(serde_json::Value::Null));
    Ok(ToolsetRecord {
        id: row.get(0)?,
        contest: row.get(1)?,
        problem: row.get(2)?,
        protocol: row.get(3)?,
        score_direction: row.get(4)?,
        score_kind: row.get(5)?,
        tools,
        source_url: row.get(7)?,
        archive_sha256: row.get(8)?,
        seeds_version: row.get(9)?,
        toolchain,
        status: row.get(11)?,
        failure: row.get(12)?,
        failure_detail: row.get(13)?,
        install_root: row.get(14)?,
        config,
        fetched_at: row.get(16)?,
        created_at: row.get(17)?,
        updated_at: row.get(18)?,
    })
}

// ---------------------------------------------------------------------------
// Heuristic seed sets (H-02; entries/spec JSON owned by ac-heuristic)
// ---------------------------------------------------------------------------

/// Persisted form of a heuristic [`SeedSet`]: the resolved line ↔ seed
/// entries plus the generation spec that produced them. `kind` separates
/// train/eval seed sets so evaluation can never silently mix them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SeedSetRecord {
    /// Seed set identifier (content-derived by the caller).
    pub id: String,
    /// Evaluation toolset the seeds belong to.
    pub toolset: String,
    /// Seed-set kind (`train` / `eval`).
    pub kind: String,
    /// Resolved entries as a JSON array of `{line, seed}`.
    pub entries: serde_json::Value,
    /// How the seed list was produced, as JSON.
    pub origin: Option<serde_json::Value>,
    /// Generation spec (range/values/file) as JSON, when recorded.
    pub spec: Option<serde_json::Value>,
    /// Creation time, unix milliseconds.
    pub created_at: i64,
    /// Last mutation time, unix milliseconds.
    pub updated_at: i64,
}

const SEED_SET_COLUMNS: &str = "id, toolset, kind, entries, origin, spec, created_at, updated_at";

/// CRUD for [`SeedSetRecord`].
pub struct SeedSetRepo<'a> {
    db: &'a Database,
}

impl<'a> SeedSetRepo<'a> {
    pub(crate) fn new(db: &'a Database) -> Self {
        Self { db }
    }

    /// Inserts or replaces a seed set by id. Callers derive the id from
    /// content so re-defining the same set is idempotent.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] on failure.
    pub fn upsert(&self, record: &SeedSetRecord) -> Result<(), Error> {
        let now = now_unix_millis();
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "INSERT INTO seed_sets
             (id, toolset, kind, entries, origin, spec, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT(id) DO UPDATE SET
                 toolset = excluded.toolset,
                 kind = excluded.kind,
                 entries = excluded.entries,
                 origin = excluded.origin,
                 spec = excluded.spec,
                 updated_at = excluded.updated_at",
            params![
                record.id,
                record.toolset,
                record.kind,
                serde_json::to_string(&record.entries).map_err(to_sql_err)?,
                record
                    .origin
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()
                    .map_err(to_sql_err)?,
                record
                    .spec
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()
                    .map_err(to_sql_err)?,
                now,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Fetches a seed set by id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn get(&self, id: &str) -> Result<Option<SeedSetRecord>, Error> {
        self.db
            .conn()
            .query_row(
                &format!("SELECT {SEED_SET_COLUMNS} FROM seed_sets WHERE id = ?1"),
                [id],
                row_to_seed_set,
            )
            .optional()
            .map_err(Error::from)
    }

    /// Lists seed sets for a toolset, optionally filtered by kind
    /// (`None` lists all kinds), oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn list_by_toolset(
        &self,
        toolset: &str,
        kind: Option<&str>,
    ) -> Result<Vec<SeedSetRecord>, Error> {
        let mut stmt = self.db.conn().prepare(&format!(
            "SELECT {SEED_SET_COLUMNS} FROM seed_sets
             WHERE toolset = ?1 AND (?2 IS NULL OR kind = ?2)
             ORDER BY created_at, id"
        ))?;
        let rows = stmt
            .query_map(params![toolset, kind], row_to_seed_set)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

fn row_to_seed_set(row: &Row<'_>) -> rusqlite::Result<SeedSetRecord> {
    let entries_text: String = row.get(3)?;
    let entries: serde_json::Value =
        serde_json::from_str(&entries_text).unwrap_or(serde_json::Value::Null);
    let origin_text: Option<String> = row.get(4)?;
    let origin =
        origin_text.map(|text| serde_json::from_str(&text).unwrap_or(serde_json::Value::Null));
    let spec_text: Option<String> = row.get(5)?;
    let spec = spec_text.map(|text| serde_json::from_str(&text).unwrap_or(serde_json::Value::Null));
    Ok(SeedSetRecord {
        id: row.get(0)?,
        toolset: row.get(1)?,
        kind: row.get(2)?,
        entries,
        origin,
        spec,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

// ---------------------------------------------------------------------------
// Meta key-value (settings, retention markers, migration bookkeeping)
// ---------------------------------------------------------------------------

/// CRUD for the `meta` table: small durable key-value settings such as
/// retention cutoffs or last-backup markers.
pub struct MetaRepo<'a> {
    db: &'a Database,
}

impl<'a> MetaRepo<'a> {
    pub(crate) fn new(db: &'a Database) -> Self {
        Self { db }
    }

    /// Reads a meta value.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the query fails.
    pub fn get(&self, key: &str) -> Result<Option<String>, Error> {
        self.db
            .conn()
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()
            .map_err(Error::from)
    }

    /// Sets a meta value.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the write fails.
    pub fn set(&self, key: &str, value: &str) -> Result<(), Error> {
        let tx = self.db.immediate_transaction()?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn to_sql_err(err: serde_json::Error) -> Error {
    Error::Sqlite(rusqlite::Error::ToSqlConversionFailure(Box::new(err)))
}
