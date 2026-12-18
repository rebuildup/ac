//! Daemon-side test runs for save-triggered automatic testing (#500).
//!
//! The save watcher submits one [`TestRun`] per stable source
//! generation; the worker drives the same [`crate::testrun::run_tests`]
//! pipeline explicit `algorithm.test` calls use, only with
//! [`JobClass::Bulk`] scheduling and `automatic` reporting. Runs are
//! keyed by a generation digest (source + case set + effective
//! settings + profile + statement hash) so a repeated save, a manual
//! `ac test` for identical conditions, and a watcher rescan all
//! converge on one run instead of duplicating compute.
//!
//! This mirrors [`crate::analyze_run`]: an in-memory registry keyed by
//! run id, one thread per run, `algorithm.test.status` read-back, and
//! spilled report documents under `<data>/test-reports/` so terminal
//! retention costs metadata rather than report bytes. Run ids are
//! daemon-lifetime scoped; [`TestRuns::report_completed`] lets a
//! watcher prove a recorded generation finished even when the
//! registering daemon instance is gone.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use ac_services::jobs::{JobClass, JobManager};
use ac_session::session::SessionId;
use serde_json::{Value, json};

use crate::execution::events::RunEvents;
use crate::execution::testrun::{self, TestDeps, TestRequest};
use crate::judge_profile::ResolvedProfile;

/// What queued the run. Automatic runs come from the save watcher;
/// manual entries are completed `algorithm.test` executions registered
/// so identical conditions deduplicate instead of recomputing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestTrigger {
    /// Save watcher (`automatic: true`, `JobClass::Bulk`).
    Save,
    /// Explicit `algorithm.test` completion recorded for dedup.
    Manual,
}

impl TestTrigger {
    fn as_str(self) -> &'static str {
        match self {
            Self::Save => "save",
            Self::Manual => "manual",
        }
    }
}

/// Resolved inputs for one test run. Everything the worker needs is
/// captured at submit time so the run survives state-lock release and
/// later config edits cannot rewrite history.
#[derive(Clone)]
pub struct TestRunSpec {
    /// Owning session id (report provenance); `None` for sessionless
    /// work units (#504).
    pub session: Option<SessionId>,
    /// Sessionless work-unit problem target (#504); the unit root is
    /// also [`Self::workspace_root`] in that case.
    pub unit: Option<crate::testrun::UnitProblem>,
    /// Workspace directory name of the problem.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Absolute problem directory.
    pub problem_dir: PathBuf,
    /// Session workspace root.
    pub workspace_root: PathBuf,
    /// Bound contest slug, when any.
    pub contest: Option<String>,
    /// Subject path hint carried by the resolved target.
    pub subject: Option<PathBuf>,
    /// Generation key this run satisfies (see
    /// [`crate::auto_prepare::test_generation_key`]).
    pub generation: String,
    /// Queueing trigger.
    pub trigger: TestTrigger,
    /// Job manager executing compile and case processes.
    pub jobs: Arc<JobManager>,
    /// Resolved judge profile.
    pub profile: ResolvedProfile,
    /// Client-supplied request id (#529): lets `algorithm.test.state`
    /// associate progress/cancel with exactly this invocation's run
    /// instead of a generation-matched one. `None` for watcher runs.
    pub request_id: Option<String>,
    /// Shared cargo build gate (#529); `None` disables gate ordering.
    pub cargo_gates: Option<Arc<crate::execution::cargo_gate::CargoGates>>,
}

/// Errors surfaced by the run registry.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// No run exists for the requested id.
    #[error("test run not found: {0}")]
    NotFound(String),
    /// The request is well-formed but cannot be served.
    #[error("{0}")]
    InvalidRequest(String),
    /// Internal failure (poisoned lock, report encoding).
    #[error("test run failure: {0}")]
    Internal(String),
}

/// Lifecycle phase of one test run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunPhase {
    /// The worker thread is driving compile + cases.
    Running,
    /// The report was produced.
    Finished,
    /// The pipeline returned an error (bad target, compile failure,
    /// job manager failure, …).
    Failed,
    /// A newer source generation superseded this run before it
    /// settled. Distinct from `Cancelled`: the run was replaced by
    /// design, not stopped by a user.
    Superseded,
    /// Cancellation was requested; the worker may still settle late.
    Cancelled,
}

impl RunPhase {
    /// Stable phase name for status payloads.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Superseded => "superseded",
            Self::Cancelled => "cancelled",
        }
    }

    /// Whether the phase is terminal (anything but `Running`).
    #[must_use]
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// Serialized form of a settled run's report. See
/// [`crate::analyze_run`] for the spill rationale (#426).
#[derive(Clone)]
enum ReportPayload {
    /// Canonical `TestReport` JSON text held in memory.
    Json(Arc<str>),
    /// Canonical JSON spilled to `path`; `len` is its byte length.
    File { path: PathBuf, len: u64 },
    /// The report could not be serialized.
    EncodeError(String),
}

