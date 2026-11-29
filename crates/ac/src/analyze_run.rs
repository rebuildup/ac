//! Daemon-side asynchronous source-analysis runs (#201, RA2-4).
//!
//! `source.analyze` no longer runs the Charon compile + analysis
//! pipeline inside the daemon request handler — that held the daemon
//! mutex for up to the extraction budget (default 600s) and stalled
//! every other request. [`spawn`] instead returns a run id
//! immediately; one thread per run drives
//! [`crate::source_analysis::analyze_problem_source`] under an
//! [`ac_llbc_extract::CancelToken`], and progress/result is read back
//! through [`status`] (`source.analyze.status`) and steered through
//! [`request_cancel`] (`source.analyze.cancel`).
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
//! remains retrievable until the daemon exits.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ac_llbc_extract::CancelToken;
use ac_session::session::SessionId;
use serde_json::{Value, json};

use crate::source_analysis::SourceAnalyzeReport;

/// Everything one analysis run needs, resolved by the daemon handler
/// before the thread starts (session lookup and problem-dir resolution
/// stay synchronous and cheap).
#[derive(Clone, Debug)]
pub struct AnalyzeSpec {
    /// Owning session id (report provenance).
    pub session: SessionId,
    /// Workspace directory name of the problem.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Absolute problem directory.
    pub problem_dir: PathBuf,
    /// Charon wall-clock override; the extractor default applies when
    /// `None`.
    pub timeout: Option<Duration>,
}

/// The pipeline driver, injectable so tests exercise the run lifecycle
/// without Charon. Production wires [`analyze_problem_source`]; the
/// daemon's `analyze_driver` field carries the same type for its own
/// test seam.
pub(crate) type AnalyzeFn = Arc<
    dyn Fn(&AnalyzeSpec, Option<CancelToken>) -> Result<SourceAnalyzeReport, String> + Send + Sync,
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
    /// The pipeline returned an error (spec missing, Charon absent,
    /// compile failure, …).
    Failed,
    /// Cancellation was requested and the pipeline observed the token.
    Cancelled,
}

impl RunPhase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// One orchestrated analysis: the cancel token plus the state the
/// status/cancel surfaces read.
pub struct AnalyzeRun {
    id: String,
    spec: AnalyzeSpec,
    cancel: CancelToken,
    phase: Mutex<RunPhase>,
    error: Mutex<Option<String>>,
    result: Mutex<Option<SourceAnalyzeReport>>,
    started_at: SystemTime,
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
#[derive(Default)]
pub struct AnalyzeRuns {
    inner: Mutex<HashMap<String, Arc<AnalyzeRun>>>,
}

impl AnalyzeRuns {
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

    fn insert(&self, run: Arc<AnalyzeRun>) {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(run.id.clone(), run);
    }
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
/// pipeline with the run's cancel token attached.
fn default_analyze(
    spec: &AnalyzeSpec,
    cancel: Option<CancelToken>,
) -> Result<SourceAnalyzeReport, String> {
    crate::source_analysis::analyze_problem_source(
        &spec.session,
        &spec.problem,
        spec.task.as_deref(),
        &spec.problem_dir,
        spec.timeout,
        cancel,
    )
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
    let run = Arc::new(AnalyzeRun {
        id: generate_run_id(),
        spec,
        cancel: CancelToken::new(),
        phase: Mutex::new(RunPhase::Running),
        error: Mutex::new(None),
        result: Mutex::new(None),
        started_at: SystemTime::now(),
    });
    runs.insert(Arc::clone(&run));

    let worker = Arc::clone(&run);
    std::thread::spawn(move || drive(&worker, &analyze));
    run
}

/// Worker thread body: run the pipeline, then record the terminal
/// phase. A cancel that the pipeline observed maps to `cancelled`;
/// any other error maps to `failed` — analysis failure never affects
/// other runs or daemon requests.
fn drive(run: &AnalyzeRun, analyze: &AnalyzeFn) {
    let outcome = analyze(&run.spec, Some(run.cancel.clone()));
    let mut phase = run
        .phase
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match outcome {
        Ok(report) => {
            *run.result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(report);
            *phase = RunPhase::Finished;
        }
        Err(err) => {
            *run.error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(err);
            *phase = if run.cancel.is_cancelled() {
                RunPhase::Cancelled
            } else {
                RunPhase::Failed
            };
        }
    }
}

/// Builds the `source.analyze.status` payload: run id, lifecycle
/// phase, problem/task echo, elapsed time, the terminal error when
/// failed/cancelled, and the full [`SourceAnalyzeReport`] JSON under
/// `report` once finished.
///
/// # Errors
///
/// [`RunError::NotFound`] for unknown run ids, [`RunError::Internal`]
/// on report-encoding failure.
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
        "error": error,
    });
    if phase == RunPhase::Finished {
        let report = run
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(report) = report {
            payload["report"] = serde_json::to_value(&report)
                .map_err(|err| RunError::Internal(format!("cannot encode report: {err}")))?;
        }
    }
    Ok(payload)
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
            session: SessionId::new("s1"),
            problem: "a".to_owned(),
            task: Some("abc351_a".to_owned()),
            problem_dir: dir.to_path_buf(),
            timeout: Some(Duration::from_secs(7)),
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
                Some("finished" | "failed" | "cancelled")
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
        let analyze: AnalyzeFn = Arc::new(|_, _| Err("boom".to_owned()));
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
            Err("extraction cancelled".to_owned())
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
        let analyze: AnalyzeFn = Arc::new(|_, _| Err("boom".to_owned()));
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
        let analyze_a: AnalyzeFn = Arc::new(|_, _| Err("a failed".to_owned()));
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

    /// Minimal report for lifecycle tests — assembly is covered by
    /// `source_analysis`'s own contract tests.
    fn report_fixture() -> SourceAnalyzeReport {
        use ac_llbc_lowering::lower_str;
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ac-binding/tests/fixtures/paths.llbc"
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
            &session,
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
        )
    }
}
