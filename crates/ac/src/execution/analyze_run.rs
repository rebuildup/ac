//! Daemon-side asynchronous source-analysis runs (#201, RA2-4).
//!
//! `source.analyze` no longer runs the Charon compile + analysis
//! pipeline inside the daemon request handler — that held the daemon
//! mutex for up to the extraction budget (default 600s) and stalled
//! every other request. [`spawn`] instead returns a run id
//! immediately; one thread per run drives
//! [`crate::source_analysis::analyze_problem_source`] under an
//! [`ac_llbc_extract::CancelToken`], and progress/result is read back
//! through [`status`] (`source.analyze.status`) — with oversized
//! reports paged through [`report`] (`source.analyze.report`, #265) —
//! and steered through [`request_cancel`] (`source.analyze.cancel`).
//!
//! This mirrors the `heuristic.eval` orchestrator pattern
//! ([`crate::evalrun`]): an in-memory registry keyed by run id, a
//! dedicated thread per run, and `*.status`/`*.cancel` IPC methods.
//! It deliberately does *not* go through [`ac_services::jobs::JobManager`]
//! — the job manager executes child *processes* (`JobSpec` = program +
//! args), while source analysis is an in-process library call; wrapping
//! it in a process would add a second `ac` entry point and change error
//! semantics for no isolation benefit (the daemon mutex is only held
//! for the fast submit/status/cancel calls).
//!
//! Runs are daemon-lifetime scoped: they are not persisted and do not
//! survive a daemon restart (`source.analyze.status` then reports
//! `not_found`; re-running is idempotent because the extraction cache
//! is content-keyed). Terminal runs stay registered so their report
//! remains retrievable until the daemon exits — the serialized report
//! itself spills to `<data>/analyze-reports/<run>.json` at settle time
//! (#426), so retention costs metadata rather than report bytes.
//!
//! # Job wall-clock budget (#218)
//!
//! Every run carries [`AnalyzeSpec::job_timeout`], a deadline covering
//! the *whole* pipeline — spec load, snapshot, the Charon child
//! process, `.llbc` lowering, I/O interpretation, binding, and the
//! `ac-resource` abstract interpretation. A per-run watchdog thread
//! enforces it: at the deadline it settles the run `timed_out` (a
//! terminal phase, so the registry entry is never lost) and raises the
//! run's [`CancelToken`], which the process supervisor observes within
//! one poll interval and kills the Charon process group. In-process
//! stages that cannot observe the token are still bounded by their own
//! budgets (`ac-resource`'s [`ac_resource::AnalysisBudget`] wall-time
//! axis); a worker that outlives its deadline keeps running detached —
//! its late report stays retrievable through `status` but cannot
//! resurrect the terminal phase.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ac_llbc_extract::CancelToken;
use ac_session::session::SessionId;
use serde_json::{Value, json};

use crate::execution::events::RunEvents;
use crate::source_analysis::SourceAnalyzeReport;

/// Wall-clock budget applied to a whole `source.analyze` run when
/// neither the request (`job_timeout_secs`) nor
/// [`JOB_TIMEOUT_ENV`] overrides it (#218). Chosen to stay inside the
/// interactive envelope while leaving the default 600 s Charon budget
/// room to be tightened by [`AnalyzeSpec::job_timeout`] — callers that
/// need longer raise the limit explicitly.
pub const DEFAULT_JOB_TIMEOUT: Duration = Duration::from_secs(300);

/// Environment variable overriding [`DEFAULT_JOB_TIMEOUT`] (integer
/// seconds). Read once per submit in [`job_timeout`].
pub const JOB_TIMEOUT_ENV: &str = "AC_ANALYZE_JOB_TIMEOUT_SECS";

/// Environment variable overriding the `ac-resource`
/// [`ac_resource::AnalysisBudget::max_wall_time`] axis (integer
/// seconds) for interactive use; other axes keep their defaults.
pub const RESOURCE_BUDGET_ENV: &str = "AC_ANALYZE_RESOURCE_MAX_WALL_SECS";

/// Watchdog poll cadence: how often the deadline thread re-checks
/// whether the run already settled.
const WATCHDOG_POLL: Duration = Duration::from_millis(20);

/// Largest serialized report `source.analyze.status` inlines under
/// `report`. Larger reports are read back through
/// [`crate::proto::SOURCE_ANALYZE_REPORT`] pages so no single IPC frame
/// can exceed `ac_ipc::protocol::MAX_FRAME_SIZE` (#265).
const STATUS_INLINE_REPORT_LIMIT: usize = ac_ipc::protocol::MAX_FRAME_SIZE / 2;

/// Default and maximum page size for `source.analyze.report`. A page is
/// returned as a JSON string, so quotes/backslashes expand the frame by
/// at most ~2x; a quarter of the frame limit keeps every page safely
/// under `MAX_FRAME_SIZE` (#265).
const REPORT_CHUNK_BYTES: usize = ac_ipc::protocol::MAX_FRAME_SIZE / 4;

/// Resolves the run's job wall-clock budget: the request's
/// `job_timeout_secs` wins, then [`JOB_TIMEOUT_ENV`], then
/// [`DEFAULT_JOB_TIMEOUT`]. Unparseable env values are ignored.
#[must_use]
pub fn job_timeout(param_secs: Option<u64>) -> Duration {
    param_secs
        .filter(|secs| *secs > 0)
        .map(Duration::from_secs)
        .or_else(|| env_secs(JOB_TIMEOUT_ENV).map(Duration::from_secs))
        .unwrap_or(DEFAULT_JOB_TIMEOUT)
}

