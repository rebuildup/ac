//! The persistence facade: one [`Store`] owns the [`Database`], the data
//! directory, and the event bus that connects the durable event log to
//! live subscribers.
//!
//! Open paths:
//!
//! - [`Store::open`] / [`Store::open_in_memory`]: explicit database file
//!   (tests, tooling).
//! - [`Store::open_project`]: project-local data directory via
//!   [`ProjectPaths`](crate::paths::ProjectPaths), directories created
//!   owner-only, migrations applied. This is the daemon's entry point.
//!
//! [`Store::backup_to`] is the backup/export seam: it checkpoints the WAL
//! and copies the database file. File artifacts under `files/` are already
//! plain files — exporting them is a directory copy, not a database
//! concern.

use std::path::{Path, PathBuf};

use crate::data::{Database, Error};
use crate::events::{EventBus, EventLog};
use crate::paths::{DataPaths, ProjectPaths};
use crate::repos::{
    CacheRepo, ExperimentRepo, FileRefRepo, JobRepo, MetaRepo, SeedSetRepo, SessionRepo,
    SubmissionRepo, ToolsetRepo, TrialRepo,
};

/// Persistent store: SQLite metadata + file source-of-truth + event log.
pub struct Store {
    db: Database,
    /// Database file path for file-backed stores; `None` for in-memory.
    db_path: Option<PathBuf>,
    /// Resolved data layout when opened via [`Store::open_project`].
    data_paths: Option<DataPaths>,
    bus: EventBus,
}

impl Store {
    /// Opens (or creates) the database at `path`. Does not run
    /// migrations; call [`Store::migrate`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] or [`Error::Io`] when the file cannot be
    /// opened or configured.
    pub fn open(path: &Path) -> Result<Self, Error> {
        Ok(Self {
            db: Database::open(path)?,
            db_path: Some(path.to_path_buf()),
            data_paths: None,
            bus: EventBus::default(),
        })
    }

    /// Opens (or creates) the database at `path` on a caller-shared
    /// [`EventBus`]. Does not run migrations; call [`Store::migrate`].
    ///
    /// Secondary connections opened this way publish their committed
    /// events to the same live subscribers as the primary store, so a
    /// daemon bridging the bus to its IPC event hub observes events
    /// written from worker threads (#504).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] or [`Error::Io`] when the file cannot be
    /// opened or configured.
    pub fn open_with_bus(path: &Path, bus: EventBus) -> Result<Self, Error> {
        Ok(Self {
            db: Database::open(path)?,
            db_path: Some(path.to_path_buf()),
            data_paths: None,
            bus,
        })
    }

    /// Opens the project-local data directory on a caller-shared
    /// [`EventBus`], applies migrations, and returns a ready store.
    /// Same contract as [`Store::open_project`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the data directory cannot be created, or
    /// the database cannot be opened/migrated.
    pub fn open_project_with_bus(project: &ProjectPaths, bus: EventBus) -> Result<Self, Error> {
        project.data.ensure_dir()?;
        let mut store = Self::open_with_bus(&project.data.database, bus)?;
        store.data_paths = Some(project.data.clone());
        store.migrate()?;
        Ok(store)
    }

    /// Opens an in-memory store for tests. Migrations still apply.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`] when the connection cannot be configured.
    pub fn open_in_memory() -> Result<Self, Error> {
        Ok(Self {
            db: Database::open_in_memory()?,
            db_path: None,
            data_paths: None,
            bus: EventBus::default(),
        })
    }

    /// Opens the project-local data directory, applies migrations, and
    /// returns a ready store.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the data directory cannot be created, or
    /// the database cannot be opened/migrated.
    pub fn open_project(project: &ProjectPaths) -> Result<Self, Error> {
        project.data.ensure_dir()?;
        let mut store = Self::open(&project.data.database)?;
        store.data_paths = Some(project.data.clone());
        store.migrate()?;
        Ok(store)
    }

    /// Applies pending schema migrations; see [`Database::migrate`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Migration`] or [`Error::Sqlite`] on failure.
    pub fn migrate(&mut self) -> Result<u32, Error> {
        self.db.migrate()
    }

    /// Shared database handle. Writes must go through
    /// [`Database::immediate_transaction`]; the repository accessors below
    /// already do.
    #[must_use]
    pub fn db(&self) -> &Database {
        &self.db
    }

