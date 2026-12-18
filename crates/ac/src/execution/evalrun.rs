//! Daemon-side asynchronous evaluation runs (H-02/H-10, issue #77).
//!
//! `heuristic.eval` no longer blocks the IPC handler for the whole run.
//! [`spawn`] starts one orchestrator thread per evaluation target: the
//! thread owns an [`EvaluationRunner`] plus a private [`Store`] connection
//! (the store is `Send`, not `Sync`), expands plans into `trials` rows,
//! and drives them as [`JobManager`] jobs. Progress is the persisted
//! `experiments`/`trials` state — readable through
//! `heuristic.eval.status` at any time — plus the in-memory [`EvalRuns`]
//! registry that `heuristic.eval.cancel` steers.
//!
//! Trials are durable, so a run survives both client disconnect and
//! daemon restart: [`resume_interrupted`] re-spawns orchestrators for
//! experiments left `running`, and [`EvaluationRunner::run`] skips
//! terminal trials — partial results are never lost. The effective
//! candidate filter and any cancel intent are persisted in `meta` so the
//! restarted daemon re-derives the same plans and honors the cancel.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use ac_heuristic::evaluation::{
    Error, EvaluationPlan, EvaluationRunner, SeedSetManager, ToolsetHandle,
};
use ac_heuristic::experiment::selection;
use ac_heuristic::ids::ExperimentId;
use ac_heuristic::trial::TrialStatus;
use ac_services::jobs::JobManager;
use ac_services::store::Store;
use serde_json::json;

/// `meta` key prefix recording the candidate filter of the latest eval
/// request per target experiment, so a restarted daemon re-derives the
/// same plans.
const REQUEST_PREFIX: &str = "eval.request.";
/// `meta` key prefix marking a cancel intent that survives restarts.
const CANCEL_PREFIX: &str = "eval.cancel.";

/// Lifecycle phase of one orchestrated run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunPhase {
    /// Orchestrator thread is driving plans.
    Running,
    /// Every plan reached a terminal state.
    Finished,
    /// Cancellation stopped the run before all plans completed.
    Cancelled,
    /// The orchestrator hit an error (store, plan, toolset).
    Failed,
}

impl RunPhase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

/// One orchestrated evaluation: the runner doing the work plus the
/// state the status/cancel surfaces read.
pub struct EvalRun {
    runner: Arc<EvaluationRunner>,
    /// Orchestrator-level cancel flag: checked between plans so a
    /// multi-seed-set run stops instead of starting the next plan.
    cancel: AtomicBool,
    phase: Mutex<RunPhase>,
    error: Mutex<Option<String>>,
    started_at: SystemTime,
}

impl EvalRun {
    /// Requests cancellation: sets the orchestrator flag; the caller
    /// still routes through [`EvaluationRunner::cancel`] for the
    /// in-flight plan.
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// The runner driving this run's trials.
    pub fn runner(&self) -> &Arc<EvaluationRunner> {
        &self.runner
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

    /// Current phase name for events and status payloads.
    fn phase_name(&self) -> &'static str {
        self.phase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str()
    }

    fn is_active(&self) -> bool {
        *self
            .phase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            == RunPhase::Running
    }
}

/// Live orchestrator registry keyed by target experiment id (the
/// holdout id for `--holdout` evals).
#[derive(Default)]
pub struct EvalRuns {
    inner: Mutex<HashMap<String, Arc<EvalRun>>>,
}

impl EvalRuns {
    /// Returns the run registered for `experiment`, if any.
    pub fn get(&self, experiment: &str) -> Option<Arc<EvalRun>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(experiment)
            .cloned()
    }

    /// Whether `experiment` has a run still in `Running` phase.
    pub fn is_active(&self, experiment: &str) -> bool {
        self.get(experiment).is_some_and(|run| run.is_active())
    }

    /// Number of orchestrated runs still in `Running` phase — the
    /// in-flight eval count for daemon status surfaces (#93).
    pub fn active_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|run| run.is_active())
            .count()
    }

    /// Registers `run` unless `experiment` already has an active run —
    /// the check and insert are atomic so concurrent eval requests
    /// cannot both pass the daemon-side guard.
    fn try_insert(&self, experiment: &str, run: Arc<EvalRun>) -> bool {
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map
            .get(experiment)
            .is_some_and(|existing| existing.is_active())
        {
            return false;
        }
        map.insert(experiment.to_owned(), run);
        true
    }

    fn remove(&self, experiment: &str) {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(experiment);
    }
}