/// Resolves the optional `ac-resource` analysis budget: `None` keeps
/// [`ac_resource::AnalysisBudget::default`]; [`RESOURCE_BUDGET_ENV`]
/// overrides only the wall-time axis (the other axes stay at their
/// defaults so expression/state blow-ups remain bounded).
#[must_use]
pub fn analysis_budget() -> Option<ac_resource::AnalysisBudget> {
    env_secs(RESOURCE_BUDGET_ENV).map(|secs| ac_resource::AnalysisBudget {
        max_wall_time: Duration::from_secs(secs),
        ..ac_resource::AnalysisBudget::default()
    })
}

fn env_secs(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
}

/// Everything one analysis run needs, resolved by the daemon handler
/// before the thread starts (session lookup and problem-dir resolution
/// stay synchronous and cheap).
#[derive(Clone, Debug)]
pub struct AnalyzeSpec {
    /// Owning session id (report provenance); `None` for sessionless
    /// work units (#504).
    pub session: Option<SessionId>,
    /// Workspace directory name of the problem.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Resolved unit locations (#522): the unit root supplies the
    /// source snapshot scope and the meta dir owns `analysis/`.
    pub paths: ac_services::unit_layout::UnitPaths,
    /// Charon wall-clock override; the extractor default applies when
    /// `None`. The effective budget is clamped to [`Self::job_timeout`]
    /// so the child process can never outlive the run deadline.
    pub timeout: Option<Duration>,
    /// Whole-pipeline wall-clock deadline budget (#218), resolved by
    /// [`job_timeout`]. Enforced by the per-run watchdog thread.
    pub job_timeout: Duration,
    /// Optional `ac-resource` analysis budget override; `None` keeps
    /// [`ac_resource::AnalysisBudget::default`] (60 s wall-time axis).
    pub analysis_budget: Option<ac_resource::AnalysisBudget>,
}

/// The pipeline driver, injectable so tests exercise the run lifecycle
/// without Charon. Production wires [`analyze_problem_source`]; the
/// daemon's `analyze_driver` field carries the same type for its own
/// test seam.
pub(crate) type AnalyzeFn = Arc<
    dyn Fn(
            &AnalyzeSpec,
            Option<CancelToken>,
        ) -> Result<SourceAnalyzeReport, crate::source_analysis::AnalyzeError>
        + Send
        + Sync,
>;

/// Errors surfaced by the run registry.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// No run exists for the requested id.
    #[error("analysis run not found: {0}")]
    NotFound(String),
    /// The run already reached a terminal phase.
    #[error("analysis run {run} already finished ({status})")]
    AlreadyTerminal {
        /// Run id.
        run: String,
        /// Terminal phase name.
        status: &'static str,
    },
    /// The request is well-formed but cannot be served (no report yet,
    /// bad page offset, …).
    #[error("{0}")]
    InvalidRequest(String),
    /// Internal failure (poisoned lock, report encoding).
    #[error("analysis run failure: {0}")]
    Internal(String),
}

/// Lifecycle phase of one analysis run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunPhase {
    /// The worker thread is driving the pipeline.
    Running,
    /// The report was produced.
    Finished,
    /// The pipeline returned an error (spec missing, compile failure,
    /// …).
    Failed,
    /// A precondition failure — the optional analyzer toolchain is
    /// absent — so the pipeline never ran. Distinct from `Failed` per
    /// the `problem-first.md` state vocabulary (`blocked` /
    /// `optional_tool_missing`).
    Blocked,
    /// Cancellation was requested and the pipeline observed the token.
    Cancelled,
    /// The job wall-clock deadline elapsed before the pipeline
    /// settled (#218). The watchdog recorded this phase and raised the
    /// cancel token; a worker still running detached may store a late
    /// report but cannot change the phase.
    TimedOut,
}

impl RunPhase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
        }
    }

    fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// Serialized form of a finished run's report. The canonical JSON
/// document is produced once at settle time so `status` can inline it
/// when small and `report` can page it when large (#265). Production
/// runs spill the document to `<data>/analyze-reports/<run>.json` at
/// settle time (#426) so retaining terminal runs costs metadata, not
/// report bytes; registries without a report dir (tests) keep the
/// document in memory.
#[derive(Clone)]
enum ReportPayload {
    /// Canonical `SourceAnalyzeReport` JSON text held in memory.
    Json(Arc<str>),
    /// Canonical JSON spilled to `path`; `len` is its byte length so
    /// `status` can report `report_bytes` without reading the file.
    File { path: PathBuf, len: u64 },
    /// The report could not be serialized; `status`/`report` surface
    /// the stored error instead of a payload.
    EncodeError(String),
}

/// One orchestrated analysis: the cancel token plus the state the
/// status/cancel surfaces read.
pub struct AnalyzeRun {
    id: String,
    spec: AnalyzeSpec,
    cancel: CancelToken,
    phase: Mutex<RunPhase>,
    error: Mutex<Option<String>>,
    result: Mutex<Option<ReportPayload>>,
    /// Directory finished reports spill into (#426); `None` keeps the
    /// serialized report in memory.
    report_dir: Option<PathBuf>,
    started_at: SystemTime,
    /// Monotonic deadline the watchdog enforces (`job_timeout` after
    /// spawn). `None` only when the duration overflows `Instant`'s
    /// range (an absurd `job_timeout_secs`); such a run is effectively
    /// unbounded rather than panicking the daemon.
    deadline: Option<Instant>,
    /// Lifecycle event sink (#504); disabled in tests.
    events: RunEvents,
}

impl AnalyzeRun {
    /// The run id returned by `source.analyze`.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Requests cancellation: raises the token the extractor polls
    /// while Charon runs. The worker still owns the terminal phase —
    /// `cancelled` only once the pipeline actually unwinds.
    pub fn request_cancel(&self) {
        self.cancel.cancel();
    }

    /// Locks the phase for a terminal transition; `None` when the run
    /// already settled (first terminal writer wins — the watchdog and
    /// the worker race here by design).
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