/// One orchestrated test run.
pub struct TestRun {
    id: String,
    spec: TestRunSpec,
    phase: Mutex<RunPhase>,
    error: Mutex<Option<String>>,
    result: Mutex<Option<ReportPayload>>,
    report_dir: Option<PathBuf>,
    started_at: SystemTime,
    /// Latest pipeline stage label reported through
    /// [`crate::testrun::TestDeps::progress`] (#527); surfaced by
    /// `algorithm.test.status` so clients can show what a long run is
    /// doing instead of sitting silent.
    stage: Mutex<String>,
    /// Lifecycle event sink (#504); disabled in tests.
    events: RunEvents,
    /// Set when a manual request attaches to this watcher run (#529):
    /// future gate/job scheduling treats it as `Normal`, not `Bulk`.
    promoted: std::sync::atomic::AtomicBool,
}

impl TestRun {
    /// The run id returned to clients.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Generation key this run satisfies.
    #[must_use]
    pub fn generation(&self) -> &str {
        &self.spec.generation
    }

    /// Problem directory this run targets.
    #[must_use]
    pub fn problem_dir(&self) -> &Path {
        &self.spec.problem_dir
    }

    /// Locks the phase for a terminal transition; `None` when the run
    /// already settled (first terminal writer wins).
    fn phase_guard(&self) -> Option<std::sync::MutexGuard<'_, RunPhase>> {
        let phase = self
            .phase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if phase.is_terminal() {
            return None;
        }
        Some(phase)
    }

    /// Marks the run `superseded`: a newer generation was queued for
    /// the same problem. A worker that settles later still stores its
    /// report as retrievable evidence but cannot resurrect the phase.
    pub fn settle_superseded(&self) {
        if let Some(mut phase) = self.phase_guard() {
            *phase = RunPhase::Superseded;
            self.set_stage("superseded");
            drop(phase);
            self.emit_lifecycle("superseded");
        }
    }

    /// Cancellation request: settles `cancelled` immediately. The
    /// worker's late report is still stored for evidence but cannot
    /// change the phase; in-flight job processes are not killed (the
    /// job manager owns their lifecycle).
    pub fn settle_cancelled(&self) {
        if let Some(mut phase) = self.phase_guard() {
            *phase = RunPhase::Cancelled;
            self.set_stage("cancelled");
            drop(phase);
            self.emit_lifecycle("cancelled");
        }
    }

    /// Worker outcome on success: stores the serialized report
    /// unconditionally, then settles `finished` only while `running`.
    pub fn complete(&self, report: &crate::testrun::TestReport) {
        self.settle_finished(report);
    }

    /// Settles the run `failed` with `error` while still `running`.
    pub fn fail(&self, error: String) {
        self.settle_failed(error);
    }

    fn settle_finished(&self, report: &crate::testrun::TestReport) {
        let payload = match serde_json::to_string(report) {
            Ok(json) => match &self.report_dir {
                Some(dir) => match spill_report(dir, &self.id, &json) {
                    Some((path, len)) => ReportPayload::File { path, len },
                    None => ReportPayload::Json(Arc::from(json)),
                },
                None => ReportPayload::Json(Arc::from(json)),
            },
            Err(err) => ReportPayload::EncodeError(format!("cannot encode report: {err}")),
        };
        *self
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(payload);
        if let Some(mut phase) = self.phase_guard() {
            *phase = RunPhase::Finished;
            self.set_stage("finished");
            drop(phase);
            self.emit_lifecycle("finished");
        }
    }

    /// Worker outcome on error.
    fn settle_failed(&self, error: String) {
        if let Some(mut phase) = self.phase_guard() {
            *phase = RunPhase::Failed;
            self.set_stage("failed");
            self.emit_lifecycle_with("failed", Some(&error));
            *self
                .error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(error);
            drop(phase);
        }
    }

    /// Emits `test.run.<kind>` with the run's identity fields (#504).
    /// Best-effort and lock-free: the sink swallows store errors.
    fn emit_lifecycle(&self, kind: &str) {
        self.emit_lifecycle_with(kind, None);
    }

    fn emit_lifecycle_with(&self, kind: &str, error: Option<&str>) {
        self.events.emit(
            format!("test.run.{kind}"),
            json!({
                "run": self.id,
                "problem": self.spec.problem,
                "task": self.spec.task,
                "generation": self.spec.generation,
                "trigger": self.spec.trigger.as_str(),
                "phase": kind,
                "error": error,
            }),
        );
    }

    /// Records the pipeline's current stage label (#527).
    /// Marks the run as claimed by a live manual request (#529): its
    /// scheduling class rises from `Bulk` to `Normal` and gate waits
    /// observe the promotion.
    pub fn promote(&self) {
        self.promoted
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn set_stage(&self, stage: &str) {
        stage.clone_into(
            &mut self
                .stage
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }

    /// Latest stage label; `"starting"` until the worker reports one.
    #[must_use]
    pub fn stage(&self) -> String {
        self.stage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Point-in-time `(phase, error)` for status payloads and for the
    /// manual dedup attach path.
    #[must_use]
    pub fn snapshot(&self) -> (RunPhase, Option<String>) {
        let phase = *self
            .phase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let error = self
            .error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        (phase, error)
    }

    fn is_active(&self) -> bool {
        *self
            .phase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            == RunPhase::Running
    }

    /// Waits for a terminal phase, polling at [`WAIT_POLL`]. Returns
    /// `true` when the run settled within `timeout`.
    pub fn wait_terminal(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if self
                .phase
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_terminal()
            {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(WAIT_POLL);
        }
    }
}

const WAIT_POLL: std::time::Duration = std::time::Duration::from_millis(25);

/// Largest serialized report `algorithm.test.status` inlines under
/// `report`; larger reports are paged through
/// [`crate::proto::ALGORITHM_TEST_REPORT`] like `source.analyze`.
const STATUS_INLINE_REPORT_LIMIT: usize = ac_ipc::protocol::MAX_FRAME_SIZE / 2;

/// Default and maximum page size for `algorithm.test.report`.
const REPORT_CHUNK_BYTES: usize = ac_ipc::protocol::MAX_FRAME_SIZE / 4;

/// Spilled `test-*.json` reports retained across daemon restarts
/// (#516): enough for generation-history revisits while keeping the
/// report dir bounded.
const REPORT_SWEEP_KEEP: usize = 64;

/// Live run registry keyed by run id.
pub struct TestRuns {
    inner: Mutex<HashMap<String, Arc<TestRun>>>,
    /// Directory finished reports spill into; `None` retains report
    /// JSON in memory (tests).
    report_dir: Option<PathBuf>,
    /// Lifecycle event sink shared by every run this registry creates
    /// (#504); disabled by default.
    events: RunEvents,
}

impl Default for TestRuns {
    fn default() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            report_dir: None,
            events: RunEvents::default(),
        }
    }
}