/// Persists the eval request (effective candidate filter) and spawns
/// the orchestrator thread running `plans` — all targeting the same
/// experiment — to completion.
///
/// The toolset handle is resolved on the calling thread so a missing
/// binary fails the request before anything is persisted or spawned.
///
/// # Errors
///
/// Returns [`Error::InvalidPlan`] for an empty plan set,
/// [`Error::ToolsetNotFound`] / [`Error::ToolsetNotReady`] /
/// [`Error::MissingBinary`] / [`Error::CorruptRecord`] from the handle
/// load, and [`Error::Store`] when the request cannot be persisted.
pub fn spawn(
    store: &Store,
    db_path: &Path,
    jobs: &Arc<JobManager>,
    work_root: &Path,
    plans: Vec<EvaluationPlan>,
    candidates: Option<&[String]>,
    runs: &EvalRuns,
) -> Result<Arc<EvalRun>, Error> {
    let Some(first) = plans.first() else {
        return Err(Error::InvalidPlan("no evaluation plans".to_owned()));
    };
    let experiment = first.id.as_str().to_owned();
    let handle = ToolsetHandle::load(store, &first.toolset)?;

    let runner = Arc::new(EvaluationRunner::new(
        Arc::clone(jobs),
        work_root.to_path_buf(),
    ));
    let run = Arc::new(EvalRun {
        runner: Arc::clone(&runner),
        cancel: AtomicBool::new(false),
        phase: Mutex::new(RunPhase::Running),
        error: Mutex::new(None),
        started_at: SystemTime::now(),
    });
    if !runs.try_insert(&experiment, Arc::clone(&run)) {
        return Err(Error::InvalidPlan(format!(
            "evaluation already running for `{experiment}`"
        )));
    }
    // Persist the request before the thread starts; on failure drop the
    // registration so the experiment is not stuck in `Running`.
    let persisted = record_request(store, &experiment, candidates).and_then(|()| {
        // A fresh eval request supersedes any earlier cancel intent.
        store
            .meta()
            .set(&cancel_key(&experiment), "0")
            .map_err(Error::from)
    });
    if let Err(err) = persisted {
        runs.remove(&experiment);
        return Err(err);
    }

    let db_path = db_path.to_path_buf();
    let plans_experiment = first.id.clone();
    // The orchestrator's private store connection must publish onto the
    // daemon's shared event bus, or `evaluation.run.*` events would be
    // invisible to IPC subscribers (#504).
    let bus = store.event_bus();
    // Announce the run on the request-scoped store (same shared bus) so
    // observers see `running` before the first trial settles.
    let _ = store.events().append(
        "evaluation.run.started",
        json!({
            "experiment": experiment.as_str(),
            "phase": "running",
        }),
    );
    let thread_run = Arc::clone(&run);
    std::thread::spawn(move || {
        orchestrate(
            db_path,
            bus,
            runner,
            handle,
            plans,
            thread_run,
            plans_experiment,
        );
    });
    Ok(run)
}