    /// Worker outcome on success: stores the serialized report
    /// unconditionally — a run the watchdog already timed out still
    /// exposes the late report as retrievable evidence — then settles
    /// `finished` only while still `running`.
    fn settle_finished(&self, report: &SourceAnalyzeReport) {
        let payload = match serde_json::to_string(report) {
            Ok(json) => match &self.report_dir {
                Some(dir) => match spill_report(dir, &self.id, &json) {
                    Some((path, len)) => ReportPayload::File { path, len },
                    // Spill is best-effort: an unwritable data dir must
                    // not lose the report — keep it in memory instead.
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
            drop(phase);
            self.emit_lifecycle("finished", None);
        }
    }

    /// Worker outcome on error: `cancelled` when the run's own token
    /// was raised (user cancel or watchdog), `failed` otherwise.
    /// No-op once the run is terminal.
    fn settle_failed(&self, error: String) {
        self.settle_error(error, RunPhase::Failed);
    }

    /// Precondition-failure outcome: same terminal semantics as
    /// [`Self::settle_failed`] but the phase is `blocked` — the
    /// pipeline never ran because a required optional tool is absent.
    fn settle_blocked(&self, error: String) {
        self.settle_error(error, RunPhase::Blocked);
    }

    fn settle_error(&self, error: String, phase: RunPhase) {
        if let Some(mut phase_guard) = self.phase_guard() {
            let settled = if self.cancel.is_cancelled() {
                RunPhase::Cancelled
            } else {
                phase
            };
            *phase_guard = settled;
            self.emit_lifecycle(settled.as_str(), Some(&error));
            *self
                .error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(error);
            drop(phase_guard);
        }
    }

    /// Emits `analysis.run.<phase>` with the run's identity fields
    /// (#504). Best-effort: the sink swallows store errors.
    fn emit_lifecycle(&self, phase: &str, error: Option<&str>) {
        self.events.emit(
            format!("analysis.run.{phase}"),
            json!({
                "run": self.id,
                "problem": self.spec.problem,
                "task": self.spec.task,
                "phase": phase,
                "error": error,
            }),
        );
    }

    /// Watchdog outcome at the job deadline: settles `timed_out`
    /// exactly once and reports whether it won the transition — the
    /// caller then propagates cancellation to the extractor. A run
    /// that settled first (finished/failed/cancelled) is untouched.
    fn settle_timed_out(&self) -> bool {
        let Some(mut phase) = self.phase_guard() else {
            return false;
        };
        let message = format!(
            "analysis job timed out after {:?}; cancellation was propagated",
            self.spec.job_timeout
        );
        *self
            .error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(message.clone());
        *phase = RunPhase::TimedOut;
        drop(phase);
        self.emit_lifecycle("timed_out", Some(&message));
        true
    }

    /// Point-in-time `(phase, error)` for status payloads.
    fn snapshot(&self) -> (RunPhase, Option<String>) {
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
}

/// Live run registry keyed by run id.
pub struct AnalyzeRuns {
    inner: Mutex<HashMap<String, Arc<AnalyzeRun>>>,
    /// Directory finished reports spill into (#426); `None` retains
    /// report JSON in memory.
    report_dir: Option<PathBuf>,
    /// Lifecycle event sink shared by every run this registry spawns
    /// (#504); disabled by default.
    events: RunEvents,
}

impl Default for AnalyzeRuns {
    fn default() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            report_dir: None,
            events: RunEvents::default(),
        }
    }
}

impl AnalyzeRuns {
    /// Production registry: reports spill under
    /// `<data>/analyze-reports/` so terminal-run retention costs
    /// metadata, not report bytes (#426). Called once at daemon
    /// startup — every file already in the directory belongs to a run
    /// the previous daemon instance registered, and run ids do not
    /// survive a restart, so the sweep drops only unreachable
    /// orphans.
    #[must_use]
    pub fn production() -> Self {
        let runs = Self {
            report_dir: default_report_dir(),
            ..Self::default()
        };
        runs.sweep_report_dir();
        runs
    }

    #[cfg(test)]
    fn with_report_dir(report_dir: Option<PathBuf>) -> Self {
        Self {
            report_dir,
            ..Self::default()
        }
    }

    fn report_dir(&self) -> Option<PathBuf> {
        self.report_dir.clone()
    }

    /// Attaches the daemon's lifecycle event sink (#504).
    #[must_use]
    pub fn with_events(mut self, events: RunEvents) -> Self {
        self.events = events;
        self
    }

    fn events(&self) -> RunEvents {
        self.events.clone()
    }

    /// Removes spilled reports left by earlier daemon instances.
    /// Only called from [`Self::production`] before the registry
    /// serves requests, so no live run can own these files.
    fn sweep_report_dir(&self) {
        let Some(dir) = &self.report_dir else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let orphan = name.to_str().is_some_and(|name| {
                let extension = Path::new(name).extension().and_then(|ext| ext.to_str());
                (name.starts_with("analysis-") && extension == Some("json"))
                    || (name.starts_with(".analysis-") && extension == Some("tmp"))
            });
            if orphan {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Returns the run registered for `id`, if any.
    pub fn get(&self, id: &str) -> Option<Arc<AnalyzeRun>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    /// Number of runs still in `Running` phase — the in-flight
    /// analysis count for daemon status surfaces (#93).
    pub fn active_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|run| run.is_active())
            .count()
    }

    /// Whether a finished report for `run_id` was spilled to the
    /// report dir. Run ids are daemon-lifetime scoped, so a recorded
    /// generation whose run is absent from this registry can still be
    /// proven complete by its on-disk report — this is what lets a
    /// watcher scanning a record written by another live daemon
    /// instance avoid requeueing finished work. Startup sweeps drop
    /// reports of dead instances, so a genuinely restarted daemon
    /// still requeues unchanged source exactly once.
    #[must_use]
    pub fn report_completed(&self, run_id: &str) -> bool {
        self.report_dir
            .as_ref()
            .is_some_and(|dir| dir.join(format!("{run_id}.json")).is_file())
    }