impl crate::execution::testrun::RunControl for TestRun {
    fn terminal(&self) -> bool {
        !matches!(
            *self
                .phase
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            RunPhase::Running
        )
    }

    fn job_class(&self, base: JobClass) -> JobClass {
        if self.promoted.load(std::sync::atomic::Ordering::Relaxed) && base == JobClass::Bulk {
            JobClass::Normal
        } else {
            base
        }
    }
}

impl TestRuns {
    /// Production registry: reports spill under
    /// `<data>/test-reports/` (#426 pattern). Startup sweeps drop
    /// in-flight tmp files and reports past the keep bound; retained
    /// reports re-serve generation-matched revisits after a restart
    /// (#516).
    #[must_use]
    pub fn production() -> Self {
        let runs = Self {
            report_dir: default_report_dir(),
            ..Self::default()
        };
        runs.sweep_report_dir();
        runs
    }

    fn report_dir(&self) -> Option<PathBuf> {
        self.report_dir.clone()
    }

    /// Startup sweep (#516): in-flight `.tmp` spill files are always
    /// orphans, but finished `test-*.json` reports are *kept* — up to
    /// [`REPORT_SWEEP_KEEP`] newest by mtime — because generation
    /// history in `automation.json` can still reference them for
    /// re-presentation after a restart. Older reports are dropped so
    /// the directory stays bounded.
    fn sweep_report_dir(&self) {
        let Some(dir) = &self.report_dir else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut reports: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let extension = Path::new(name).extension().and_then(|ext| ext.to_str());
            if name.starts_with(".test-") && extension == Some("tmp") {
                let _ = std::fs::remove_file(entry.path());
                continue;
            }
            if name.starts_with("test-") && extension == Some("json") {
                let modified = entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                reports.push((entry.path(), modified));
            }
        }
        // Newest first; everything past the keep bound is an orphan.
        reports.sort_by_key(|entry| std::cmp::Reverse(entry.1));
        for (path, _) in reports.into_iter().skip(REPORT_SWEEP_KEEP) {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Returns the run registered for `id`, if any.
    pub fn get(&self, id: &str) -> Option<Arc<TestRun>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    /// Finds a run satisfying `generation` for `problem_dir`, in any
    /// phase — the dedup attach point for watcher scans and manual
    /// `algorithm.test`.
    pub fn find(&self, problem_dir: &Path, generation: &str) -> Option<Arc<TestRun>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .find(|run| run.problem_dir() == problem_dir && run.generation() == generation)
            .cloned()
    }