/// Re-spawns orchestrators for evaluations interrupted by a previous
/// daemon lifetime (AC-06/H-10). Runs after
/// [`ExperimentManager::recover`](ac_heuristic::experiment::manager::ExperimentManager::recover)
/// has requeued dead-job trials, so resumed runs pick up exactly the
/// non-terminal remainder. Experiments with a persisted cancel intent
/// are settled instead of resumed. `running` experiments always resume;
/// `completed` experiments resume only when an eval request was recorded
/// and [`coverage_complete`] proves planned trials are missing — the
/// shape `recover` leaves when the daemon died between plans. Returns
/// the number of runs started.
///
/// Without a job manager nothing can execute; trials stay resumable
/// for a later `heuristic.eval` once jobs are available.
pub fn resume_interrupted(
    store: &Store,
    db_path: &Path,
    jobs: Option<&Arc<JobManager>>,
    work_root: &Path,
    runs: &EvalRuns,
) -> usize {
    let Some(jobs) = jobs else {
        return 0;
    };
    let records = match store.experiments().list_by_session(None) {
        Ok(records) => records,
        Err(err) => {
            eprintln!("ac daemon: cannot list experiments for eval resume: {err}");
            return 0;
        }
    };
    let mut resumed = 0;
    for record in records {
        let running = record.status == "running";
        let completed = record.status == "completed";
        if !running && !completed {
            continue;
        }
        let experiment = ExperimentId::new(record.id.clone());
        if runs.is_active(experiment.as_str()) {
            continue;
        }
        if cancel_requested(store, experiment.as_str()).unwrap_or(false) {
            // Honor the persisted cancel: settle trials and mark the
            // experiment cancelled rather than resuming it.
            if running {
                let runner = EvaluationRunner::new(Arc::clone(jobs), work_root.to_path_buf());
                if let Err(err) = runner.cancel(store, &experiment) {
                    eprintln!(
                        "ac daemon: cannot settle cancelled experiment `{}`: {err}",
                        experiment.as_str()
                    );
                }
            }
            continue;
        }
        // `ExperimentManager::recover` settles an experiment `completed`
        // once every *persisted* trial is terminal — which also happens
        // when the daemon died between plans, before later plans ever
        // expanded their trials. Only eval-requested experiments can
        // prove that coverage is incomplete; anything else stays put.
        if completed {
            let requested = store
                .meta()
                .get(&format!("{REQUEST_PREFIX}{}", record.id))
                .ok()
                .flatten()
                .is_some();
            if !requested {
                continue;
            }
        }
        match resume_plans(store, &experiment) {
            Ok(plans) if !plans.is_empty() => {
                if completed {
                    let complete = match coverage_complete(store, &plans) {
                        Ok(complete) => complete,
                        Err(err) => {
                            eprintln!(
                                "ac daemon: cannot verify eval coverage for `{}`: {err}",
                                experiment.as_str()
                            );
                            true
                        }
                    };
                    if complete {
                        continue;
                    }
                }
                match spawn(store, db_path, jobs, work_root, plans, None, runs) {
                    Ok(_) => resumed += 1,
                    Err(err) => eprintln!(
                        "ac daemon: cannot resume experiment `{}`: {err}",
                        experiment.as_str()
                    ),
                }
            }
            Ok(_) => {}
            Err(err) => eprintln!(
                "ac daemon: cannot rebuild plans for experiment `{}`: {err}",
                experiment.as_str()
            ),
        }
    }
    resumed
}