    fn insert(&self, run: Arc<AnalyzeRun>) {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(run.id.clone(), run);
    }
}

/// `<project>/.ac/analyze-reports/` — sibling of the `.llbc` and report
/// caches under the project `.ac` dir (#426, #480). `None` when the
/// project cannot be resolved; callers then retain reports in memory.
fn default_report_dir() -> Option<PathBuf> {
    ac_services::paths::ProjectPaths::resolve_current()
        .ok()
        .map(|project| project.data.dir.join("analyze-reports"))
}

/// Writes `json` to `<dir>/<run_id>.json` atomically (temp file +
/// rename on the same filesystem). Returns the final path and byte
/// length; `None` on any IO failure — the caller falls back to
/// in-memory retention.
fn spill_report(dir: &Path, run_id: &str, json: &str) -> Option<(PathBuf, u64)> {
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!("{run_id}.json"));
    let tmp = dir.join(format!(".{run_id}.tmp"));
    std::fs::write(&tmp, json).ok()?;
    std::fs::rename(&tmp, &path).ok()?;
    Some((path, u64::try_from(json.len()).unwrap_or(u64::MAX)))
}

/// Generates a run id; same timestamp/pid/counter scheme as
/// [`ac_services::jobs::JobId::generate`] so ids are unique across
/// submissions and daemon restarts on the host.
fn generate_run_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("analysis-{nanos:x}-{:x}-{count:x}", std::process::id())
}

/// Production pipeline driver: the full `analyze_problem_source`
/// pipeline with the run's cancel token attached. The Charon budget
/// is clamped to the remaining job deadline so the child process is
/// killed by its own supervisor at (or just before) the watchdog's
/// deadline rather than lingering past it (#218).
fn default_analyze(
    spec: &AnalyzeSpec,
    cancel: Option<CancelToken>,
) -> Result<SourceAnalyzeReport, crate::source_analysis::AnalyzeError> {
    let _compute_permit = AnalysisComputePermit::acquire();
    let charon_timeout = spec
        .timeout
        .unwrap_or_else(|| ac_llbc_extract::ExtractBudget::default().timeout)
        .min(spec.job_timeout);
    crate::source_analysis::analyze_problem_source(
        spec.session.as_ref(),
        &spec.problem,
        spec.task.as_deref(),
        &spec.paths,
        Some(charon_timeout),
        cancel,
        spec.analysis_budget.clone(),
    )
}

/// Process-wide compute admission for source analysis (#466/P10).
/// Run registration and cancellation stay immediate, but at most one
/// pipeline performs Charon/lowering/resource analysis at a time. This
/// keeps background automatic analysis below foreground CLI/TUI work;
/// callers needing parallelism can layer a separate executor later
/// without changing the IPC lifecycle contract.
static ANALYSIS_COMPUTE_GATE: std::sync::OnceLock<(std::sync::Mutex<usize>, std::sync::Condvar)> =
    std::sync::OnceLock::new();

struct AnalysisComputePermit;

impl AnalysisComputePermit {
    fn acquire() -> Self {
        let (count, available) = ANALYSIS_COMPUTE_GATE
            .get_or_init(|| (std::sync::Mutex::new(0), std::sync::Condvar::new()));
        let mut count = count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *count >= 1 {
            count = available
                .wait(count)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *count += 1;
        Self
    }
}

impl Drop for AnalysisComputePermit {
    fn drop(&mut self) {
        let (count, available) = ANALYSIS_COMPUTE_GATE
            .get_or_init(|| (std::sync::Mutex::new(0), std::sync::Condvar::new()));
        let mut count = count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *count = count.saturating_sub(1);
        drop(count);
        available.notify_one();
    }
}

/// Registers `spec` as a new run and spawns its worker thread.
/// Returns the run (its [`AnalyzeRun::id`] is the submit response's
/// `run` field).
#[must_use]
pub fn spawn(runs: &AnalyzeRuns, spec: AnalyzeSpec) -> Arc<AnalyzeRun> {
    spawn_with(runs, spec, Arc::new(default_analyze))
}

/// [`spawn`] with an injectable pipeline driver — the test seam for
/// lifecycle coverage without Charon (also used by the daemon's
/// `analyze_driver` field).
pub(crate) fn spawn_with(
    runs: &AnalyzeRuns,
    spec: AnalyzeSpec,
    analyze: AnalyzeFn,
) -> Arc<AnalyzeRun> {
    // The analysis pipeline recurses deeply enough to overflow the
    // default ~2 MiB thread stack in debug builds (SIGABRT kills the
    // whole daemon — #232). Reserve a generous stack; it is virtual
    // memory committed lazily, so the cost is only address space.
    const WORKER_STACK_SIZE: usize = 64 * 1024 * 1024;
    let run = Arc::new(AnalyzeRun {
        id: generate_run_id(),
        deadline: Instant::now().checked_add(spec.job_timeout),
        spec,
        cancel: CancelToken::new(),
        phase: Mutex::new(RunPhase::Running),
        error: Mutex::new(None),
        result: Mutex::new(None),
        report_dir: runs.report_dir(),
        started_at: SystemTime::now(),
        events: runs.events(),
    });
    runs.insert(Arc::clone(&run));
    run.emit_lifecycle("started", None);

    let worker = Arc::clone(&run);
    if let Err(e) = std::thread::Builder::new()
        .name("ac-analyze".to_owned())
        .stack_size(WORKER_STACK_SIZE)
        .spawn(move || drive(&worker, &analyze))
    {
        run.settle_failed(format!("failed to spawn analysis worker: {e}"));
        return run;
    }
    let watchdog = Arc::clone(&run);
    std::thread::spawn(move || enforce_deadline(&watchdog));
    run
}

/// Watchdog body (#218): waits for the run's deadline, then settles
/// it `timed_out` — a terminal phase, so the registry entry can never
/// be lost to a hung or panicking pipeline — and propagates the run's
/// cancel token so an in-flight Charon child is killed. A run that
/// settles first makes both steps no-ops.
fn enforce_deadline(run: &AnalyzeRun) {
    let Some(deadline) = run.deadline else {
        return;
    };
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if run
            .phase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_terminal()
        {
            return;
        }
        std::thread::sleep(remaining.min(WATCHDOG_POLL));
    }
    if run.settle_timed_out() {
        run.request_cancel();
    }
}