    /// Latest run queued for `problem_dir` regardless of generation —
    /// the supersede candidate when a newer save arrives.
    pub fn latest_for_problem(&self, problem_dir: &Path) -> Option<Arc<TestRun>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|run| run.problem_dir() == problem_dir)
            .max_by_key(|run| run.started_at)
            .cloned()
    }

    /// Number of save-triggered runs still `Running`. The watcher caps
    /// concurrent automatic executions at one (local-first.md §6), so
    /// manual `register`ed runs — which share the registry for dedup —
    /// deliberately do not count against the gate.
    pub fn active_automatic_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|run| run.spec.trigger == TestTrigger::Save && run.is_active())
            .count()
    }

    /// Spilled report location and byte length for `run_id`, when the
    /// report dir holds `<run_id>.json`. Run ids do not survive a
    /// daemon restart, but the files do — this is the cross-restart
    /// re-presentation path for generation-matched revisits (#516).
    #[must_use]
    pub fn spilled_report(&self, run_id: &str) -> Option<(PathBuf, u64)> {
        let dir = self.report_dir.as_ref()?;
        let path = dir.join(format!("{run_id}.json"));
        let meta = std::fs::metadata(&path).ok()?;
        meta.is_file().then_some((path, meta.len()))
    }

    /// Whether a finished report for `run_id` was spilled to the
    /// report dir — proves a recorded generation completed even when
    /// the registering daemon instance is gone (same contract as
    /// [`crate::analyze_run::AnalyzeRuns::report_completed`]).
    #[must_use]
    pub fn report_completed(&self, run_id: &str) -> bool {
        self.spilled_report(run_id).is_some()
    }

    /// Attaches the daemon's lifecycle event sink (#504). Consumes and
    /// returns `self` so call sites chain it onto the constructor.
    #[must_use]
    pub fn with_events(mut self, events: RunEvents) -> Self {
        self.events = events;
        self
    }

    /// Test seam: pins the spill directory without the production
    /// startup sweep.
    #[cfg(test)]
    #[must_use]
    pub fn with_report_dir(mut self, dir: PathBuf) -> Self {
        self.report_dir = Some(dir);
        self
    }

    fn events(&self) -> RunEvents {
        self.events.clone()
    }

    fn insert(&self, run: Arc<TestRun>) {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(run.id.clone(), run);
    }

    /// Registers a run without spawning a worker. The manual
    /// `algorithm.test` path drives the pipeline itself and settles
    /// the entry via [`TestRun::complete`]/[`TestRun::fail`], so the
    /// save watcher and duplicate requests dedup onto in-flight manual
    /// work exactly like save-triggered runs (#500).
    /// Finds a `running` run registered by a manual request carrying
    /// `request_id` (#529).
    pub fn find_by_request(&self, request_id: &str) -> Option<Arc<TestRun>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .find(|run| {
                matches!(
                    *run.phase
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                    RunPhase::Running
                ) && run.spec.request_id.as_deref() == Some(request_id)
            })
            .cloned()
    }

    pub fn register(&self, spec: TestRunSpec) -> Arc<TestRun> {
        let run = Arc::new(TestRun {
            id: generate_run_id(),
            promoted: std::sync::atomic::AtomicBool::new(false),
            spec,
            phase: Mutex::new(RunPhase::Running),
            error: Mutex::new(None),
            result: Mutex::new(None),
            report_dir: self.report_dir(),
            started_at: SystemTime::now(),
            stage: Mutex::new("starting".to_owned()),
            events: self.events(),
        });
        self.insert(run.clone());
        run.emit_lifecycle("started");
        run
    }
}

/// `<project>/.ac/test-reports/` — sibling of `analyze-reports/`.
/// `None` when the project cannot be resolved; callers then retain
/// reports in memory.
fn default_report_dir() -> Option<PathBuf> {
    ac_services::paths::ProjectPaths::resolve_current()
        .ok()
        .map(|project| project.data.dir.join("test-reports"))
}

/// Writes `json` to `<dir>/<run_id>.json` atomically. `None` on any IO
/// failure — the caller falls back to in-memory retention.
fn spill_report(dir: &Path, run_id: &str, json: &str) -> Option<(PathBuf, u64)> {
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!("{run_id}.json"));
    let tmp = dir.join(format!(".{run_id}.tmp"));
    std::fs::write(&tmp, json).ok()?;
    std::fs::rename(&tmp, &path).ok()?;
    Some((path, u64::try_from(json.len()).unwrap_or(u64::MAX)))
}

/// Generates a run id; same timestamp/pid/counter scheme as
/// [`crate::analyze_run`] so ids are unique across submissions and
/// daemon restarts on the host.
fn generate_run_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("test-{nanos:x}-{:x}-{count:x}", std::process::id())
}

/// Registers `spec` as a new save-triggered run and spawns its worker
/// thread. Returns the run (its [`TestRun::id`] is the submit
/// response's `run` field).
#[must_use]
pub fn spawn(runs: &TestRuns, spec: TestRunSpec) -> Arc<TestRun> {
    const WORKER_STACK_SIZE: usize = 64 * 1024 * 1024;
    let run = Arc::new(TestRun {
        id: generate_run_id(),
        spec,
        phase: Mutex::new(RunPhase::Running),
        error: Mutex::new(None),
        result: Mutex::new(None),
        report_dir: runs.report_dir(),
        started_at: SystemTime::now(),
        stage: Mutex::new("starting".to_owned()),
        events: runs.events(),
        promoted: std::sync::atomic::AtomicBool::new(false),
    });
    runs.insert(Arc::clone(&run));
    run.emit_lifecycle("started");

    let worker = Arc::clone(&run);
    if let Err(e) = std::thread::Builder::new()
        .name("ac-test".to_owned())
        .stack_size(WORKER_STACK_SIZE)
        .spawn(move || drive(&worker))
    {
        run.settle_failed(format!("failed to spawn test worker: {e}"));
        return run;
    }
    run
}