/// Whether every trial the plans require already reached a terminal
/// state. Trial identity is `(candidate, seed)` — the same key
/// `expand_trials` deduplicates on — so expected coverage is the
/// candidate × seed-set product. A `false` result means the experiment
/// settled before all planned work ran.
///
/// # Errors
///
/// Returns [`Error::Store`] / [`Error::SeedSpec`] on lookup failures.
fn coverage_complete(store: &Store, plans: &[EvaluationPlan]) -> Result<bool, Error> {
    let Some(experiment) = plans.first().map(|plan| plan.id.as_str()) else {
        return Ok(true);
    };
    let mut done = BTreeSet::new();
    for record in store.trials().list_by_experiment(experiment)? {
        if TrialStatus::parse(&record.status).is_some_and(TrialStatus::is_terminal) {
            if let Ok(seed) = record.seed.parse::<u64>() {
                done.insert((record.candidate.clone(), seed));
            }
        }
    }
    let seeds = SeedSetManager::new(store);
    for plan in plans {
        let Some(seed_set) = seeds.get(&plan.seed_set)? else {
            return Ok(false);
        };
        for binding in &plan.candidates {
            for entry in &seed_set.entries {
                if !done.contains(&(binding.candidate.as_str().to_owned(), entry.seed)) {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

/// Builds the `heuristic.eval.status` payload: experiment lifecycle,
/// per-status trial counts, in-flight trials with their job state, the
/// most recent failure, and orchestrator phase/elapsed time.
///
/// # Errors
///
/// Returns [`Error::ExperimentNotFound`] when the experiment is
/// unknown and [`Error::Store`] on query failures.
pub fn status(
    store: &Store,
    runs: &EvalRuns,
    experiment: &str,
) -> Result<serde_json::Value, Error> {
    let record = store
        .experiments()
        .get(experiment)?
        .ok_or_else(|| Error::ExperimentNotFound(ExperimentId::new(experiment.to_owned())))?;
    let trials = store.trials().list_by_experiment(experiment)?;

    let mut counts = serde_json::Map::new();
    for status in ["pending", "running", "completed", "failed", "cancelled"] {
        counts.insert(
            status.to_owned(),
            json!(trials.iter().filter(|t| t.status == status).count()),
        );
    }
    counts.insert("total".to_owned(), json!(trials.len()));

    // In-flight trials with their job-manager state.
    let mut current = Vec::new();
    for trial in trials.iter().filter(|t| t.status == "running") {
        let job_status = match &trial.job_id {
            Some(job_id) => store
                .jobs()
                .get(job_id)
                .ok()
                .flatten()
                .map(|job| job.status),
            None => None,
        };
        current.push(json!({
            "trial": trial.id,
            "candidate": trial.candidate,
            "seed": trial.seed,
            "job": trial.job_id,
            "job_status": job_status,
        }));
    }

    // Most recent failed trial, when any.
    let last_error = trials
        .iter()
        .filter(|t| t.status == "failed")
        .max_by_key(|t| t.finished_at.unwrap_or(0))
        .map(|t| {
            json!({
                "trial": t.id,
                "candidate": t.candidate,
                "seed": t.seed,
                "failure": t.failure,
                "detail": t.failure_detail,
                "finished_at": t.finished_at,
            })
        });

    // Elapsed: active runs measure from orchestrator spawn; finished
    // experiments measure first-trial-start → finish.
    let now_ms = unix_millis_now();
    let run_json = runs.get(experiment).map(|run| {
        let (phase, error) = run.snapshot();
        json!({
            "phase": phase.as_str(),
            "started_at": system_time_millis(run.started_at),
            "elapsed_ms": now_ms.saturating_sub(system_time_millis(run.started_at)),
            "error": error,
        })
    });
    let first_started = trials.iter().filter_map(|t| t.started_at).min();
    let elapsed_ms = match runs.get(experiment) {
        Some(run) if run.is_active() => {
            run_json.as_ref().and_then(|run| run["elapsed_ms"].as_i64())
        }
        _ => record
            .finished_at
            .zip(first_started)
            .map(|(finished, started)| finished.saturating_sub(started)),
    };

    Ok(json!({
        "experiment": experiment,
        "status": record.status,
        "created_at": record.created_at,
        "finished_at": record.finished_at,
        "elapsed_ms": elapsed_ms,
        "run": run_json,
        "counts": serde_json::Value::Object(counts),
        "current": current,
        "last_error": last_error,
    }))
}

/// Drives `plans` in order on the orchestrator's private store
/// connection, stopping before the next plan once cancellation was
/// requested. A stop settles the experiment as `cancelled` — later
/// plans were never expanded, so their coverage is honestly absent.
fn run_plans(
    db_path: &Path,
    bus: &ac_services::events::EventBus,
    runner: &EvaluationRunner,
    handle: &ToolsetHandle,
    plans: &[EvaluationPlan],
    run: &EvalRun,
) -> Result<(), Error> {
    let store = open_store(db_path, bus)?;
    for plan in plans {
        if run.cancel.load(Ordering::Relaxed) {
            runner.cancel(&store, &plan.id)?;
            // The last finished plan may have marked the experiment
            // `completed`, but later plans never ran — report the
            // honest partial outcome.
            if store
                .experiments()
                .get(plan.id.as_str())?
                .is_some_and(|record| record.status == "completed")
            {
                store.experiments().finish(plan.id.as_str(), "cancelled")?;
                let _ = store.events().append(
                    "evaluation.cancelled",
                    json!({
                        "experiment": plan.id.as_str(),
                        "partial": true,
                    }),
                );
            }
            break;
        }
        runner.run(&store, plan, handle)?;
    }
    Ok(())
}

/// Orchestrator thread body: run the plans, then record the terminal
/// phase and append a run-level event for diagnostics.
// Owned parameters: the thread requires `'static` values.
#[allow(clippy::needless_pass_by_value)]
fn orchestrate(
    db_path: PathBuf,
    bus: ac_services::events::EventBus,
    runner: Arc<EvaluationRunner>,
    handle: ToolsetHandle,
    plans: Vec<EvaluationPlan>,
    run: Arc<EvalRun>,
    experiment: ExperimentId,
) {
    let outcome = run_plans(&db_path, &bus, &runner, &handle, &plans, &run);
    {
        let mut phase = run
            .phase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &outcome {
            Ok(()) => {
                *phase = if run.cancel.load(Ordering::Relaxed) {
                    RunPhase::Cancelled
                } else {
                    RunPhase::Finished
                };
            }
            Err(err) => {
                *phase = RunPhase::Failed;
                *run.error
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(err.to_string());
            }
        }
    }
    if let Ok(store) = open_store(&db_path, &bus) {
        match &outcome {
            Ok(()) => {
                let _ = store.events().append(
                    "evaluation.run.finished",
                    json!({
                        "experiment": experiment.as_str(),
                        "phase": run.phase_name(),
                    }),
                );
            }
            Err(err) => {
                let _ = store.events().append(
                    "evaluation.run.failed",
                    json!({
                        "experiment": experiment.as_str(),
                        "error": err.to_string(),
                    }),
                );
            }
        }
    }
}

/// Rebuilds the plans a persisted eval request describes: the target
/// experiment's manifest plans filtered to the recorded candidate set
/// (`None` = all manifest candidates).
fn resume_plans(store: &Store, experiment: &ExperimentId) -> Result<Vec<EvaluationPlan>, Error> {
    let mut plans = selection::evaluation_plans(store, experiment, experiment)?;
    if let Some(wanted) = request_candidates(store, experiment.as_str())? {
        for plan in &mut plans {
            plan.candidates
                .retain(|binding| wanted.contains(binding.candidate.as_str()));
        }
        plans.retain(|plan| !plan.candidates.is_empty());
    }
    Ok(plans)
}

/// Records the effective candidate filter of an eval request. `None`
/// means every manifest candidate.
fn record_request(
    store: &Store,
    experiment: &str,
    candidates: Option<&[String]>,
) -> Result<(), Error> {
    let value = match candidates {
        Some(list) => {
            let mut sorted = list.to_vec();
            sorted.sort();
            sorted.dedup();
            json!({ "candidates": sorted })
        }
        None => json!({ "candidates": null }),
    };
    store
        .meta()
        .set(&format!("{REQUEST_PREFIX}{experiment}"), &value.to_string())?;
    Ok(())
}

/// The recorded candidate filter for `experiment`; `None` when no
/// request was recorded or it covered all candidates.
fn request_candidates(store: &Store, experiment: &str) -> Result<Option<BTreeSet<String>>, Error> {
    let Some(raw) = store.meta().get(&format!("{REQUEST_PREFIX}{experiment}"))? else {
        return Ok(None);
    };
    let value: serde_json::Value = serde_json::from_str(&raw)?;
    let Some(list) = value["candidates"].as_array() else {
        return Ok(None);
    };
    Ok(Some(
        list.iter()
            .filter_map(|entry| entry.as_str().map(str::to_owned))
            .collect(),
    ))
}

/// Persists a cancel intent for `experiment` so a daemon restart
/// settles instead of resuming the run.
pub fn request_cancel(store: &Store, experiment: &str) -> Result<(), Error> {
    store.meta().set(&cancel_key(experiment), "1")?;
    Ok(())
}

/// Whether a persisted cancel intent exists for `experiment`.
pub fn cancel_requested(store: &Store, experiment: &str) -> Result<bool, Error> {
    Ok(store.meta().get(&cancel_key(experiment))?.as_deref() == Some("1"))
}

fn cancel_key(experiment: &str) -> String {
    format!("{CANCEL_PREFIX}{experiment}")
}

/// Opens a migrated store on `db_path` for an orchestrator thread.
fn open_store(db_path: &Path, bus: &ac_services::events::EventBus) -> Result<Store, Error> {
    let mut store = Store::open_with_bus(db_path, bus.clone())?;
    store.migrate()?;
    Ok(store)
}

fn unix_millis_now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

fn system_time_millis(time: SystemTime) -> i64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

// Fixture uses `#!/bin/sh` scripts for the fake official tools.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ac_heuristic::candidate::Candidate;
    use ac_heuristic::experiment::manager::{CandidateInput, ExperimentManager, ExperimentRequest};
    use ac_heuristic::experiment::snapshot::SnapshotMode;
    use ac_heuristic::ids::{CandidateId, EvaluationToolsetId, ProblemId, SeedSetId};
    use ac_heuristic::seed_set::{SeedKind, SeedSpec};
    use ac_services::jobs::JobManagerConfig;
    use ac_services::repos::ToolsetRecord;
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    const FAST_SOLVER: &str = "#!/bin/sh\ncat\n";
    const SLOW_SOLVER: &str = "#!/bin/sh\nsleep 0.4\ncat\n";

    /// Everything an orchestrated run needs: a file-backed store (the
    /// orchestrator opens its own connection), a job manager, a ready
    /// toolset record backed by fake official-tool scripts, and a
    /// defined experiment with `seed_sets` eval seed sets × 2 candidates.
    struct Fixture {
        _tmp: tempfile::TempDir,
        store: Store,
        db_path: PathBuf,
        jobs: Arc<JobManager>,
        work: PathBuf,
        runs: EvalRuns,
        experiment: ExperimentId,
    }

    fn script(path: &Path, body: &str) {
        std::fs::write(path, body).expect("write script");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    // Fixture construction is inherently sequential setup.
    #[allow(clippy::too_many_lines)]
    fn fixture(seed_sets: usize, solver_body: &str) -> Fixture {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let db_path = root.join("ac.db");
        let mut store = Store::open(&db_path).expect("store");
        store.migrate().expect("migrate");

        // Fake official tools under the layout `ToolsetHandle::load`
        // resolves: `<install>/src/<crate>/target/release/<bin>`.
        let release = root.join("tools/src/tools/target/release");
        std::fs::create_dir_all(&release).expect("release dir");
        script(
            &release.join("gen"),
            "#!/bin/sh\ni=0\nwhile IFS= read -r seed; do\n  printf 'in-%s\\n' \"$seed\" > \"$3/$(printf '%04d' \"$i\").txt\"\n  i=$((i+1))\ndone < \"$1\"\n",
        );
        script(
            &release.join("vis"),
            "#!/bin/sh\nscore=$(sed 's/in-//' \"$2\")\necho \"Score = $score\"\n",
        );
        store
            .toolsets()
            .insert(&ToolsetRecord {
                id: "ts-eval".to_owned(),
                contest: "ahc999".to_owned(),
                problem: "a".to_owned(),
                protocol: "batch".to_owned(),
                score_direction: "max".to_owned(),
                score_kind: "absolute".to_owned(),
                tools: json!(["Generator", "Visualizer"]),
                source_url: "https://example.test/tools.zip".to_owned(),
                archive_sha256: "ab".repeat(32),
                seeds_version: None,
                toolchain: None,
                status: "ready".to_owned(),
                failure: None,
                failure_detail: None,
                install_root: Some(root.join("tools").display().to_string()),
                config: Some(json!({
                    "contest": "ahc999",
                    "problem": "a",
                    "score_direction": "Maximize",
                    "score_kind": "Absolute",
                    "limits": {"time_limit_ms": 10_000, "memory_limit_mb": 1024},
                    "visualizer": {"LocalTool": null}
                })),
                fetched_at: None,
                created_at: 0,
                updated_at: 0,
            })
            .expect("toolset");

        let toolset = EvaluationToolsetId::new("ts-eval");
        let seed_sets: Vec<SeedSetId> = (0..seed_sets)
            .map(|index| {
                // Disjoint seed values per set so coverage is exact.
                let start = u64::try_from(index * 2 + 1).expect("seed");
                SeedSetManager::new(&store)
                    .define(
                        &toolset,
                        SeedKind::Eval,
                        &SeedSpec::Values(vec![start, start + 1]),
                    )
                    .expect("seeds")
                    .id
            })
            .collect();

        let solver_a = root.join("solver-a.sh");
        let solver_b = root.join("solver-b.sh");
        script(&solver_a, solver_body);
        script(&solver_b, solver_body);
        let candidate = |name: &str, path: &Path| CandidateInput {
            candidate: Candidate {
                id: CandidateId::new(name),
                problem: ProblemId::from_task_slug("ahc999_a").expect("valid problem"),
                source_path: path.to_path_buf(),
                source_sha256: String::new(),
                git_commit: None,
                parameters: BTreeMap::new(),
                created_at: SystemTime::UNIX_EPOCH,
            },
            build: None,
            snapshot: SnapshotMode::Reference,
        };
        let experiment = ExperimentId::new("exp-eval");
        ExperimentManager::new(&store)
            .define(&ExperimentRequest {
                id: experiment.clone(),
                session_id: None,
                problem: ProblemId::from_task_slug("ahc999_a").expect("valid problem"),
                toolset,
                seed_sets,
                candidates: vec![
                    candidate("cand-a", &solver_a),
                    candidate("cand-b", &solver_b),
                ],
                policy: None,
            })
            .expect("define");

        // Job records must live in the same database: `trials.job_id`
        // is a foreign key into `jobs`, so an in-memory job store would
        // leave `mark_running` failing silently.
        let mut job_db = ac_services::data::Database::open(&db_path).expect("job db");
        job_db.migrate().expect("job db migrate");
        let jobs = Arc::new(
            JobManager::new(
                JobManagerConfig::new(root.join("jobs")).with_bulk_concurrency(2),
                Box::new(ac_services::jobs::SqliteJobStore::new(job_db)),
            )
            .expect("jobs"),
        );
        Fixture {
            store,
            db_path,
            jobs,
            work: root.join("work"),
            runs: EvalRuns::default(),
            experiment,
            _tmp: tmp,
        }
    }

    fn plans(fx: &Fixture) -> Vec<EvaluationPlan> {
        selection::evaluation_plans(&fx.store, &fx.experiment, &fx.experiment).expect("plans")
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("timed out waiting for {what}");
    }

    fn wait_run_done(fx: &Fixture) {
        let experiment = fx.experiment.as_str().to_owned();
        let runs = &fx.runs;
        wait_for("orchestrator finish", || !runs.is_active(&experiment));
    }

    #[test]
    fn spawn_completes_and_status_reports_trials() {
        let fx = fixture(1, FAST_SOLVER);
        let run = spawn(
            &fx.store,
            &fx.db_path,
            &fx.jobs,
            &fx.work,
            plans(&fx),
            None,
            &fx.runs,
        )
        .expect("spawn");
        wait_run_done(&fx);

        let status = status(&fx.store, &fx.runs, "exp-eval").expect("status");
        assert_eq!(status["run"]["phase"], "finished", "{status}");
        assert_eq!(status["counts"]["completed"], 4, "{status}");
        assert_eq!(status["counts"]["total"], 4, "{status}");
        assert_eq!(status["status"], "completed", "{status}");
        drop(run);
    }

    #[test]
    fn second_spawn_is_rejected_while_active() {
        let fx = fixture(1, SLOW_SOLVER);
        spawn(
            &fx.store,
            &fx.db_path,
            &fx.jobs,
            &fx.work,
            plans(&fx),
            None,
            &fx.runs,
        )
        .expect("spawn");
        assert_eq!(fx.runs.active_count(), 1);
        let Err(err) = spawn(
            &fx.store,
            &fx.db_path,
            &fx.jobs,
            &fx.work,
            plans(&fx),
            None,
            &fx.runs,
        ) else {
            panic!("duplicate spawn must fail")
        };
        assert!(matches!(err, Error::InvalidPlan(_)));
        wait_run_done(&fx);
        assert_eq!(fx.runs.active_count(), 0);
    }

    #[test]
    fn cancel_settles_trials_and_experiment() {
        let fx = fixture(1, SLOW_SOLVER);
        let run = spawn(
            &fx.store,
            &fx.db_path,
            &fx.jobs,
            &fx.work,
            plans(&fx),
            None,
            &fx.runs,
        )
        .expect("spawn");
        // Wait until trials are actually in flight before cancelling.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let status = status(&fx.store, &fx.runs, "exp-eval").expect("status");
            if status["counts"]["running"].as_u64().unwrap_or(0) > 0 {
                break;
            }
            assert!(
                fx.runs.is_active("exp-eval"),
                "run ended before trials started: {status}"
            );
            assert!(Instant::now() < deadline, "timed out: {status}");
            std::thread::sleep(Duration::from_millis(20));
        }

        // Mirror the `heuristic.eval.cancel` handler: persist the
        // intent, flag the orchestrator, cancel through the runner.
        request_cancel(&fx.store, "exp-eval").expect("cancel intent");
        run.request_cancel();
        run.runner()
            .cancel(&fx.store, &fx.experiment)
            .expect("runner cancel");
        wait_run_done(&fx);

        let status = status(&fx.store, &fx.runs, "exp-eval").expect("status");
        assert_eq!(status["run"]["phase"], "cancelled");
        assert_eq!(status["status"], "cancelled");
        let counts = &status["counts"];
        assert_eq!(counts["total"], 4);
        assert_eq!(
            counts["pending"].as_u64().unwrap_or(0) + counts["running"].as_u64().unwrap_or(0),
            0,
            "no trial may be left non-terminal"
        );
        assert!(counts["cancelled"].as_u64().unwrap_or(0) > 0);
    }

    /// Simulates a daemon restart between plans: the first spawn covers
    /// only plan 1 of 2, then `resume_interrupted` on a fresh registry
    /// must detect the missing coverage and finish the remainder.
    #[test]
    fn resume_interrupted_completes_missing_plans() {
        let fx = fixture(2, FAST_SOLVER);
        let all = plans(&fx);
        assert_eq!(all.len(), 2);
        spawn(
            &fx.store,
            &fx.db_path,
            &fx.jobs,
            &fx.work,
            vec![all[0].clone()],
            None,
            &fx.runs,
        )
        .expect("spawn plan 1");
        wait_run_done(&fx);
        let first = status(&fx.store, &fx.runs, "exp-eval").expect("status");
        assert_eq!(first["counts"]["completed"], 4, "{first}");

        // "Restart": a new registry knows nothing; resume must rebuild.
        let runs = EvalRuns::default();
        let resumed = resume_interrupted(&fx.store, &fx.db_path, Some(&fx.jobs), &fx.work, &runs);
        assert_eq!(resumed, 1);
        let experiment = fx.experiment.as_str().to_owned();
        wait_for("resumed run", || !runs.is_active(&experiment));

        let status = status(&fx.store, &runs, "exp-eval").expect("status");
        assert_eq!(status["run"]["phase"], "finished");
        assert_eq!(status["counts"]["completed"], 8);
        assert_eq!(status["counts"]["total"], 8);
    }

    #[test]
    fn resume_interrupted_skips_complete_experiment() {
        let fx = fixture(1, FAST_SOLVER);
        spawn(
            &fx.store,
            &fx.db_path,
            &fx.jobs,
            &fx.work,
            plans(&fx),
            None,
            &fx.runs,
        )
        .expect("spawn");
        wait_run_done(&fx);

        let resumed = resume_interrupted(
            &fx.store,
            &fx.db_path,
            Some(&fx.jobs),
            &fx.work,
            &EvalRuns::default(),
        );
        assert_eq!(resumed, 0);
    }
}