/// Worker thread body: run the pipeline under `catch_unwind` so a
/// panicking driver still settles the run `failed` instead of
/// stranding it `running` forever (#218). A cancel that the pipeline
/// observed maps to `cancelled`; any other error maps to `failed` —
/// analysis failure never affects other runs or daemon requests.
fn drive(run: &AnalyzeRun, analyze: &AnalyzeFn) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        analyze(&run.spec, Some(run.cancel.clone()))
    }));
    match outcome {
        Ok(Ok(report)) => run.settle_finished(&report),
        Ok(Err(crate::source_analysis::AnalyzeError::Blocked(message))) => {
            run.settle_blocked(message);
        }
        Ok(Err(crate::source_analysis::AnalyzeError::Failed(message))) => {
            run.settle_failed(message);
        }
        Err(_) => run.settle_failed("analysis worker panicked".to_owned()),
    }
}

/// Builds the `source.analyze.status` payload: run id, lifecycle
/// phase, problem/task echo, elapsed time, the job wall-clock budget,
/// the terminal error when failed/cancelled/timed out, and report
/// availability metadata. A produced [`SourceAnalyzeReport`] is inlined
/// under `report` only while its canonical JSON stays below
/// [`STATUS_INLINE_REPORT_LIMIT`]; larger reports are served through
/// [`report`] pages so the status frame itself never approaches
/// `ac_ipc::protocol::MAX_FRAME_SIZE` (#265). A report stored by a
/// worker that finished after the watchdog already settled the run
/// `timed_out` is exposed the same way (#218).
///
/// # Errors
///
/// [`RunError::NotFound`] for unknown run ids, [`RunError::Internal`]
/// on report-encoding/decoding failure.
pub fn status(runs: &AnalyzeRuns, run_id: &str) -> Result<Value, RunError> {
    let run = runs
        .get(run_id)
        .ok_or_else(|| RunError::NotFound(run_id.to_owned()))?;
    let (phase, error) = run.snapshot();

    let mut payload = json!({
        "run": run.id,
        "status": phase.as_str(),
        "problem": run.spec.problem,
        "task": run.spec.task,
        "started_at": unix_millis(run.started_at),
        "elapsed_ms": unix_millis(SystemTime::now())
            .saturating_sub(unix_millis(run.started_at)),
        "job_timeout_ms": u64::try_from(run.spec.job_timeout.as_millis())
            .unwrap_or(u64::MAX),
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
            // Inline only small reports; the byte length is already
            // known so large spills are never read for `status`.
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

/// Resolves a stored report payload to its canonical JSON text.
/// [`ReportPayload::File`] documents are read back from the spill
/// directory (#426); a missing or unreadable spill is an internal
/// error rather than a silent miss.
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

/// Builds one page of the run's serialized report for
/// `source.analyze.report` (#265). `offset`/`next_offset` are byte
/// offsets into the canonical JSON document; `data` is a UTF-8-safe
/// chunk no larger than [`REPORT_CHUNK_BYTES`] before JSON string
/// escaping, so every response stays well under
/// `ac_ipc::protocol::MAX_FRAME_SIZE`.
///
/// # Errors
///
/// [`RunError::NotFound`] for unknown run ids,
/// [`RunError::InvalidRequest`] when the run has no report or `offset`
/// is out of range / not a UTF-8 boundary,
/// [`RunError::Internal`] on report-encoding failure.
pub fn report(
    runs: &AnalyzeRuns,
    run_id: &str,
    offset: u64,
    max_bytes: Option<u64>,
) -> Result<Value, RunError> {
    let run = runs
        .get(run_id)
        .ok_or_else(|| RunError::NotFound(run_id.to_owned()))?;
    let stored = run
        .result
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let json = match stored {
        Some(payload) => payload_json(&payload)?,
        None => {
            return Err(RunError::InvalidRequest(format!(
                "analysis run `{run_id}` has no report"
            )));
        }
    };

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
    let end = report_chunk_end(&json, offset, max);
    Ok(json!({
        "run": run.id,
        "offset": u64::try_from(offset).unwrap_or(u64::MAX),
        "next_offset": u64::try_from(end).unwrap_or(u64::MAX),
        "total_bytes": u64::try_from(json.len()).unwrap_or(u64::MAX),
        "eof": end >= json.len(),
        "data": &json[offset..end],
    }))
}

/// End offset of the page starting at `offset`: at most `max` bytes,
/// never splitting a UTF-8 code point, and never stalling on a boundary.
fn report_chunk_end(json: &str, offset: usize, max: usize) -> usize {
    let mut end = offset.saturating_add(max).min(json.len());
    while end > offset && !json.is_char_boundary(end) {
        end -= 1;
    }
    if end == offset {
        // `offset` is a boundary and `max >= 1024`, so this is only a
        // defensive fallback for an absurdly small `max`.
        end = json[offset..]
            .char_indices()
            .nth(1)
            .map_or(json.len(), |(index, _)| offset + index);
    }
    end
}

/// Requests cancellation of `run_id`. The token reaches the extractor
/// while Charon runs; the run settles `cancelled` once the pipeline
/// unwinds. Terminal runs reject the request.
///
/// # Errors
///
/// [`RunError::NotFound`] for unknown ids, [`RunError::AlreadyTerminal`]
/// once the run finished/failed/cancelled.
pub fn request_cancel(runs: &AnalyzeRuns, run_id: &str) -> Result<(), RunError> {
    let run = runs
        .get(run_id)
        .ok_or_else(|| RunError::NotFound(run_id.to_owned()))?;
    let (phase, _) = run.snapshot();
    if phase.is_terminal() {
        return Err(RunError::AlreadyTerminal {
            run: run_id.to_owned(),
            status: phase.as_str(),
        });
    }
    run.request_cancel();
    Ok(())
}

fn unix_millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |elapsed| {
        i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::Instant;

    fn spec(dir: &Path) -> AnalyzeSpec {
        AnalyzeSpec {
            session: Some(SessionId::new("s1")),
            problem: "a".to_owned(),
            task: Some("abc351_a".to_owned()),
            paths: ac_services::unit_layout::standalone_paths(dir, "a"),
            timeout: Some(Duration::from_secs(7)),
            job_timeout: Duration::from_secs(30),
            analysis_budget: None,
        }
    }

    /// Waits until `run_id` reaches a terminal phase (or fails the
    /// test on timeout).
    fn wait_terminal(runs: &AnalyzeRuns, run_id: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let status = status(runs, run_id).expect("status");
            if matches!(
                status["status"].as_str(),
                Some("finished" | "failed" | "cancelled" | "timed_out")
            ) {
                return status;
            }
            assert!(Instant::now() < deadline, "run never settled");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn submit_returns_immediately_and_status_reports_failure() {
        let runs = AnalyzeRuns::default();
        let tmp = tempfile::tempdir().expect("tmp");
        let analyze: AnalyzeFn = Arc::new(|_, _| {
            Err(crate::source_analysis::AnalyzeError::Failed(
                "boom".to_owned(),
            ))
        });
        let run = spawn_with(&runs, spec(tmp.path()), analyze);
        assert!(run.id().starts_with("analysis-"));

        let status = wait_terminal(&runs, run.id());
        assert_eq!(status["status"], "failed");
        assert_eq!(status["error"], "boom");
        assert_eq!(status["problem"], "a");
        assert_eq!(status["task"], "abc351_a");
        assert!(status["report"].is_null());
        assert_eq!(runs.active_count(), 0);
    }

    #[test]
    fn timeout_and_cancel_token_reach_the_pipeline() {
        let runs = AnalyzeRuns::default();
        let tmp = tempfile::tempdir().expect("tmp");
        let seen = Arc::new(Mutex::new((None, false)));
        let seen_clone = Arc::clone(&seen);
        let analyze: AnalyzeFn = Arc::new(move |spec, cancel| {
            *seen_clone.lock().expect("seen") = (spec.timeout, cancel.is_some());
            Ok(report_fixture())
        });
        let run = spawn_with(&runs, spec(tmp.path()), analyze);
        let status = wait_terminal(&runs, run.id());
        assert_eq!(status["status"], "finished");
        let (timeout, has_cancel) = *seen.lock().expect("seen");
        assert_eq!(timeout, Some(Duration::from_secs(7)));
        assert!(has_cancel, "pipeline must receive the cancel token");
        assert!(status["report"].is_object(), "finished run carries report");
    }

    #[test]
    fn cancel_before_pipeline_observes_settles_cancelled() {
        let runs = AnalyzeRuns::default();
        let tmp = tempfile::tempdir().expect("tmp");
        // The fake blocks until the token is raised, then reports the
        // cancellation the way the extractor does.
        let analyze: AnalyzeFn = Arc::new(|_, cancel| {
            let token = cancel.expect("token");
            let deadline = Instant::now() + Duration::from_secs(10);
            while !token.is_cancelled() {
                assert!(Instant::now() < deadline, "cancel never arrived");
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(crate::source_analysis::AnalyzeError::Failed(
                "extraction cancelled".to_owned(),
            ))
        });
        let run = spawn_with(&runs, spec(tmp.path()), analyze);
        request_cancel(&runs, run.id()).expect("cancel");
        let status = wait_terminal(&runs, run.id());
        assert_eq!(status["status"], "cancelled");
        assert_eq!(status["error"], "extraction cancelled");
    }

    #[test]
    fn cancel_of_terminal_run_is_rejected() {
        let runs = AnalyzeRuns::default();
        let tmp = tempfile::tempdir().expect("tmp");
        let analyze: AnalyzeFn = Arc::new(|_, _| {
            Err(crate::source_analysis::AnalyzeError::Failed(
                "boom".to_owned(),
            ))
        });
        let run = spawn_with(&runs, spec(tmp.path()), analyze);
        wait_terminal(&runs, run.id());
        let err = request_cancel(&runs, run.id()).expect_err("terminal cancel");
        assert!(matches!(err, RunError::AlreadyTerminal { .. }));
    }

    #[test]
    fn unknown_run_reports_not_found() {
        let runs = AnalyzeRuns::default();
        assert!(matches!(status(&runs, "nope"), Err(RunError::NotFound(_))));
        assert!(matches!(
            request_cancel(&runs, "nope"),
            Err(RunError::NotFound(_))
        ));
    }

    #[test]
    fn concurrent_runs_are_isolated() {
        let runs = AnalyzeRuns::default();
        let tmp = tempfile::tempdir().expect("tmp");
        let analyze_a: AnalyzeFn = Arc::new(|_, _| {
            Err(crate::source_analysis::AnalyzeError::Failed(
                "a failed".to_owned(),
            ))
        });
        let analyze_b: AnalyzeFn = Arc::new(|_, _| Ok(report_fixture()));
        let run_a = spawn_with(&runs, spec(tmp.path()), analyze_a);
        let run_b = spawn_with(&runs, spec(tmp.path()), analyze_b);
        let (a, b) = (
            wait_terminal(&runs, run_a.id()),
            wait_terminal(&runs, run_b.id()),
        );
        assert_eq!(a["status"], "failed");
        assert_eq!(b["status"], "finished");
        assert_eq!(b["report"]["problem"], "a");
    }

    /// #218: the watchdog settles a run `timed_out` at the job
    /// deadline even when the pipeline only unwinds via the cancel
    /// token — the registry entry is never lost, and the cancel
    /// propagates to the driver (the Charon-kill path in production).
    #[test]
    fn job_deadline_settles_timed_out_and_propagates_cancel() {
        let runs = AnalyzeRuns::default();
        let tmp = tempfile::tempdir().expect("tmp");
        let saw_cancel = Arc::new(Mutex::new(false));
        let saw_cancel_clone = Arc::clone(&saw_cancel);
        let analyze: AnalyzeFn = Arc::new(move |_, cancel| {
            let token = cancel.expect("token");
            let deadline = Instant::now() + Duration::from_secs(10);
            while !token.is_cancelled() {
                assert!(Instant::now() < deadline, "cancel never arrived");
                std::thread::sleep(Duration::from_millis(5));
            }
            *saw_cancel_clone.lock().expect("flag") = true;
            Err(crate::source_analysis::AnalyzeError::Failed(
                "extraction cancelled".to_owned(),
            ))
        });
        let mut run_spec = spec(tmp.path());
        run_spec.job_timeout = Duration::from_millis(150);
        let run = spawn_with(&runs, run_spec, analyze);

        let status = wait_terminal(&runs, run.id());
        assert_eq!(status["status"], "timed_out");
        assert!(
            status["error"]
                .as_str()
                .is_some_and(|e| e.contains("timed out")),
            "unexpected error: {}",
            status["error"]
        );
        assert_eq!(status["job_timeout_ms"], 150);
        assert!(status["report"].is_null());
        assert_eq!(runs.active_count(), 0);
        // The watchdog raised the token before the driver unwound.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !*saw_cancel.lock().expect("flag") {
            assert!(Instant::now() < deadline, "driver never observed cancel");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// #218: a driver that ignores the cancel token and never returns
    /// still cannot strand the run — the watchdog's terminal phase is
    /// final, and a late `Ok` report stays retrievable under `report`.
    #[test]
    fn job_deadline_is_final_and_late_report_stays_retrievable() {
        let runs = AnalyzeRuns::default();
        let tmp = tempfile::tempdir().expect("tmp");
        let analyze: AnalyzeFn = Arc::new(|_, _| {
            // Outlives the 150 ms job budget; ignores the cancel token
            // the way an in-process stage (lowering/binding) would.
            std::thread::sleep(Duration::from_millis(500));
            Ok(report_fixture())
        });
        let mut run_spec = spec(tmp.path());
        run_spec.job_timeout = Duration::from_millis(150);
        let run = spawn_with(&runs, run_spec, analyze);

        let status = wait_terminal(&runs, run.id());
        assert_eq!(status["status"], "timed_out");
        assert!(status["report"].is_null(), "report not yet stored");

        // Once the detached worker finishes, its report is attached —
        // the phase stays `timed_out` (first terminal writer wins).
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let current = super::status(&runs, run.id()).expect("status");
            if current["report"].is_object() {
                assert_eq!(current["status"], "timed_out");
                assert_eq!(current["report"]["problem"], "a");
                break;
            }
            assert!(Instant::now() < deadline, "late report never stored");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// #218: a panicking pipeline settles `failed` instead of leaving
    /// the run `running` in the registry forever.
    #[test]
    fn panicking_driver_settles_failed() {
        let runs = AnalyzeRuns::default();
        let tmp = tempfile::tempdir().expect("tmp");
        let analyze: AnalyzeFn = Arc::new(|_, _| panic!("driver blew up"));
        let run = spawn_with(&runs, spec(tmp.path()), analyze);
        let status = wait_terminal(&runs, run.id());
        assert_eq!(status["status"], "failed");
        assert_eq!(status["error"], "analysis worker panicked");
    }

    /// #218: request/env/default resolution order for the job budget.
    #[test]
    fn job_timeout_resolution_prefers_param() {
        assert_eq!(job_timeout(Some(42)), Duration::from_secs(42));
        // No param: env may or may not be set in the environment, but
        // the result is always a positive duration.
        assert!(job_timeout(None) > Duration::ZERO);
        // A zero param is rejected like an unset one.
        assert_eq!(job_timeout(Some(0)), job_timeout(None));
    }

    /// #265: a report too large to inline in `status` is served through
    /// `report` pages whose reassembled bytes equal the canonical JSON,
    /// and every page stays below the IPC frame limit.
    #[test]
    fn large_report_pages_reassemble_under_frame_limit() {
        let runs = AnalyzeRuns::default();
        let tmp = tempfile::tempdir().expect("tmp");
        let analyze: AnalyzeFn = Arc::new(|_, _| Ok(report_fixture()));
        let run = spawn_with(&runs, spec(tmp.path()), analyze);
        wait_terminal(&runs, run.id());

        let big = serde_json::json!({
            "pad": "x".repeat(STATUS_INLINE_REPORT_LIMIT + 64),
        })
        .to_string();
        *run.result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(ReportPayload::Json(Arc::from(big.as_str())));

        let status = status(&runs, run.id()).expect("status");
        assert_eq!(status["status"], "finished");
        assert_eq!(status["report_available"], true);
        assert_eq!(status["report_bytes"], big.len() as u64);
        assert!(status["report"].is_null(), "large report must not inline");

        let mut offset = 0_u64;
        let mut assembled = String::new();
        loop {
            let page = report(&runs, run.id(), offset, None).expect("report page");
            assert_eq!(page["offset"], offset);
            assert_eq!(page["total_bytes"], big.len() as u64);
            assert!(
                serde_json::to_vec(&page).expect("encode page").len()
                    < ac_ipc::protocol::MAX_FRAME_SIZE,
                "report page must stay under the IPC frame limit"
            );
            assembled.push_str(page["data"].as_str().expect("data"));
            if page["eof"].as_bool() == Some(true) {
                break;
            }
            let next = page["next_offset"].as_u64().expect("next_offset");
            assert!(next > offset, "page must advance");
            offset = next;
        }
        assert_eq!(assembled, big);
        let parsed: Value = serde_json::from_str(&assembled).expect("assembled JSON");
        assert_eq!(
            parsed["pad"].as_str().expect("pad").len(),
            STATUS_INLINE_REPORT_LIMIT + 64
        );
    }

    /// #265: `report` rejects runs without a produced report and bad
    /// offsets instead of hanging the caller.
    #[test]
    fn report_requires_report_and_valid_offset() {
        let runs = AnalyzeRuns::default();
        let tmp = tempfile::tempdir().expect("tmp");
        let analyze: AnalyzeFn = Arc::new(|_, _| {
            Err(crate::source_analysis::AnalyzeError::Failed(
                "boom".to_owned(),
            ))
        });
        let run = spawn_with(&runs, spec(tmp.path()), analyze);
        wait_terminal(&runs, run.id());
        assert!(matches!(
            report(&runs, run.id(), 0, None),
            Err(RunError::InvalidRequest(_))
        ));
        assert!(matches!(
            report(&runs, "nope", 0, None),
            Err(RunError::NotFound(_))
        ));
    }

    /// Page ends never split a UTF-8 code point, even for tiny `max`.
    #[test]
    fn report_chunk_end_respects_utf8_boundaries() {
        let json = "aéb";
        assert_eq!(report_chunk_end(json, 0, 1), 1);
        // `offset=1` starts 'é' (2 bytes); a 1-byte page must extend to
        // the next boundary rather than emit invalid UTF-8.
        assert_eq!(report_chunk_end(json, 1, 1), 3);
        assert_eq!(report_chunk_end(json, 3, 4), 4);
    }

    /// #426: a registry with a report dir spills the canonical JSON
    /// to `<dir>/<run>.json` at settle time; `status` still inlines
    /// small reports and `report` pages the same bytes back.
    #[test]
    fn spilled_report_stays_retrievable_from_disk() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path().join("analyze-reports");
        let runs = AnalyzeRuns::with_report_dir(Some(dir.clone()));
        let analyze: AnalyzeFn = Arc::new(|_, _| Ok(report_fixture()));
        let run = spawn_with(&runs, spec(tmp.path()), analyze);

        let status = wait_terminal(&runs, run.id());
        assert_eq!(status["status"], "finished");
        assert_eq!(status["report_available"], true);
        assert!(status["report"].is_object(), "small spill still inlines");

        let spilled = dir.join(format!("{}.json", run.id()));
        let on_disk = std::fs::read_to_string(&spilled).expect("spilled report exists");
        let parsed: Value = serde_json::from_str(&on_disk).expect("spill parses");
        assert_eq!(parsed["problem"], status["report"]["problem"]);

        let page = report(&runs, run.id(), 0, None).expect("report page");
        assert_eq!(page["eof"], true);
        assert_eq!(page["data"].as_str(), Some(on_disk.as_str()));
    }

    /// #426: the startup sweep drops orphaned spills (run ids do not
    /// survive a daemon restart) but leaves unrelated files alone.
    #[test]
    fn sweep_report_dir_drops_only_orphan_spills() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path().to_path_buf();
        std::fs::write(dir.join("analysis-old.json"), "{}").expect("orphan");
        std::fs::write(dir.join(".analysis-old.tmp"), "{}").expect("stale tmp");
        std::fs::write(dir.join("keep.txt"), "x").expect("unrelated");

        let runs = AnalyzeRuns::with_report_dir(Some(dir.clone()));
        runs.sweep_report_dir();

        assert!(!dir.join("analysis-old.json").exists());
        assert!(!dir.join(".analysis-old.tmp").exists());
        assert!(dir.join("keep.txt").exists());
    }

    /// Minimal report for lifecycle tests — assembly is covered by
    /// `source_analysis`'s own contract tests.
    fn report_fixture() -> SourceAnalyzeReport {
        use ac_llbc_lowering::lower_str;
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ac-binding/tests/fixtures/edge/paths.llbc"
        );
        let text = std::fs::read_to_string(path).expect("read fixture");
        let program = lower_str(&text).expect("lower fixture").program;
        let session = SessionId::new("s1");
        let spec_json = serde_json::json!({
            "schema_version": "ac-spec/1",
            "problem": {"id": "a", "version": "test"},
            "language": "en",
            "symbols": [
                {"id": "N", "display": "N"},
                {"id": "X", "display": "X_i"},
                {"id": "I", "display": "i"}
            ],
            "input": {
                "kind": "sequence",
                "items": [
                    {"kind": "scalar", "symbol": "N", "encoding": "integer"},
                    {
                        "kind": "repeat",
                        "count": {"op": "var", "base": "N"},
                        "index": "I",
                        "body": {"kind": "scalar", "symbol": "X", "encoding": "integer"}
                    }
                ]
            }
        });
        let spec: ac_spec::ProblemSpec = serde_json::from_value(spec_json).expect("spec parses");
        crate::source_analysis::assemble_source_report(
            Some(&session),
            "a",
            Some("abc351_a"),
            PathBuf::from("/tmp/a/analysis/spec.json"),
            &spec,
            &program,
            crate::source_analysis::ExtractionInfo {
                kind: "test".to_owned(),
                entry: None,
                files: 1,
                snapshot_digest: "0".repeat(64),
                charon_version: "test".to_owned(),
                toolchain_version: "test".to_owned(),
                from_cache: false,
                elapsed_ms: 0,
                functions_lowered: 0,
                functions_opaque_body: 0,
                opaque_instructions: 0,
                lowering_diagnostics: Vec::new(),
            },
            None,
        )
    }
}