/// Worker thread body: drive the shared test pipeline under
/// `catch_unwind` so a panic still settles the run `failed` instead of
/// stranding it `running` forever. Automatic runs always use the
/// default case set (persisted cases only — no live statement fetch),
/// no filters, no ad-hoc input, and `JobClass::Bulk` so foreground work
/// preempts. Keeping the worker offline-local also keeps `TestRunSpec`
/// free of non-`Send`/`Sync` cache handles.
fn drive(run: &TestRun) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let spec = &run.spec;
        let deps = TestDeps {
            jobs: &spec.jobs,
            problems: None,
            cache: None,
            profile: spec.profile.clone(),
            run_case: None,
            job_class: JobClass::Bulk,
            progress: Some(&|stage| run.set_stage(stage)),
            cargo_gates: spec.cargo_gates.as_deref(),
            control: Some(run),
        };
        let request = TestRequest {
            session: spec.session.clone(),
            workspace_root: spec.workspace_root.clone(),
            unit: spec.unit.clone(),
            contest: spec.contest.clone(),
            subject: spec.subject.clone(),
            problem: Some(spec.problem.clone()),
            case_filter: Vec::new(),
            include_samples: true,
            ad_hoc: None,
            comparator: None,
            release: false,
            language: None,
            profile: None,
            timeout: None,
            memory_bytes: None,
            automatic: true,
            offline: false,
        };
        testrun::run_tests(&deps, &request)
    }));
    match outcome {
        Ok(Ok(report)) => run.settle_finished(&report),
        Ok(Err(err)) => run.settle_failed(err.to_string()),
        Err(_) => run.settle_failed("test worker panicked".to_owned()),
    }
}

/// Builds the `algorithm.test.status` payload: run id, lifecycle
/// phase, problem/task echo, generation, trigger, elapsed time, the
/// terminal error, and report availability metadata. Mirrors
/// [`crate::analyze_run::status`].
///
/// # Errors
///
/// [`RunError::NotFound`] for unknown run ids, [`RunError::Internal`]
/// on report-encoding/decoding failure.
pub fn status(runs: &TestRuns, run_id: &str) -> Result<Value, RunError> {
    let Some(run) = runs.get(run_id) else {
        // Daemon-restart restore (#516): a spilled report proves the
        // run settled `finished`; serve a minimal status so generation
        // history can re-present it. Live-only fields stay absent.
        return spilled_status(runs, run_id);
    };
    let (phase, error) = run.snapshot();

    let mut payload = json!({
        "run": run.id,
        "status": phase.as_str(),
        "problem": run.spec.problem,
        "task": run.spec.task,
        "generation": run.spec.generation,
        "request_id": run.spec.request_id,
        "trigger": run.spec.trigger.as_str(),
        "stage": run.stage(),
        "started_at": unix_millis(run.started_at),
        "elapsed_ms": unix_millis(SystemTime::now())
            .saturating_sub(unix_millis(run.started_at)),
        "error": error,
        "report_available": false,
        "report_bytes": 0,
    });
    let report = run
        .result
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    match report {
        Some(stored @ ReportPayload::File { len, .. }) => {
            payload["report_available"] = json!(true);
            payload["report_bytes"] = json!(len);
            if len <= u64::try_from(STATUS_INLINE_REPORT_LIMIT).unwrap_or(u64::MAX) {
                let text = payload_json(&stored)?;
                payload["report"] = serde_json::from_str::<Value>(&text)
                    .map_err(|err| RunError::Internal(format!("cannot decode report: {err}")))?;
            }
        }
        Some(ReportPayload::Json(json)) => {
            payload["report_available"] = json!(true);
            payload["report_bytes"] = json!(u64::try_from(json.len()).unwrap_or(u64::MAX));
            if json.len() <= STATUS_INLINE_REPORT_LIMIT {
                payload["report"] = serde_json::from_str::<Value>(&json)
                    .map_err(|err| RunError::Internal(format!("cannot decode report: {err}")))?;
            }
        }
        Some(ReportPayload::EncodeError(err)) => {
            return Err(RunError::Internal(err));
        }
        None => {}
    }
    Ok(payload)
}

/// Status payload for a run id absent from the live registry whose
/// report was spilled to disk (#516). Spilling happens only at settle
/// time, so `finished` is the single provable phase; `restored` marks
/// the payload as reconstructed rather than observed live.
fn spilled_status(runs: &TestRuns, run_id: &str) -> Result<Value, RunError> {
    let Some((path, len)) = runs.spilled_report(run_id) else {
        return Err(RunError::NotFound(run_id.to_owned()));
    };
    let mut payload = json!({
        "run": run_id,
        "status": "finished",
        "restored": true,
        "report_available": true,
        "report_bytes": len,
    });
    if len <= u64::try_from(STATUS_INLINE_REPORT_LIMIT).unwrap_or(u64::MAX) {
        let text = std::fs::read_to_string(&path).map_err(|err| {
            RunError::Internal(format!(
                "cannot read spilled report {}: {err}",
                path.display()
            ))
        })?;
        payload["report"] = serde_json::from_str::<Value>(&text)
            .map_err(|err| RunError::Internal(format!("cannot decode report: {err}")))?;
    }
    Ok(payload)
}