    /// Resolved data layout, when opened via [`Store::open_project`].
    #[must_use]
    pub fn data_paths(&self) -> Option<&DataPaths> {
        self.data_paths.as_ref()
    }

    /// Path of the database file for file-backed stores.
    #[must_use]
    pub fn database_path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    /// Directory holding file source-of-truth artifacts, when the store
    /// was opened via [`Store::open_project`].
    #[must_use]
    pub fn files_dir(&self) -> Option<&Path> {
        self.data_paths.as_ref().map(|paths| paths.files.as_path())
    }

    /// Event log access: append, subscribe-after-seq queries, pruning.
    #[must_use]
    pub fn events(&self) -> EventLog<'_> {
        EventLog::new(&self.db, &self.bus)
    }

    /// A clone of this store's event bus. Secondary [`Store`]s opened on
    /// the same database should receive this bus via
    /// [`Store::open_with_bus`] so their appends reach the same live
    /// subscribers (#504).
    #[must_use]
    pub fn event_bus(&self) -> EventBus {
        self.bus.clone()
    }

    /// Session repository.
    #[must_use]
    pub fn sessions(&self) -> SessionRepo<'_> {
        SessionRepo::new(&self.db)
    }

    /// Submission intent/result repository.
    #[must_use]
    pub fn submissions(&self) -> SubmissionRepo<'_> {
        SubmissionRepo::new(&self.db)
    }

    /// Job repository.
    #[must_use]
    pub fn jobs(&self) -> JobRepo<'_> {
        JobRepo::new(&self.db)
    }

    /// Heuristic experiment repository.
    #[must_use]
    pub fn experiments(&self) -> ExperimentRepo<'_> {
        ExperimentRepo::new(&self.db)
    }

    /// Heuristic trial repository.
    #[must_use]
    pub fn trials(&self) -> TrialRepo<'_> {
        TrialRepo::new(&self.db)
    }

    /// Shared-cache metadata repository.
    #[must_use]
    pub fn cache(&self) -> CacheRepo<'_> {
        CacheRepo::new(&self.db)
    }

    /// File source-of-truth reference repository.
    #[must_use]
    pub fn file_refs(&self) -> FileRefRepo<'_> {
        FileRefRepo::new(&self.db)
    }

    /// Evaluation toolset provenance/lifecycle repository (H-01, #29).
    #[must_use]
    pub fn toolsets(&self) -> ToolsetRepo<'_> {
        ToolsetRepo::new(&self.db)
    }

    /// Heuristic seed-set repository (H-02, #30).
    #[must_use]
    pub fn seed_sets(&self) -> SeedSetRepo<'_> {
        SeedSetRepo::new(&self.db)
    }

    /// Meta key-value repository (settings, retention markers).
    #[must_use]
    pub fn meta(&self) -> MetaRepo<'_> {
        MetaRepo::new(&self.db)
    }

    /// Writes a consistent snapshot of the database to `dest`.
    ///
    /// Checkpoints the WAL first so the copied main file is complete, then
    /// copies it. This is the backup/export seam; file artifacts under
    /// `files/` travel separately as ordinary files.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] for in-memory stores or when the checkpoint
    /// or copy fails, [`Error::Sqlite`] when the checkpoint statement
    /// fails.
    pub fn backup_to(&self, dest: &Path) -> Result<(), Error> {
        let Some(src) = &self.db_path else {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "cannot back up an in-memory store",
            )));
        };
        self.db
            .conn()
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        std::fs::copy(src, dest)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repos::{ExperimentRecord, JobRecord, SessionRecord, SubmissionRecord, TrialRecord};

    fn migrated_store() -> Store {
        let mut store = Store::open_in_memory().expect("open in-memory store");
        store.migrate().expect("migrate");
        store
    }

    fn session(id: &str) -> SessionRecord {
        SessionRecord {
            id: id.to_owned(),
            kind: "heuristic".to_owned(),
            contest: Some("ahc001".to_owned()),
            division: Some("a".to_owned()),
            status: "active".to_owned(),
            practice: false,
            workspace_root: "/tmp/ws".to_owned(),
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn migrate_is_idempotent() {
        let mut store = Store::open_in_memory().expect("open");
        assert_eq!(store.migrate().expect("first"), 9);
        assert_eq!(store.migrate().expect("second"), 9);
    }

    #[test]
    fn session_roundtrip_and_status_update() {
        let store = migrated_store();
        store.sessions().insert(&session("s-1")).expect("insert");
        let got = store.sessions().get("s-1").expect("get").expect("present");
        assert_eq!(got.kind, "heuristic");
        assert_eq!(got.contest.as_deref(), Some("ahc001"));
        assert!(got.created_at > 0);
        assert_eq!(got.created_at, got.updated_at);

        store
            .sessions()
            .set_status("s-1", "finished")
            .expect("set_status");
        let got = store.sessions().get("s-1").expect("get").expect("present");
        assert_eq!(got.status, "finished");
        assert!(got.updated_at >= got.created_at);
        assert_eq!(
            store.sessions().list(Some("active")).expect("list").len(),
            0
        );
        assert_eq!(store.sessions().list(None).expect("list").len(), 1);
    }

    #[test]
    fn submission_lifecycle_fields_roundtrip() {
        let store = migrated_store();
        store
            .sessions()
            .insert(&session("s-1"))
            .expect("insert session");
        let record = SubmissionRecord {
            id: "sub-1".to_owned(),
            session_id: Some("s-1".to_owned()),
            unit_id: None,
            contest: Some("abc351".to_owned()),
            problem: Some("abc351_c".to_owned()),
            account: Some("user".to_owned()),
            division: None,
            language: "rust".to_owned(),
            language_id: Some("2".to_owned()),
            language_name: Some("Rust (1.70.0)".to_owned()),
            solution_ref: Some("sol-9".to_owned()),
            source_path: Some("/tmp/ws/main.rs".to_owned()),
            source_sha256: "ab".repeat(32),
            byte_length: 1234,
            state: "intent".to_owned(),
            verdict: None,
            official_id: None,
            attempted_at: None,
            attempt_count: 0,
            last_error: None,
            match_confidence: None,
            experiment_id: None,
            candidate: None,
            created_at: 0,
            updated_at: 0,
        };
        store.submissions().insert(&record).expect("insert");

        store
            .submissions()
            .set_state("sub-1", "unknown")
            .expect("set_state");
        store
            .submissions()
            .record_result("sub-1", "final", Some("AC"), Some("555"))
            .expect("record_result");

        let got = store
            .submissions()
            .get("sub-1")
            .expect("get")
            .expect("present");
        assert_eq!(got.state, "final");
        assert_eq!(got.verdict.as_deref(), Some("AC"));
        assert_eq!(got.official_id.as_deref(), Some("555"));
        assert_eq!(got.source_sha256, "ab".repeat(32));
        assert_eq!(got.byte_length, 1234);
        assert_eq!(
            store
                .submissions()
                .list_by_states(&["final"])
                .expect("list")
                .len(),
            1
        );
        assert_eq!(
            store
                .submissions()
                .list_by_states(&["intent"])
                .expect("list")
                .len(),
            0
        );
    }

    #[test]
    fn job_lifecycle_and_unfinished_listing() {
        let store = migrated_store();
        let job = JobRecord {
            id: "j-1".to_owned(),
            kind: "evaluate".to_owned(),
            session_id: None,
            status: "queued".to_owned(),
            progress: None,
            cancel_requested: false,
            detail: Some(serde_json::json!({"trials": 42})),
            created_at: 0,
            updated_at: 0,
            finished_at: None,
        };
        store.jobs().insert(&job).expect("insert");
        assert_eq!(store.jobs().list_unfinished().expect("list").len(), 1);

        store.jobs().request_cancel("j-1").expect("cancel");
        let got = store.jobs().get("j-1").expect("get").expect("present");
        assert!(got.cancel_requested);

        store
            .jobs()
            .finish("j-1", "cancelled", Some(0.5))
            .expect("finish");
        let got = store.jobs().get("j-1").expect("get").expect("present");
        assert_eq!(got.status, "cancelled");
        assert!(got.finished_at.is_some());
        assert_eq!(got.detail, Some(serde_json::json!({"trials": 42})));
        assert_eq!(store.jobs().list_unfinished().expect("list").len(), 0);
    }

    #[test]
    fn experiment_and_trial_roundtrip() {
        let store = migrated_store();
        let experiment = ExperimentRecord {
            id: "exp-1".to_owned(),
            session_id: None,
            problem: "ahc001_a".to_owned(),
            toolset: "toolset-v1".to_owned(),
            seed_set: "seeds-1".to_owned(),
            candidates: vec!["cand-a".to_owned(), "cand-b".to_owned()],
            status: "running".to_owned(),
            created_at: 0,
            finished_at: None,
            detail: Some(serde_json::json!({"format": 1, "pins": []})),
            promoted_candidate: None,
        };
        store.experiments().insert(&experiment).expect("insert exp");
        store
            .jobs()
            .insert(&JobRecord {
                id: "j-t".to_owned(),
                kind: "evaluate".to_owned(),
                session_id: None,
                status: "running".to_owned(),
                progress: None,
                cancel_requested: false,
                detail: None,
                created_at: 0,
                updated_at: 0,
                finished_at: None,
            })
            .expect("insert job");

        let trial = TrialRecord {
            id: "tr-1".to_owned(),
            experiment_id: "exp-1".to_owned(),
            candidate: "cand-a".to_owned(),
            seed: "42".to_owned(),
            seed_line: Some(7),
            status: "pending".to_owned(),
            score: None,
            failure: None,
            failure_detail: None,
            job_id: None,
            duration_ms: None,
            started_at: None,
            finished_at: None,
            detail: None,
        };
        store.trials().insert(&trial).expect("insert trial");
        // Same (experiment, candidate, seed) must not duplicate.
        assert!(store.trials().insert(&trial).is_err());

        store.trials().mark_running("tr-1", "j-t").expect("running");
        store
            .trials()
            .record_outcome("tr-1", "completed", Some(12345), None, None, Some(900))
            .expect("outcome");

        let got = store.trials().get("tr-1").expect("get").expect("present");
        assert_eq!(got.status, "completed");
        assert_eq!(got.score, Some(12345));
        assert_eq!(got.job_id.as_deref(), Some("j-t"));
        assert_eq!(got.duration_ms, Some(900));
        assert!(got.finished_at.is_some());

        let exp = store
            .experiments()
            .get("exp-1")
            .expect("get")
            .expect("present");
        assert_eq!(
            exp.candidates,
            vec!["cand-a".to_owned(), "cand-b".to_owned()]
        );
        assert_eq!(
            store
                .trials()
                .list_by_experiment("exp-1")
                .expect("list")
                .len(),
            1
        );

        store
            .experiments()
            .finish("exp-1", "completed")
            .expect("finish");
        let exp = store
            .experiments()
            .get("exp-1")
            .expect("get")
            .expect("present");
        assert!(exp.finished_at.is_some());
    }

    #[test]
    fn detail_columns_roundtrip_and_replace() {
        let store = migrated_store();
        store
            .experiments()
            .insert(&ExperimentRecord {
                id: "exp-d".to_owned(),
                session_id: None,
                problem: "p".to_owned(),
                toolset: "t".to_owned(),
                seed_set: "s".to_owned(),
                candidates: vec![],
                status: "planned".to_owned(),
                created_at: 0,
                finished_at: None,
                detail: Some(serde_json::json!({"format": 1, "pins": []})),
                promoted_candidate: None,
            })
            .expect("insert exp");
        store
            .trials()
            .insert(&TrialRecord {
                id: "tr-d".to_owned(),
                experiment_id: "exp-d".to_owned(),
                candidate: "c".to_owned(),
                seed: "1".to_owned(),
                seed_line: None,
                status: "completed".to_owned(),
                score: Some(7),
                failure: None,
                failure_detail: None,
                job_id: None,
                duration_ms: None,
                started_at: None,
                finished_at: None,
                detail: None,
            })
            .expect("insert trial");

        // detail round-trips and is replaceable/clearable (schema v6).
        let exp = store
            .experiments()
            .get("exp-d")
            .expect("get")
            .expect("present");
        assert_eq!(
            exp.detail,
            Some(serde_json::json!({"format": 1, "pins": []}))
        );
        store
            .experiments()
            .set_detail("exp-d", Some(&serde_json::json!({"format": 1, "v": 2})))
            .expect("set_detail");
        store
            .experiments()
            .set_detail("exp-d", None)
            .expect("clear_detail");
        let exp = store
            .experiments()
            .get("exp-d")
            .expect("get")
            .expect("present");
        assert_eq!(exp.detail, None);

        store
            .trials()
            .set_detail("tr-d", Some(&serde_json::json!({"artifacts_pruned": true})))
            .expect("trial set_detail");
        let tr = store.trials().get("tr-d").expect("get").expect("present");
        assert_eq!(
            tr.detail,
            Some(serde_json::json!({"artifacts_pruned": true}))
        );
        // Score and status are untouched by detail updates.
        assert_eq!(tr.score, Some(7));
        assert_eq!(tr.status, "completed");
    }

    #[test]
    fn cache_upsert_expiry_and_meta() {
        let store = migrated_store();
        let entry = crate::repos::CacheEntry {
            key: "problems/abc351".to_owned(),
            url: "https://atcoder.jp/contests/abc351/tasks/abc351_c".to_owned(),
            fetched_at: 1000,
            content_hash: Some("ff".repeat(32)),
            ttl_ms: Some(60_000),
            expires_at: Some(61_000),
            file_path: Some("/tmp/cache/abc351_c.html".to_owned()),
            created_at: 0,
            updated_at: 0,
        };
        store.cache().upsert(&entry).expect("upsert");
        let got = store
            .cache()
            .get("problems/abc351")
            .expect("get")
            .expect("present");
        assert_eq!(got.fetched_at, 1000);
        assert_eq!(got.expires_at, Some(61_000));

        // Not yet expired.
        assert_eq!(store.cache().delete_expired(30_000).expect("sweep"), 0);
        // Expired.
        assert_eq!(store.cache().delete_expired(61_000).expect("sweep"), 1);
        assert!(store.cache().get("problems/abc351").expect("get").is_none());

        store.meta().set("retention.days", "30").expect("set");
        assert_eq!(
            store.meta().get("retention.days").expect("get").as_deref(),
            Some("30")
        );
    }

    #[test]
    fn file_ref_register_and_verify() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("main.rs");
        std::fs::write(&file, b"fn main() {}").expect("write");

        let store = migrated_store();
        let record = store
            .file_refs()
            .register(&file, "source")
            .expect("register");
        assert_eq!(record.byte_length, 12);
        assert_eq!(record.sha256.len(), 64);

        assert_eq!(store.file_refs().verify(&file).expect("verify"), Some(true));
        std::fs::write(&file, b"fn main() { /* drift */ }").expect("rewrite");
        assert_eq!(
            store.file_refs().verify(&file).expect("verify"),
            Some(false)
        );
        assert_eq!(
            store
                .file_refs()
                .verify(&dir.path().join("missing.rs"))
                .expect("verify"),
            None
        );
    }

    #[test]
    fn toolset_upsert_and_status_transitions() {
        let store = migrated_store();
        let record = |status: &str| crate::repos::ToolsetRecord {
            id: "ahc999_a-deadbeefcafe".to_owned(),
            contest: "ahc999".to_owned(),
            problem: "ahc999_a".to_owned(),
            protocol: "interactive".to_owned(),
            score_direction: "max".to_owned(),
            score_kind: "absolute".to_owned(),
            tools: serde_json::json!(["Generator", "Tester", "Visualizer"]),
            source_url: "https://img.atcoder.jp/ahc999/x.zip".to_owned(),
            archive_sha256: "ab".repeat(32),
            seeds_version: Some("seeds-0123456789ab".to_owned()),
            toolchain: Some(serde_json::json!({"rustc_version": "rustc 1.100.0"})),
            status: status.to_owned(),
            failure: None,
            failure_detail: None,
            install_root: Some("/data/files/toolsets/ahc999_a-deadbeefcafe".to_owned()),
            config: Some(serde_json::json!({"time_limit_ms": 2000})),
            fetched_at: Some(1234),
            created_at: 0,
            updated_at: 0,
        };

        store
            .toolsets()
            .insert(&record("acquiring"))
            .expect("insert");
        let got = store
            .toolsets()
            .get("ahc999_a-deadbeefcafe")
            .expect("get")
            .expect("present");
        assert_eq!(got.status, "acquiring");
        assert_eq!(
            got.tools,
            serde_json::json!(["Generator", "Tester", "Visualizer"])
        );
        assert_eq!(got.fetched_at, Some(1234));
        assert_eq!(got.config, Some(serde_json::json!({"time_limit_ms": 2000})));

        // Upsert refreshes provenance for the same content-derived id.
        let mut updated = record("ready");
        updated.archive_sha256 = "cd".repeat(32);
        store.toolsets().upsert(&updated).expect("upsert");
        let got = store
            .toolsets()
            .get("ahc999_a-deadbeefcafe")
            .expect("get")
            .expect("present");
        assert_eq!(got.status, "ready");
        assert_eq!(got.archive_sha256, "cd".repeat(32));

        store
            .toolsets()
            .set_status(
                "ahc999_a-deadbeefcafe",
                "failed",
                Some("build"),
                Some("cargo failed"),
            )
            .expect("set_status");
        let got = store
            .toolsets()
            .get("ahc999_a-deadbeefcafe")
            .expect("get")
            .expect("present");
        assert_eq!(got.status, "failed");
        assert_eq!(got.failure.as_deref(), Some("build"));
        assert_eq!(got.failure_detail.as_deref(), Some("cargo failed"));

        assert_eq!(
            store
                .toolsets()
                .list_by_contest(Some("ahc999"))
                .expect("list")
                .len(),
            1
        );
        assert_eq!(
            store
                .toolsets()
                .list_by_contest(Some("ahc001"))
                .expect("list"),
            [] as [crate::repos::ToolsetRecord; 0]
        );
    }

    #[test]
    fn event_log_orders_and_notifies() {
        let store = migrated_store();
        let rx = store.events().subscribe();

        let e1 = store
            .events()
            .append("session.created", serde_json::json!({"id": "s-1"}))
            .expect("append");
        let e2 = store
            .events()
            .append("job.finished", serde_json::json!({"id": "j-1"}))
            .expect("append");
        assert!(e2.seq > e1.seq);

        // Subscriber saw both committed events in order.
        assert_eq!(rx.recv().expect("recv").seq, e1.seq);
        assert_eq!(rx.recv().expect("recv").seq, e2.seq);

        // Subscribe-after-seq replay.
        let replay = store.events().after(e1.seq, 10).expect("after");
        assert_eq!(replay.len(), 1);
        assert_eq!(replay[0].kind, "job.finished");
        assert_eq!(store.events().latest_seq().expect("latest"), e2.seq);
        assert_eq!(store.events().after(e2.seq, 10).expect("after").len(), 0);
    }

    #[test]
    fn event_prune_before_drops_old_entries() {
        let store = migrated_store();
        let a = store
            .events()
            .append("a", serde_json::json!(null))
            .expect("append");
        let b = store
            .events()
            .append("b", serde_json::json!(null))
            .expect("append");
        let removed = store.events().prune_before(b.seq).expect("prune");
        assert_eq!(removed, 1);
        let remaining = store.events().after(0, 10).expect("after");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].seq, b.seq);
        assert!(a.seq < b.seq);
    }

    #[test]
    fn restart_recovery_restores_state() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.db");

        {
            let mut store = Store::open(&path).expect("open");
            store.migrate().expect("migrate");
            store.sessions().insert(&session("s-1")).expect("insert");
            store
                .events()
                .append("session.created", serde_json::json!({"id": "s-1"}))
                .expect("append");
        }

        let mut store = Store::open(&path).expect("reopen");
        store.migrate().expect("migrate again");
        let got = store.sessions().get("s-1").expect("get").expect("present");
        assert_eq!(got.kind, "heuristic");
        let events = store.events().after(0, 10).expect("after");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "session.created");
    }

    #[test]
    fn concurrent_writers_serialize_without_loss() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.db");

        // Pre-create schema so every writer only reads user_version = 1.
        {
            let mut store = Store::open(&path).expect("open");
            store.migrate().expect("migrate");
        }

        let workers: Vec<_> = (0..4)
            .map(|n| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let mut store = Store::open(&path).expect("open");
                    store.migrate().expect("migrate");
                    for i in 0..25 {
                        store.meta().set(&format!("w{n}-{i}"), "1").expect("set");
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().expect("join");
        }

        let store = Store::open(&path).expect("reopen");
        let mut stmt = store
            .db()
            .conn()
            .prepare("SELECT COUNT(*) FROM meta WHERE key LIKE 'w%'")
            .expect("prepare");
        let count: i64 = stmt.query_row([], |row| row.get(0)).expect("count");
        assert_eq!(count, 4 * 25);
    }

    #[test]
    fn backup_produces_readable_snapshot() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("state.db");
        let backup_path = dir.path().join("backup.db");

        let mut store = Store::open(&db_path).expect("open");
        store.migrate().expect("migrate");
        store.sessions().insert(&session("s-1")).expect("insert");
        store.backup_to(&backup_path).expect("backup");

        let restored = Store::open(&backup_path).expect("open backup");
        let got = restored
            .sessions()
            .get("s-1")
            .expect("get")
            .expect("present");
        assert_eq!(got.id, "s-1");

        // In-memory stores cannot be file-backed-up.
        let memory = migrated_store();
        assert!(memory.backup_to(&dir.path().join("nope.db")).is_err());
    }
}