/// Resolves a stored report payload to its canonical JSON text.
fn payload_json(payload: &ReportPayload) -> Result<Arc<str>, RunError> {
    match payload {
        ReportPayload::Json(json) => Ok(Arc::clone(json)),
        ReportPayload::File { path, .. } => {
            std::fs::read_to_string(path).map(Arc::from).map_err(|err| {
                RunError::Internal(format!(
                    "cannot read spilled report {}: {err}",
                    path.display()
                ))
            })
        }
        ReportPayload::EncodeError(err) => Err(RunError::Internal(err.clone())),
    }
}

/// Returns the run's full serialized report as a JSON value, reading
/// the spill file when the report was spilled. `None` when the run
/// has no report (still running, failed before producing one, or
/// encode failure). Used by the manual dedup attach path, which must
/// return the whole document rather than pages.
pub fn report_json(runs: &TestRuns, run_id: &str) -> Result<Option<Value>, RunError> {
    let Some(run) = runs.get(run_id) else {
        // Restart restore (#516): the spilled file is the whole
        // document, so the manual dedup attach path can re-present a
        // generation-matched report without a live run.
        let Some((path, _)) = runs.spilled_report(run_id) else {
            return Err(RunError::NotFound(run_id.to_owned()));
        };
        let text = std::fs::read_to_string(&path).map_err(|err| {
            RunError::Internal(format!(
                "cannot read spilled report {}: {err}",
                path.display()
            ))
        })?;
        return serde_json::from_str::<Value>(&text)
            .map(Some)
            .map_err(|err| RunError::Internal(format!("cannot decode report: {err}")));
    };
    let stored = run
        .result
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let Some(payload) = stored else {
        return Ok(None);
    };
    let text = payload_json(&payload)?;
    serde_json::from_str::<Value>(&text)
        .map(Some)
        .map_err(|err| RunError::Internal(format!("cannot decode report: {err}")))
}

/// Builds one page of the run's serialized report for
/// `algorithm.test.report`, mirroring [`crate::analyze_run::report`].
///
/// # Errors
///
/// [`RunError::NotFound`] for unknown run ids,
/// [`RunError::InvalidRequest`] when the run has no report or `offset`
/// is out of range / not a UTF-8 boundary,
/// [`RunError::Internal`] on report-encoding failure.
pub fn report(
    runs: &TestRuns,
    run_id: &str,
    offset: u64,
    max_bytes: Option<u64>,
) -> Result<Value, RunError> {
    let json = if let Some(run) = runs.get(run_id) {
        let stored = run
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        match stored {
            Some(payload) => payload_json(&payload)?,
            None => {
                return Err(RunError::InvalidRequest(format!(
                    "test run `{run_id}` has no report"
                )));
            }
        }
    } else {
        // Restart restore (#516): page the spilled report directly —
        // large reports keep working through the same UTF-8-safe
        // chunk contract as live runs.
        let Some((path, _)) = runs.spilled_report(run_id) else {
            return Err(RunError::NotFound(run_id.to_owned()));
        };
        let text = std::fs::read_to_string(&path).map_err(|err| {
            RunError::Internal(format!(
                "cannot read spilled report {}: {err}",
                path.display()
            ))
        })?;
        Arc::from(text)
    };
    report_page(run_id, &json, offset, max_bytes)
}

/// Pages `json` for `algorithm.test.report`: UTF-8-safe chunking with
/// `next_offset`/`eof` bookkeeping shared by live and spilled reports.
fn report_page(
    run_id: &str,
    json: &str,
    offset: u64,
    max_bytes: Option<u64>,
) -> Result<Value, RunError> {
    let offset = usize::try_from(offset)
        .map_err(|_| RunError::InvalidRequest("report offset is too large".to_owned()))?;
    if offset > json.len() {
        return Err(RunError::InvalidRequest(format!(
            "report offset {offset} exceeds report size {}",
            json.len()
        )));
    }
    if !json.is_char_boundary(offset) {
        return Err(RunError::InvalidRequest(
            "report offset is not a UTF-8 boundary".to_owned(),
        ));
    }
    let max = max_bytes
        .and_then(|bytes| usize::try_from(bytes).ok())
        .unwrap_or(REPORT_CHUNK_BYTES)
        .clamp(1024, REPORT_CHUNK_BYTES);
    let end = report_chunk_end(json, offset, max);
    Ok(json!({
        "run": run_id,
        "offset": u64::try_from(offset).unwrap_or(u64::MAX),
        "next_offset": u64::try_from(end).unwrap_or(u64::MAX),
        "total_bytes": u64::try_from(json.len()).unwrap_or(u64::MAX),
        "eof": end >= json.len(),
        "data": &json[offset..end],
    }))
}

/// End offset of the page starting at `offset`: at most `max` bytes,
/// never splitting a UTF-8 code point.
fn report_chunk_end(json: &str, offset: usize, max: usize) -> usize {
    let mut end = offset.saturating_add(max).min(json.len());
    while end > offset && !json.is_char_boundary(end) {
        end -= 1;
    }
    if end == offset {
        end = json.len().min(offset.saturating_add(1));
        while end < json.len() && !json.is_char_boundary(end) {
            end += 1;
        }
    }
    end
}

/// Requests cancellation of a running test run. Terminal runs reject
/// the request.
///
/// # Errors
///
/// [`RunError::NotFound`] for unknown run ids,
/// [`RunError::InvalidRequest`] when the run already settled.
pub fn request_cancel(runs: &TestRuns, run_id: &str) -> Result<(), RunError> {
    let run = runs
        .get(run_id)
        .ok_or_else(|| RunError::NotFound(run_id.to_owned()))?;
    let (phase, _) = run.snapshot();
    if phase.is_terminal() {
        return Err(RunError::InvalidRequest(format!(
            "test run `{run_id}` already finished ({})",
            phase.as_str()
        )));
    }
    run.settle_cancelled();
    Ok(())
}

fn unix_millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |duration| {
        u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(dir: &Path, generation: &str) -> TestRunSpec {
        TestRunSpec {
            session: Some(SessionId::new("s")),
            unit: None,
            problem: "a".to_owned(),
            task: None,
            problem_dir: dir.to_path_buf(),
            workspace_root: dir.parent().unwrap_or(dir).to_path_buf(),
            contest: None,
            subject: None,
            generation: generation.to_owned(),
            trigger: TestTrigger::Save,
            jobs: Arc::new(
                JobManager::in_memory(ac_services::jobs::JobManagerConfig::new(dir))
                    .expect("manager"),
            ),
            profile: ResolvedProfile {
                profile: crate::judge_profile::JudgeProfile::builtin(),
                origin: crate::judge_profile::ProfileOrigin::Builtin,
            },
            request_id: None,
            cargo_gates: None,
        }
    }

    #[test]
    fn find_dedups_by_problem_dir_and_generation() {
        let tmp = tempfile::tempdir().expect("tmp");
        let runs = TestRuns::default();
        let dir = tmp.path().join("a");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let run = spawn(&runs, spec(&dir, "gen-1"));
        assert!(runs.find(&dir, "gen-1").is_some());
        assert!(runs.find(&dir, "gen-2").is_none());
        assert_eq!(
            runs.latest_for_problem(&dir).expect("latest").id(),
            run.id()
        );
    }

    /// #527: `algorithm.test.status` exposes the pipeline stage so
    /// clients can render progress during long silent waits.
    #[test]
    fn status_reports_pipeline_stage() {
        let tmp = tempfile::tempdir().expect("tmp");
        let runs = TestRuns::default();
        let dir = tmp.path().join("a");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let run = runs.register(spec(&dir, "gen-1"));
        assert_eq!(
            status(&runs, run.id()).expect("status")["stage"],
            "starting"
        );
        run.set_stage("building");
        assert_eq!(
            status(&runs, run.id()).expect("status")["stage"],
            "building"
        );
        run.settle_cancelled();
        assert_eq!(
            status(&runs, run.id()).expect("status")["stage"],
            "cancelled"
        );
    }

    #[test]
    fn supersede_marks_running_run_terminal_once() {
        let tmp = tempfile::tempdir().expect("tmp");
        let runs = TestRuns::default();
        let dir = tmp.path().join("a");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let run = spawn(&runs, spec(&dir, "gen-1"));
        run.settle_superseded();
        let (phase, _) = run.snapshot();
        assert_eq!(phase, RunPhase::Superseded);
        // A late worker settle cannot resurrect the phase.
        run.settle_finished(&crate::testrun::TestReport {
            session: Some(SessionId::new("s")),
            unit: None,
            problem: "a".to_owned(),
            task: None,
            profile: crate::testrun::ProfileReport {
                id: "p".to_owned(),
                judge_update: "j".to_owned(),
                origin: crate::judge_profile::ProfileOrigin::Builtin,
                language: None,
                workspace_build: true,
            },
            checker: crate::testrun::CheckerReport {
                kind: "exact".to_owned(),
                source: crate::config::SettingSource::Builtin,
                path: None,
                sha256: None,
                executed: true,
            },
            settings: crate::testrun::SettingsReport {
                display_name: None,
                problem_kind: crate::config::Setting {
                    value: "batch".to_owned(),
                    source: crate::config::SettingSource::Builtin,
                },
                auto_test: crate::config::Setting {
                    value: true,
                    source: crate::config::SettingSource::Builtin,
                },
                submit_policy: crate::config::Setting {
                    value: "test_only".to_owned(),
                    source: crate::config::SettingSource::Builtin,
                },
            },
            limits: crate::testrun::LimitsReport {
                time_limit_ms: None,
                memory_limit_bytes: None,
                official_time_limit_ms: None,
                official_memory_limit_bytes: None,
                time_source: None,
                memory_source: None,
                source: "default".to_owned(),
            },
            build: crate::testrun::BuildReport {
                mode: "workspace".to_owned(),
                release: false,
                job_id: None,
                ok: true,
                wall_time_ms: None,
                failure: None,
                error: None,
            },
            cases: Vec::new(),
            summary: crate::testrun::SummaryReport::default(),
            fit: ac_fit::FitAssessment::empty(),
            warnings: Vec::new(),
            automatic: true,
        });
        let (phase, _) = run.snapshot();
        assert_eq!(phase, RunPhase::Superseded);
        // The late report is still retrievable as evidence.
        assert!(
            status(&runs, run.id()).expect("status")["report_available"]
                .as_bool()
                .unwrap_or(false)
        );
    }

    /// #516: a run id unknown to the live registry still serves its
    /// spilled report — status, paged report, and whole-document
    /// `report_json` all read `<report_dir>/<run>.json`. This is the
    /// daemon-restart re-presentation path behind generation history.
    #[test]
    fn spilled_report_restore_serves_status_report_and_json() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path().join("test-reports");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let document = serde_json::json!({
            "problem": "a",
            "cases": [{"name": "case-1", "verdict": "CasePass"}],
            "summary": {"passed": 1},
        });
        std::fs::write(dir.join("test-old.json"), document.to_string()).expect("spill");
        let runs = TestRuns::default().with_report_dir(dir);

        let status_doc = status(&runs, "test-old").expect("status");
        assert_eq!(status_doc["status"], "finished");
        assert_eq!(status_doc["restored"], true);
        assert_eq!(status_doc["report_available"], true);
        assert_eq!(status_doc["report"]["summary"]["passed"], 1);

        let page = report(&runs, "test-old", 0, Some(1024)).expect("page");
        assert_eq!(page["eof"], true);
        assert!(
            page["data"]
                .as_str()
                .unwrap_or_default()
                .contains("CasePass")
        );

        let doc = report_json(&runs, "test-old")
            .expect("json")
            .expect("report");
        assert_eq!(doc["summary"]["passed"], 1);

        // Nothing spilled for this id: still a clean NotFound.
        assert!(matches!(
            status(&runs, "test-none"),
            Err(RunError::NotFound(_))
        ));
        assert!(matches!(
            report(&runs, "test-none", 0, None),
            Err(RunError::NotFound(_))
        ));
        assert!(matches!(
            report_json(&runs, "test-none"),
            Err(RunError::NotFound(_))
        ));
    }

    /// #516: spilled reports page through `algorithm.test.report`
    /// exactly like live ones — UTF-8-safe chunks reassemble to the
    /// original document, and `status` inlines it while it fits the
    /// frame-safe limit.
    #[test]
    fn spilled_report_pages_to_eof() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path().join("test-reports");
        std::fs::create_dir_all(&dir).expect("mkdir");
        // Multi-KiB report — well past the 1024-byte minimum page.
        let pad = "x".repeat(8 * 1024);
        let document = serde_json::json!({"pad": pad, "tail": "é"});
        let text = document.to_string();
        std::fs::write(dir.join("test-big.json"), &text).expect("spill");
        let runs = TestRuns::default().with_report_dir(dir);

        // Small enough to inline: status carries the whole document.
        let status_doc = status(&runs, "test-big").expect("status");
        assert_eq!(status_doc["report_available"], true);
        assert_eq!(status_doc["report"]["tail"], "é");
        assert_eq!(
            status_doc["report_bytes"].as_u64(),
            Some(u64::try_from(text.len()).unwrap_or(u64::MAX))
        );

        // Page through with a small max and reassemble.
        let mut joined = String::new();
        let mut offset = 0_u64;
        loop {
            let page = report(&runs, "test-big", offset, Some(1024)).expect("page");
            let data = page["data"].as_str().expect("data");
            joined.push_str(data);
            if page["eof"].as_bool() == Some(true) {
                break;
            }
            let next = page["next_offset"].as_u64().expect("next");
            assert!(next > offset, "pagination must advance");
            offset = next;
        }
        assert_eq!(joined, text);
        let doc: Value = serde_json::from_str(&joined).expect("decode");
        assert_eq!(doc["tail"], "é");
    }

    /// #516: the startup sweep keeps the newest spilled reports for
    /// generation-history re-presentation but stays bounded, and
    /// always removes in-flight `.tmp` spill files.
    #[test]
    fn sweep_keeps_bounded_reports_and_drops_tmp_orphans() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path().join("test-reports");
        std::fs::create_dir_all(&dir).expect("mkdir");
        for i in 0..(REPORT_SWEEP_KEEP + 10) {
            std::fs::write(dir.join(format!("test-{i}.json")), "{}").expect("report");
        }
        std::fs::write(dir.join(".test-inflight.tmp"), "partial").expect("tmp");
        let runs = TestRuns::default().with_report_dir(dir.clone());

        runs.sweep_report_dir();

        let remaining: Vec<_> = std::fs::read_dir(&dir)
            .expect("read_dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        let has_extension = |name: &String, ext: &str| {
            Path::new(name.as_str())
                .extension()
                .is_some_and(|actual| actual == ext)
        };
        assert_eq!(
            remaining
                .iter()
                .filter(|name| name.starts_with("test-") && has_extension(name, "json"))
                .count(),
            REPORT_SWEEP_KEEP
        );
        assert!(
            !remaining.iter().any(|name| has_extension(name, "tmp")),
            "tmp orphans must be removed: {remaining:?}"
        );
    }
}
