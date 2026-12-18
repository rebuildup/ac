//! Parallel evaluation execution (H-03, issue #30).
//!
//! [`EvaluationRunner::run`] expands an [`EvaluationPlan`] (experiment ×
//! candidates × seeds) into persisted pending trials, then executes them
//! through the official tool binaries as [`JobManager`] jobs:
//!
//! - **batch** protocol: solver job (`solver < in.txt`, stdout log becomes
//!   the answer file) followed by a scorer job (`vis|score in out`).
//! - **interactive** protocol: a single `tester` job that drives the
//!   solver; the score arrives on its stderr.
//!
//! All jobs run as [`JobClass::Bulk`] so contest-interactive work keeps
//! precedence, and concurrency/cancellation/re-adoption come from the job
//! layer for free. Workers only talk to the [`JobManager`]; every store
//! write happens on the calling thread, which keeps the `Send`-not-`Sync`
//! [`Store`] discipline intact.
//!
//! Resume: trials already terminal are skipped; stale `running`/`pending`
//! rows are re-dispatched, which makes cancellation and daemon restart
//! lossless (the `UNIQUE(experiment_id, candidate, seed)` key prevents
//! duplicate results).

// The execution internals below are reachable only through the unix arm
// of [`EvaluationRunner::run`] (ADR-0006 Phase 1); `run` fails closed on
// other targets, so they are the compiled-but-unreachable Phase 2 seam
// there.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime};

use ac_services::jobs::{JobClass, JobId, JobLimits, JobManager, JobRecord, JobSpec, StdinSpec};
use ac_services::repos::{ExperimentRecord, TrialRecord};
use ac_services::store::Store;
use serde_json::json;

use crate::evaluation::inputs::{self, InputSet};
use crate::evaluation::score::{self, EvalRole, JobOutcome, LOG_TAIL_BYTES};
use crate::evaluation::{Error, SeedSetManager};
use crate::experiment::ExperimentStatus;
use crate::ids::{CandidateId, EvaluationToolsetId, ExperimentId, ProblemId, SeedSetId, TrialId};
use crate::score::Score;
use crate::seed_set::SeedSet;
use crate::toolset::manager::PreparedToolset;
use crate::toolset::{ContestToolConfig, EvaluationLimits, ToolKind, ToolProtocol};
use crate::trial::{Trial, TrialFailure, TrialStatus};

/// Wait chunk for [`JobManager::wait`]; retried until the job is terminal
/// so jobs without a configured timeout are not cut off early.
const WAIT_CHUNK: Duration = Duration::from_secs(3600);

/// Resolved evaluation contract plus runnable tool binaries.
///
/// Build via [`ToolsetHandle::from_prepared`] right after
/// [`crate::toolset::ToolsetManager::prepare`], or [`ToolsetHandle::load`]
/// from a persisted `ready` toolset record.
#[derive(Clone, Debug)]
pub struct ToolsetHandle {
    /// Toolset identifier.
    pub id: EvaluationToolsetId,
    /// Batch vs interactive protocol.
    pub protocol: ToolProtocol,
    /// Runnable binary per tool kind.
    pub binaries: BTreeMap<ToolKind, PathBuf>,
    /// Contest limits the harness enforces around solver invocations.
    pub limits: EvaluationLimits,
}

impl ToolsetHandle {
    /// Builds a handle from a freshly prepared toolset and its contest
    /// config (limits come from `config.limits`).
    #[must_use]
    pub fn from_prepared(prepared: &PreparedToolset, config: &ContestToolConfig) -> Self {
        Self {
            id: prepared.toolset.id.clone(),
            protocol: prepared.toolset.protocol,
            binaries: prepared.binaries.clone(),
            limits: config.limits,
        }
    }

    /// Loads a handle for a persisted `ready` toolset: resolves binaries
    /// under its install root and limits from the stored contest config.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ToolsetNotFound`] / [`Error::ToolsetNotReady`],
    /// [`Error::MissingBinary`] when a declared tool has no executable,
    /// and [`Error::CorruptRecord`] on malformed stored JSON.
    pub fn load(store: &Store, id: &EvaluationToolsetId) -> Result<Self, Error> {
        let record = store
            .toolsets()
            .get(id.as_str())?
            .ok_or_else(|| Error::ToolsetNotFound(id.clone()))?;
        if record.status != "ready" {
            return Err(Error::ToolsetNotReady {
                id: id.clone(),
                status: record.status.clone(),
            });
        }
        let install_root = record
            .install_root
            .as_deref()
            .map(PathBuf::from)
            .ok_or_else(|| {
                Error::CorruptRecord(format!("toolsets.{} missing install_root", record.id))
            })?;
        let release_dir =
            crate::toolset::manager::crate_release_dir(&install_root).ok_or_else(|| {
                Error::CorruptRecord(format!(
                    "toolsets.{}: no target/release under {}",
                    record.id,
                    install_root.display()
                ))
            })?;
        let tools: std::collections::BTreeSet<ToolKind> =
            serde_json::from_value(record.tools.clone()).map_err(|err| {
                Error::CorruptRecord(format!("toolsets.{} tools: {err}", record.id))
            })?;
        let mut binaries = BTreeMap::new();
        for kind in tools {
            let path = release_dir.join(kind.binary_name());
            let canonical = path.canonicalize().map_err(|_| Error::MissingBinary {
                toolset: id.clone(),
                tool: kind,
            })?;
            binaries.insert(kind, canonical);
        }
        let protocol = match record.protocol.as_str() {
            "interactive" => ToolProtocol::Interactive,
            _ => ToolProtocol::Batch,
        };
        let limits = record
            .config
            .clone()
            .map(serde_json::from_value::<ContestToolConfig>)
            .transpose()
            .map_err(|err| Error::CorruptRecord(format!("toolsets.{} config: {err}", record.id)))?
            .map_or(EvaluationLimits::default(), |config| config.limits);
        Ok(Self {
            id: id.clone(),
            protocol,
            binaries,
            limits,
        })
    }
}

/// One solver to evaluate: a candidate id plus the executable to run.
///
/// `program` is canonicalized by the runner; `args` are passed verbatim.
/// Candidate parameter plumbing (e.g. env vars, generated flags) is #31's
/// concern — this contract deliberately stays at process level.
#[derive(Clone, Debug)]
pub struct SolverBinding {
    /// Candidate identifier recorded on every trial.
    pub candidate: CandidateId,
    /// Solver executable path.
    pub program: PathBuf,
    /// Arguments passed after `program`.
    pub args: Vec<String>,
    /// Build identity of `program` from the experiment manifest, when
    /// the candidate has a build pin. Recorded on every trial's `detail`
    /// so the source → build → trial chain is auditable (issue #76).
    pub build: Option<crate::experiment::build::SolverBuildPin>,
}

/// What to evaluate: the experiment identity plus its inputs.
#[derive(Clone, Debug)]
pub struct EvaluationPlan {
    /// Experiment identifier; also the resume key.
    pub id: ExperimentId,
    /// Owning session, persisted on the experiment record.
    pub session_id: Option<String>,
    /// Problem under evaluation.
    pub problem: ProblemId,
    /// Toolset the trials run against (must match `toolset.id`).
    pub toolset: EvaluationToolsetId,
    /// Persisted seed set to evaluate.
    pub seed_set: SeedSetId,
    /// Solvers evaluated on every seed.
    pub candidates: Vec<SolverBinding>,
}

/// Tunables for [`EvaluationRunner`].
#[derive(Clone, Copy, Debug)]
pub struct RunnerOptions {
    /// Worker threads pulling trials; each submits jobs to the
    /// [`JobManager`], whose `bulk_concurrency` cap bounds real parallelism.
    pub parallelism: usize,
    /// Per-job stdout+stderr cap forwarded to [`JobLimits`].
    pub max_output_bytes: Option<u64>,
    /// Timeout for `gen` and scorer invocations.
    pub auxiliary_timeout: Duration,
    /// Extra slack added to the contest time limit for `tester` jobs,
    /// which must also drive the protocol (spike #11 §3: testers do not
    /// enforce limits themselves).
    pub interactive_margin: Duration,
}

impl Default for RunnerOptions {
    fn default() -> Self {
        Self {
            parallelism: std::thread::available_parallelism()
                .map_or(4, std::num::NonZero::get)
                .max(1),
            max_output_bytes: Some(256 * 1024 * 1024),
            auxiliary_timeout: Duration::from_secs(300),
            interactive_margin: Duration::from_secs(30),
        }
    }
}

/// Outcome of [`EvaluationRunner::run`].
#[derive(Clone, Debug)]
pub struct RunSummary {
    /// Experiment that ran.
    pub experiment: ExperimentId,
    /// All trials of the experiment after the run (domain view).
    pub trials: Vec<Trial>,
    /// Trials that finished `completed`.
    pub completed: usize,
    /// Trials that finished `failed`.
    pub failed: usize,
    /// Trials that finished `cancelled`.
    pub cancelled: usize,
}

impl RunSummary {
    /// Trials still pending/running — nonzero only when the run was cut
    /// short by cancellation or a worker loss.
    #[must_use]
    pub fn unfinished(&self) -> usize {
        self.trials
            .iter()
            .filter(|trial| !trial.status.is_terminal())
            .count()
    }
}

/// Shared state of an in-flight run, reachable from `cancel`.
struct ActiveRun {
    /// Set by [`EvaluationRunner::cancel`]; workers stop dispatching.
    cancel: AtomicBool,
    /// Job ids registered per trial, so cancel can reach scorer-phase
    /// jobs that `trials.job_id` does not record.
    jobs: Mutex<HashMap<String, Vec<JobId>>>,
}

/// Executes evaluation plans as parallel official-tool jobs.
///
/// The runner owns an `Arc<JobManager>` (which is `Sync`) and takes
/// the [`Store`] per call, so a single instance can be shared across
/// threads — including a daemon-side orchestrator thread that outlives
/// the IPC request that started it; all database access stays on the
/// caller's thread.
pub struct EvaluationRunner {
    jobs: Arc<JobManager>,
    work_root: PathBuf,
    options: RunnerOptions,
    active: Mutex<HashMap<String, Arc<ActiveRun>>>,
}

/// A trial plus everything needed to execute it, built during expansion.
struct WorkItem {
    trial_id: String,
    candidate: CandidateId,
    seed: u64,
    input: PathBuf,
    solver: usize,
}

/// Message from a worker to the coordinator thread.
enum WorkerMsg {
    /// A job was submitted for `trial_id`; coordinator marks it running.
    Running { trial_id: String, job_id: JobId },
    /// The trial reached a terminal state.
    Outcome(Box<OutcomeMsg>),
}

/// Terminal result of one trial, produced by a worker.
struct OutcomeMsg {
    trial_id: String,
    candidate: String,
    seed: u64,
    status: TrialStatus,
    score: Option<Score>,
    failure: Option<TrialFailure>,
    failure_detail: Option<String>,
    duration_ms: Option<i64>,
    job_ids: Vec<String>,
}

/// Canonicalized solver executable + arguments.
#[derive(Clone)]
struct ResolvedSolver {
    candidate: CandidateId,
    program: PathBuf,
    args: Vec<String>,
    build: Option<crate::experiment::build::SolverBuildPin>,
}

impl EvaluationRunner {
    /// Creates a runner executing jobs through `jobs`, with per-run
    /// scratch files under `work_root` (typically `<data>/files/eval`).
    #[must_use]
    pub fn new(jobs: Arc<JobManager>, work_root: impl Into<PathBuf>) -> Self {
        Self {
            jobs,
            work_root: work_root.into(),
            options: RunnerOptions::default(),
            active: Mutex::new(HashMap::new()),
        }
    }

    /// Overrides runner options.
    #[must_use]
    pub fn with_options(mut self, options: RunnerOptions) -> Self {
        self.options = options;
        self
    }

    /// Runs (or resumes) `plan` against `toolset`, blocking until every
    /// trial reaches a terminal state or the run is cancelled.
    ///
    /// Store access happens on the calling thread; worker threads only
    /// touch the [`JobManager`]. Safe to call again with the same plan to
    /// resume — terminal trials are skipped.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnsupportedPlatform`] off unix,
    /// [`Error::InvalidPlan`] for empty/duplicate candidates or toolset
    /// mismatch, [`Error::SeedSetNotFound`] / [`Error::EmptySeedSet`],
    /// [`Error::MissingTool`] / [`Error::MissingBinary`],
    /// [`Error::Generation`] when inputs cannot be produced, and
    /// [`Error::AlreadyRunning`] on concurrent runs of one experiment.
    pub fn run(
        &self,
        store: &Store,
        plan: &EvaluationPlan,
        toolset: &ToolsetHandle,
    ) -> Result<RunSummary, Error> {
        #[cfg(not(unix))]
        {
            let _ = (store, plan, toolset);
            Err(Error::UnsupportedPlatform)
        }
        #[cfg(unix)]
        {
            self.run_unix(store, plan, toolset)
        }
    }

    /// Requests cancellation of `experiment`'s active run: registered job
    /// ids are cancelled through the [`JobManager`] and the run's cancel
    /// flag stops further dispatch. Pending trials are marked `cancelled`
    /// by the coordinator as workers drain.
    ///
    /// When no run is active in this process, persisted non-terminal trials
    /// are cancelled directly and the experiment is marked `cancelled`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] on persistence failure.
    pub fn cancel(&self, store: &Store, experiment: &ExperimentId) -> Result<(), Error> {
        let active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(experiment.as_str())
            .cloned();
        if let Some(run) = active {
            run.cancel.store(true, Ordering::Relaxed);
            let jobs: Vec<JobId> = run
                .jobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .values()
                .flatten()
                .cloned()
                .collect();
            for job in jobs {
                let _ = self.jobs.cancel(&job);
            }
            return Ok(());
        }

        // No live run: settle persisted non-terminal trials directly.
        let mut touched = false;
        for record in store.trials().list_by_experiment(experiment.as_str())? {
            match TrialStatus::parse(&record.status) {
                Some(TrialStatus::Pending) => {
                    store.trials().record_outcome(
                        &record.id,
                        TrialStatus::Cancelled.as_str(),
                        None,
                        None,
                        Some("cancelled"),
                        None,
                    )?;
                    touched = true;
                }
                Some(TrialStatus::Running) => {
                    if let Some(job) = &record.job_id {
                        let _ = self.jobs.cancel(&JobId::new(job.clone()));
                    }
                    store.trials().record_outcome(
                        &record.id,
                        TrialStatus::Cancelled.as_str(),
                        None,
                        None,
                        Some("cancelled; job result discarded"),
                        None,
                    )?;
                    touched = true;
                }
                _ => {}
            }
        }
        // Settle the experiment itself when it is still non-terminal —
        // a cancel can land before trial expansion created any rows.
        let non_terminal = store
            .experiments()
            .get(experiment.as_str())?
            .is_some_and(|record| {
                !matches!(record.status.as_str(), "completed" | "failed" | "cancelled")
            });
        if touched || non_terminal {
            store
                .experiments()
                .finish(experiment.as_str(), "cancelled")?;
            let _ = store.events().append(
                "evaluation.cancelled",
                json!({ "experiment": experiment.as_str() }),
            );
        }
        Ok(())
    }

    /// Lists an experiment's trials in domain form.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] on query failure and
    /// [`Error::CorruptRecord`] on unmappable rows.
    pub fn trials(&self, store: &Store, experiment: &ExperimentId) -> Result<Vec<Trial>, Error> {
        store
            .trials()
            .list_by_experiment(experiment.as_str())?
            .iter()
            .map(trial_from_record)
            .collect()
    }

    #[cfg(unix)]
    fn run_unix(
        &self,
        store: &Store,
        plan: &EvaluationPlan,
        toolset: &ToolsetHandle,
    ) -> Result<RunSummary, Error> {
        if plan.toolset != toolset.id {
            return Err(Error::InvalidPlan(format!(
                "plan toolset {} does not match handle {}",
                plan.toolset, toolset.id
            )));
        }
        if plan.candidates.is_empty() {
            return Err(Error::InvalidPlan("no candidates".to_owned()));
        }
        let mut seen = std::collections::BTreeSet::new();
        for binding in &plan.candidates {
            if !seen.insert(binding.candidate.as_str().to_owned()) {
                return Err(Error::InvalidPlan(format!(
                    "duplicate candidate {}",
                    binding.candidate
                )));
            }
        }

        // Resolve solver executables up front so a missing binary fails
        // before any trial row is written.
        let solvers: Vec<ResolvedSolver> = plan
            .candidates
            .iter()
            .map(|binding| {
                Ok(ResolvedSolver {
                    candidate: binding.candidate.clone(),
                    program: binding.program.canonicalize()?,
                    args: binding.args.clone(),
                    build: binding.build.clone(),
                })
            })
            .collect::<Result<_, std::io::Error>>()?;

        let seed_set = SeedSetManager::new(store)
            .get(&plan.seed_set)?
            .ok_or_else(|| Error::SeedSetNotFound(plan.seed_set.clone()))?;
        if seed_set.is_empty() {
            return Err(Error::EmptySeedSet(plan.seed_set.clone()));
        }

        // Experiment row: insert on first run, re-mark running on resume.
        ensure_experiment(store, plan, &solvers)?;

        // Register the run before the slow steps — input materialization
        // runs `gen` as a job — so `cancel` reaches the live-run path for
        // the whole execution window, not only the dispatch phase.
        let run = Arc::new(ActiveRun {
            cancel: AtomicBool::new(false),
            jobs: Mutex::new(HashMap::new()),
        });
        {
            let mut active = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if active.contains_key(plan.id.as_str()) {
                return Err(Error::AlreadyRunning(plan.id.as_str().to_owned()));
            }
            active.insert(plan.id.as_str().to_owned(), Arc::clone(&run));
        }

        // Materialize inputs once per seed set (cached by content).
        let Some(generator) = toolset.binaries.get(&ToolKind::Generator) else {
            self.release(plan.id.as_str());
            return Err(Error::MissingTool {
                toolset: toolset.id.clone(),
                tool: ToolKind::Generator,
            });
        };
        let input_dir = self
            .work_root
            .join("inputs")
            .join(safe_name(plan.seed_set.as_str()));
        let inputs = match inputs::materialize_inputs(
            &self.jobs,
            generator,
            &seed_set,
            &input_dir,
            self.options.auxiliary_timeout,
            self.options.max_output_bytes,
        ) {
            Ok(inputs) => inputs,
            Err(err) => {
                let _ = store.experiments().finish(plan.id.as_str(), "failed");
                self.release(plan.id.as_str());
                return Err(err);
            }
        };

        // Expand the seed × candidate product into pending trials,
        // skipping terminal rows (resume) and requeueing stale ones.
        let (work, dispatched) = match expand_trials(store, plan, &seed_set, &inputs, &solvers) {
            Ok(expanded) => expanded,
            Err(err) => {
                self.release(plan.id.as_str());
                return Err(err);
            }
        };

        let _ = store.events().append(
            "evaluation.started",
            json!({
                "experiment": plan.id.as_str(),
                "problem": plan.problem.task(),
                "toolset": plan.toolset.as_str(),
                "seed_set": plan.seed_set.as_str(),
                "pending": dispatched,
            }),
        );

        let summary = self.execute(store, plan, toolset, &solvers, work, &run);

        self.release(plan.id.as_str());

        summary
    }

    /// Drops `experiment`'s active-run registration.
    fn release(&self, experiment: &str) {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(experiment);
    }

    /// Drives the worker pool for one run; all store writes happen here
    /// on the calling thread.
    #[allow(clippy::too_many_arguments)]
    fn execute(
        &self,
        store: &Store,
        plan: &EvaluationPlan,
        toolset: &ToolsetHandle,
        solvers: &[ResolvedSolver],
        work: VecDeque<WorkItem>,
        run: &Arc<ActiveRun>,
    ) -> Result<RunSummary, Error> {
        let queue = Arc::new(Mutex::new(work));
        let (tx, rx) = mpsc::channel::<WorkerMsg>();
        let pending = queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        let workers = self.options.parallelism.min(pending).max(1);
        let solvers: Arc<Vec<ResolvedSolver>> = Arc::new(solvers.to_vec());

        std::thread::scope(|scope| {
            for _ in 0..workers {
                let queue = Arc::clone(&queue);
                let tx = tx.clone();
                let jobs = &self.jobs;
                let run = Arc::clone(run);
                let toolset = toolset.clone();
                let options = self.options;
                let work_root = self.work_root.clone();
                let experiment = plan.id.clone();
                let solvers = Arc::clone(&solvers);
                scope.spawn(move || {
                    worker_loop(
                        jobs,
                        &queue,
                        &tx,
                        &run,
                        &toolset,
                        options,
                        &work_root,
                        &experiment,
                        &solvers,
                    );
                });
            }
            drop(tx);

            // Coordinator: apply worker messages to the store.
            while let Ok(msg) = rx.recv() {
                apply_message(store, &plan.id, msg);
            }
        });

        // Workers exited: anything left in the queue was never
        // dispatched — cancelled runs mark it cancelled, otherwise a
        // worker loss marks it failed.
        let cancelled = run.cancel.load(Ordering::Relaxed);
        if let Ok(mut queue) = queue.lock() {
            while let Some(item) = queue.pop_front() {
                let (status, failure, detail) = if cancelled {
                    (
                        TrialStatus::Cancelled,
                        None,
                        Some("cancelled before dispatch".to_owned()),
                    )
                } else {
                    (
                        TrialStatus::Failed,
                        Some(TrialFailure::ToolError),
                        Some("evaluation worker terminated before dispatch".to_owned()),
                    )
                };
                let _ = store.trials().record_outcome(
                    &item.trial_id,
                    status.as_str(),
                    None,
                    failure.map(TrialFailure::as_str),
                    detail.as_deref(),
                    None,
                );
            }
        }

        // Finalize experiment status from the persisted trials.
        let trials = self.trials(store, &plan.id)?;
        let any_cancelled = trials
            .iter()
            .any(|trial| trial.status == TrialStatus::Cancelled);
        let status = if any_cancelled {
            ExperimentStatus::Cancelled
        } else {
            ExperimentStatus::Completed
        };
        let _ = store
            .experiments()
            .finish(plan.id.as_str(), status_str(status));
        let _ = store.events().append(
            "evaluation.finished",
            json!({
                "experiment": plan.id.as_str(),
                "status": status_str(status),
                "trials": trials.len(),
            }),
        );

        Ok(RunSummary {
            experiment: plan.id.clone(),
            completed: trials
                .iter()
                .filter(|trial| trial.status == TrialStatus::Completed)
                .count(),
            failed: trials
                .iter()
                .filter(|trial| trial.status == TrialStatus::Failed)
                .count(),
            cancelled: trials
                .iter()
                .filter(|trial| trial.status == TrialStatus::Cancelled)
                .count(),
            trials,
        })
    }
}

/// Inserts the experiment row on first run, or moves an existing one
/// back to `running` (clearing `finished_at`) for resume.
fn ensure_experiment(
    store: &Store,
    plan: &EvaluationPlan,
    solvers: &[ResolvedSolver],
) -> Result<(), Error> {
    match store.experiments().get(plan.id.as_str())? {
        Some(_) => store
            .experiments()
            .set_status(plan.id.as_str(), "running")?,
        None => store.experiments().insert(&ExperimentRecord {
            id: plan.id.as_str().to_owned(),
            session_id: plan.session_id.clone(),
            problem: plan.problem.task().to_owned(),
            toolset: plan.toolset.as_str().to_owned(),
            seed_set: plan.seed_set.as_str().to_owned(),
            candidates: solvers
                .iter()
                .map(|solver| solver.candidate.as_str().to_owned())
                .collect(),
            status: "running".to_owned(),
            created_at: 0,
            finished_at: None,
            detail: None,
            promoted_candidate: None,
        })?,
    }
    Ok(())
}

/// Applies one worker message to the store: `Running` marks the trial
/// (only while still pending — a concurrent cancel may already have
/// settled it); `Outcome` records the terminal state and emits the
/// per-trial event.
fn apply_message(store: &Store, experiment: &ExperimentId, msg: WorkerMsg) {
    match msg {
        WorkerMsg::Running { trial_id, job_id } => {
            if let Ok(Some(record)) = store.trials().get(&trial_id) {
                if record.status == TrialStatus::Pending.as_str() {
                    let _ = store.trials().mark_running(&trial_id, job_id.as_str());
                }
            }
        }
        WorkerMsg::Outcome(outcome) => {
            let _ = store.events().append(
                "evaluation.trial.finished",
                json!({
                    "experiment": experiment.as_str(),
                    "trial": outcome.trial_id,
                    "candidate": outcome.candidate,
                    "seed": outcome.seed,
                    "status": outcome.status.as_str(),
                    "score": outcome.score.map(Score::value),
                    "failure": outcome.failure.map(TrialFailure::as_str),
                    "jobs": outcome.job_ids,
                }),
            );
            let _ = store.trials().record_outcome(
                &outcome.trial_id,
                outcome.status.as_str(),
                outcome.score.map(Score::value),
                outcome.failure.map(TrialFailure::as_str),
                outcome.failure_detail.as_deref(),
                outcome.duration_ms,
            );
        }
    }
}

/// Expands the seed × candidate product into dispatchable work items,
/// inserting missing trial rows and requeueing stale non-terminal ones.
/// Terminal trials are skipped (partial resume); returns the queue plus
/// the number of trials dispatched this run.
fn expand_trials(
    store: &Store,
    plan: &EvaluationPlan,
    seed_set: &SeedSet,
    inputs: &InputSet,
    solvers: &[ResolvedSolver],
) -> Result<(VecDeque<WorkItem>, usize), Error> {
    let mut work = VecDeque::new();
    let mut dispatched = 0usize;
    let existing = store.trials().list_by_experiment(plan.id.as_str())?;
    let mut by_key: HashMap<(String, u64), TrialRecord> = HashMap::new();
    for record in existing {
        if let Ok(seed) = record.seed.parse::<u64>() {
            by_key.insert((record.candidate.clone(), seed), record);
        }
    }
    for (solver_index, solver) in solvers.iter().enumerate() {
        for (index, entry) in seed_set.entries.iter().enumerate() {
            let key = (solver.candidate.as_str().to_owned(), entry.seed);
            let trial_id = if let Some(record) = by_key.get(&key) {
                match TrialStatus::parse(&record.status) {
                    Some(status) if status.is_terminal() => continue,
                    Some(TrialStatus::Running) => {
                        store.trials().requeue(&record.id)?;
                    }
                    _ => {}
                }
                record.id.clone()
            } else {
                let id = format!(
                    "{}#{}#{}",
                    plan.id.as_str(),
                    solver.candidate.as_str(),
                    entry.seed
                );
                store.trials().insert(&TrialRecord {
                    id: id.clone(),
                    experiment_id: plan.id.as_str().to_owned(),
                    candidate: solver.candidate.as_str().to_owned(),
                    seed: entry.seed.to_string(),
                    seed_line: Some(i64::from(entry.line)),
                    status: TrialStatus::Pending.as_str().to_owned(),
                    score: None,
                    failure: None,
                    failure_detail: None,
                    job_id: None,
                    duration_ms: None,
                    started_at: None,
                    finished_at: None,
                    detail: solver.build.as_ref().map(|build| {
                        json!({
                            "solver_build_id": build.build_id.as_str(),
                            "solver_program_sha256": build.program_sha256,
                        })
                    }),
                })?;
                id
            };
            dispatched += 1;
            work.push_back(WorkItem {
                trial_id,
                candidate: solver.candidate.clone(),
                seed: entry.seed,
                input: inputs.input_path(index),
                solver: solver_index,
            });
        }
    }
    Ok((work, dispatched))
}

/// One worker's dispatch loop: pop trials until the queue drains or the
/// run is cancelled, execute each through the job manager, report back.
#[allow(clippy::too_many_arguments)]
fn worker_loop(
    jobs: &JobManager,
    queue: &Mutex<VecDeque<WorkItem>>,
    tx: &mpsc::Sender<WorkerMsg>,
    run: &Arc<ActiveRun>,
    toolset: &ToolsetHandle,
    options: RunnerOptions,
    work_root: &Path,
    experiment: &ExperimentId,
    solvers: &[ResolvedSolver],
) {
    loop {
        if run.cancel.load(Ordering::Relaxed) {
            return;
        }
        let item = queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front();
        let Some(item) = item else {
            return;
        };
        let outcome = execute_trial(
            jobs, run, toolset, options, work_root, experiment, solvers, &item, tx,
        );
        let _ = tx.send(WorkerMsg::Outcome(Box::new(outcome)));
    }
}

/// Runs one trial end to end and packages the result for the coordinator.
#[allow(clippy::too_many_arguments)]
fn execute_trial(
    jobs: &JobManager,
    run: &Arc<ActiveRun>,
    toolset: &ToolsetHandle,
    options: RunnerOptions,
    work_root: &Path,
    experiment: &ExperimentId,
    solvers: &[ResolvedSolver],
    item: &WorkItem,
    tx: &mpsc::Sender<WorkerMsg>,
) -> OutcomeMsg {
    let solver = &solvers[item.solver];
    let trial_dir = work_root.join("trials").join(safe_name(&item.trial_id));
    let _ = std::fs::create_dir_all(&trial_dir);
    let mut job_ids: Vec<String> = Vec::new();
    let mut duration = Duration::ZERO;

    match toolset.protocol {
        ToolProtocol::Batch => {
            let mut spec = solver_spec(solver, &item.input, &trial_dir, toolset.limits, options);
            spec.metadata = trial_metadata(experiment, item);
            let solver_job = match submit_and_wait(jobs, run, tx, item, spec, &mut job_ids) {
                Ok(record) => record,
                Err(msg) => return *msg,
            };
            duration += solver_job.resources.map_or(Duration::ZERO, |r| r.wall_time);
            match settle_solver(&solver_job, toolset.limits) {
                JobOutcome::Cancelled => {
                    return outcome_msg(
                        item,
                        duration,
                        &job_ids,
                        TrialStatus::Cancelled,
                        None,
                        None,
                        None,
                    );
                }
                JobOutcome::Failed { failure, detail } => {
                    return outcome_msg(
                        item,
                        duration,
                        &job_ids,
                        TrialStatus::Failed,
                        None,
                        Some(failure),
                        Some(detail),
                    );
                }
                JobOutcome::Success => {}
            }
            run_batch_scorer(
                jobs,
                run,
                tx,
                toolset,
                options,
                experiment,
                item,
                &solver_job,
                &trial_dir,
                &mut duration,
                &mut job_ids,
            )
        }
        ToolProtocol::Interactive => run_interactive_trial(
            jobs,
            run,
            tx,
            toolset,
            options,
            experiment,
            item,
            solver,
            &trial_dir,
            &mut duration,
            &mut job_ids,
        ),
    }
}

/// Interactive phase: a single `tester` job drives the solver turn by
/// turn; the score arrives on the tester's **stderr** (spike #11 §3).
#[allow(clippy::too_many_arguments)]
fn run_interactive_trial(
    jobs: &JobManager,
    run: &Arc<ActiveRun>,
    tx: &mpsc::Sender<WorkerMsg>,
    toolset: &ToolsetHandle,
    options: RunnerOptions,
    experiment: &ExperimentId,
    item: &WorkItem,
    solver: &ResolvedSolver,
    trial_dir: &Path,
    duration: &mut Duration,
    job_ids: &mut Vec<String>,
) -> OutcomeMsg {
    let tester = match toolset.binaries.get(&ToolKind::Tester) {
        Some(path) => path.clone(),
        None => {
            return outcome_msg(
                item,
                *duration,
                job_ids,
                TrialStatus::Failed,
                None,
                Some(TrialFailure::ToolError),
                Some(format!("toolset {} has no tester binary", toolset.id)),
            );
        }
    };
    let mut args = vec![solver.program.to_string_lossy().into_owned()];
    args.extend(solver.args.iter().cloned());
    // Testers do not enforce limits themselves, so the job timeout adds
    // protocol slack on top of the contest time limit.
    let timeout = toolset
        .limits
        .time_limit_ms
        .map(|ms| Duration::from_millis(ms).saturating_add(options.interactive_margin));
    let spec = JobSpec {
        program: tester,
        args,
        cwd: Some(trial_dir.to_path_buf()),
        env: BTreeMap::new(),
        stdin: Some(StdinSpec::File(item.input.clone())),
        limits: JobLimits {
            timeout,
            max_output_bytes: options.max_output_bytes,
            ..JobLimits::default()
        },
        class: JobClass::Bulk,
        metadata: trial_metadata(experiment, item),
    };
    let record = match submit_and_wait(jobs, run, tx, item, spec, job_ids) {
        Ok(record) => record,
        Err(msg) => return *msg,
    };
    *duration += record.resources.map_or(Duration::ZERO, |r| r.wall_time);
    // Interactive score arrives on the tester's stderr.
    let report = score::parse_score_report(&score::log_tail(
        &record.log_dir.join("stderr.log"),
        LOG_TAIL_BYTES,
    ));
    match settle_solver(&record, toolset.limits) {
        JobOutcome::Cancelled => outcome_msg(
            item,
            *duration,
            job_ids,
            TrialStatus::Cancelled,
            None,
            None,
            None,
        ),
        JobOutcome::Failed { failure, detail } => outcome_msg(
            item,
            *duration,
            job_ids,
            TrialStatus::Failed,
            report.score,
            Some(failure),
            Some(detail),
        ),
        JobOutcome::Success => scorer_outcome(item, *duration, job_ids, &report),
    }
}

/// Batch phase 2: run `vis`/`score` over the solver's stdout log.
#[allow(clippy::too_many_arguments)]
fn run_batch_scorer(
    jobs: &JobManager,
    run: &Arc<ActiveRun>,
    tx: &mpsc::Sender<WorkerMsg>,
    toolset: &ToolsetHandle,
    options: RunnerOptions,
    experiment: &ExperimentId,
    item: &WorkItem,
    solver_job: &JobRecord,
    trial_dir: &Path,
    duration: &mut Duration,
    job_ids: &mut Vec<String>,
) -> OutcomeMsg {
    let (program, kind) = match scorer_binary(toolset) {
        Ok(pair) => pair,
        Err(detail) => {
            return outcome_msg(
                item,
                *duration,
                job_ids,
                TrialStatus::Failed,
                None,
                Some(TrialFailure::ToolError),
                Some(detail),
            );
        }
    };
    let out_file = solver_job.log_dir.join("stdout.log");
    // `vis` doubles as scorer; `--no-vis` skips html generation. A
    // dedicated `score` binary keeps the minimal two-arg contract.
    // Older `vis` binaries predate `--no-vis` and reject the extra
    // argument (verified on ahc001, docs/verification/ahc-real-archive.md),
    // so a scoreless first attempt is retried without the flag.
    for attempt in 0..2 {
        let mut args = vec![
            item.input.to_string_lossy().into_owned(),
            out_file.to_string_lossy().into_owned(),
        ];
        if kind == ToolKind::Visualizer && attempt == 0 {
            args.push("--no-vis".to_owned());
        }
        let spec = JobSpec {
            program: program.clone(),
            args,
            cwd: Some(trial_dir.to_path_buf()),
            env: BTreeMap::new(),
            stdin: None,
            limits: JobLimits {
                timeout: Some(options.auxiliary_timeout),
                max_output_bytes: options.max_output_bytes,
                ..JobLimits::default()
            },
            class: JobClass::Bulk,
            metadata: trial_metadata(experiment, item),
        };
        let record = match submit_and_wait(jobs, run, tx, item, spec, job_ids) {
            Ok(record) => record,
            Err(msg) => return *msg,
        };
        *duration += record.resources.map_or(Duration::ZERO, |r| r.wall_time);
        match score::classify_job(&record, EvalRole::Tool) {
            JobOutcome::Cancelled => {
                return outcome_msg(
                    item,
                    *duration,
                    job_ids,
                    TrialStatus::Cancelled,
                    None,
                    None,
                    None,
                );
            }
            JobOutcome::Failed { failure, detail } => {
                return outcome_msg(
                    item,
                    *duration,
                    job_ids,
                    TrialStatus::Failed,
                    None,
                    Some(failure),
                    Some(detail),
                );
            }
            JobOutcome::Success => {
                // Batch scorer prints `Score =` (or a bare integer on
                // older tools) on stdout.
                let report = score::parse_score_report(&score::log_tail(
                    &record.log_dir.join("stdout.log"),
                    LOG_TAIL_BYTES,
                ));
                if kind == ToolKind::Visualizer && attempt == 0 && report.score.is_none() {
                    continue;
                }
                return scorer_outcome(item, *duration, job_ids, &report);
            }
        }
    }
    unreachable!("scorer loop always returns")
}

/// Picks the scoring binary: a dedicated `score` tool wins, else `vis`.
fn scorer_binary(toolset: &ToolsetHandle) -> Result<(PathBuf, ToolKind), String> {
    for kind in [ToolKind::Scorer, ToolKind::Visualizer] {
        if let Some(path) = toolset.binaries.get(&kind) {
            return Ok((path.clone(), kind));
        }
    }
    Err(format!(
        "toolset {} has no scorer (vis/score) binary",
        toolset.id
    ))
}

/// Maps a parsed scorer report to a trial outcome: missing score is a
/// tool error; diagnostic lines mark invalid output while preserving
/// the reported score; a clean report completes with the score.
fn scorer_outcome(
    item: &WorkItem,
    duration: Duration,
    job_ids: &[String],
    report: &score::ScoreReport,
) -> OutcomeMsg {
    let Some(score) = report.score else {
        return outcome_msg(
            item,
            duration,
            job_ids,
            TrialStatus::Failed,
            None,
            Some(TrialFailure::ToolError),
            Some("scorer produced no Score line".to_owned()),
        );
    };
    if report.has_diagnostics() {
        return outcome_msg(
            item,
            duration,
            job_ids,
            TrialStatus::Failed,
            Some(score),
            Some(TrialFailure::InvalidOutput),
            Some(report.diagnostics.join(" | ")),
        );
    }
    outcome_msg(
        item,
        duration,
        job_ids,
        TrialStatus::Completed,
        Some(score),
        None,
        None,
    )
}

/// Builds the outcome message for a finished trial.
fn outcome_msg(
    item: &WorkItem,
    duration: Duration,
    job_ids: &[String],
    status: TrialStatus,
    score: Option<Score>,
    failure: Option<TrialFailure>,
    failure_detail: Option<String>,
) -> OutcomeMsg {
    OutcomeMsg {
        trial_id: item.trial_id.clone(),
        candidate: item.candidate.as_str().to_owned(),
        seed: item.seed,
        status,
        score,
        failure,
        failure_detail,
        duration_ms: Some(duration_ms(duration)),
        job_ids: job_ids.to_vec(),
    }
}

/// Applies solver-side job classification plus the memory-limit check.
fn settle_solver(record: &JobRecord, limits: EvaluationLimits) -> JobOutcome {
    match score::classify_job(record, EvalRole::Solver) {
        JobOutcome::Success if memory_exceeded(record, limits.memory_limit_mb) => {
            JobOutcome::Failed {
                failure: TrialFailure::MemoryLimit,
                detail: format!(
                    "peak RSS {} MiB exceeded memory limit {} MiB",
                    record.resources.map_or(0, |r| r.peak_rss_bytes) / (1024 * 1024),
                    limits.memory_limit_mb.unwrap_or_default()
                ),
            }
        }
        outcome => outcome,
    }
}

/// Best-effort memory check. `peak_rss_bytes` is bytes on every
/// platform: the `wait4` crate already normalizes `ru_maxrss`
/// (KiB on Linux, bytes on macOS) to bytes.
fn memory_exceeded(record: &JobRecord, limit_mb: Option<u64>) -> bool {
    let (Some(limit), Some(resources)) = (limit_mb, record.resources) else {
        return false;
    };
    resources.peak_rss_bytes > limit.saturating_mul(1024 * 1024)
}

/// Builds the solver-phase `JobSpec` for a batch trial. The caller fills
/// `metadata` with the trial identity.
fn solver_spec(
    solver: &ResolvedSolver,
    input: &Path,
    trial_dir: &Path,
    limits: EvaluationLimits,
    options: RunnerOptions,
) -> JobSpec {
    JobSpec {
        program: solver.program.clone(),
        args: solver.args.clone(),
        cwd: Some(trial_dir.to_path_buf()),
        env: BTreeMap::new(),
        stdin: Some(StdinSpec::File(input.to_path_buf())),
        limits: JobLimits {
            timeout: limits.time_limit_ms.map(Duration::from_millis),
            max_output_bytes: options.max_output_bytes,
            ..JobLimits::default()
        },
        class: JobClass::Bulk,
        metadata: BTreeMap::new(),
    }
}

/// Trial identity stamped on every job of a trial for log correlation.
fn trial_metadata(experiment: &ExperimentId, item: &WorkItem) -> BTreeMap<String, String> {
    let mut metadata = BTreeMap::new();
    metadata.insert("experiment".to_owned(), experiment.as_str().to_owned());
    metadata.insert("trial".to_owned(), item.trial_id.clone());
    metadata.insert("candidate".to_owned(), item.candidate.as_str().to_owned());
    metadata.insert("seed".to_owned(), item.seed.to_string());
    metadata
}

/// Submits `spec`, registers the job for cancellation, reports `Running`,
/// and waits for the terminal record. Failures return the finished
/// [`OutcomeMsg`] directly.
fn submit_and_wait(
    jobs: &JobManager,
    run: &Arc<ActiveRun>,
    tx: &mpsc::Sender<WorkerMsg>,
    item: &WorkItem,
    spec: JobSpec,
    job_ids: &mut Vec<String>,
) -> Result<JobRecord, Box<OutcomeMsg>> {
    let fail = |failure_detail: String, job_ids: &[String]| {
        outcome_msg(
            item,
            Duration::ZERO,
            job_ids,
            TrialStatus::Failed,
            None,
            Some(TrialFailure::ToolError),
            Some(failure_detail),
        )
    };
    if run.cancel.load(Ordering::Relaxed) {
        return Err(Box::new(outcome_msg(
            item,
            Duration::ZERO,
            job_ids,
            TrialStatus::Cancelled,
            None,
            None,
            Some("cancelled before dispatch".to_owned()),
        )));
    }
    let job_id = match jobs.submit(spec) {
        Ok(id) => id,
        Err(err) => {
            return Err(Box::new(fail(format!("job submit failed: {err}"), job_ids)));
        }
    };
    job_ids.push(job_id.as_str().to_owned());
    run.jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(item.trial_id.clone())
        .or_default()
        .push(job_id.clone());
    let _ = tx.send(WorkerMsg::Running {
        trial_id: item.trial_id.clone(),
        job_id: job_id.clone(),
    });
    loop {
        match jobs.wait(&job_id, WAIT_CHUNK) {
            Ok(record) => return Ok(record),
            Err(ac_services::jobs::JobError::WaitTimeout(_)) => {}
            Err(err) => {
                return Err(Box::new(fail(format!("job wait failed: {err}"), job_ids)));
            }
        }
    }
}

/// Sanitizes an id for use as a directory name (mirrors the job
/// manager's `safe_dir_name`).
fn safe_name(id: &str) -> String {
    let sanitized: String = id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "item".to_owned()
    } else {
        sanitized
    }
}

fn duration_ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

fn system_time_from_millis(ms: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

fn status_str(status: ExperimentStatus) -> &'static str {
    match status {
        ExperimentStatus::Planned => "planned",
        ExperimentStatus::Running => "running",
        ExperimentStatus::Completed => "completed",
        ExperimentStatus::Failed => "failed",
        ExperimentStatus::Cancelled => "cancelled",
    }
}

/// Maps a persisted [`TrialRecord`] to the domain [`Trial`].
pub(crate) fn trial_from_record(record: &TrialRecord) -> Result<Trial, Error> {
    Ok(Trial {
        id: TrialId::new(record.id.clone()),
        experiment: ExperimentId::new(record.experiment_id.clone()),
        candidate: CandidateId::new(record.candidate.clone()),
        seed: record.seed.parse::<u64>().map_err(|_| {
            Error::CorruptRecord(format!("trials.{} seed {:?}", record.id, record.seed))
        })?,
        seed_line: record.seed_line.and_then(|line| u32::try_from(line).ok()),
        status: TrialStatus::parse(&record.status).unwrap_or(TrialStatus::Pending),
        score: record.score.map(Score::new),
        failure: record.failure.as_deref().and_then(TrialFailure::parse),
        failure_detail: record.failure_detail.clone(),
        job: record.job_id.as_deref().map(|id| JobId::new(id.to_owned())),
        duration: record
            .duration_ms
            .map(|ms| Duration::from_millis(u64::try_from(ms).unwrap_or(0))),
        started_at: record.started_at.map(system_time_from_millis),
        finished_at: record.finished_at.map(system_time_from_millis),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::seed_set::{SeedKind, SeedSpec};
    use crate::toolset::EvaluationLimits;
    use ac_services::jobs::JobManagerConfig;
    use ac_services::repos::{ExperimentRecord, TrialRecord};
    use std::os::unix::fs::PermissionsExt;

    /// Writes an executable shell script and returns its path.
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    /// Fake `gen`: `gen <seeds.txt> -d <dir>` writes `{:04}.txt` inputs
    /// containing `in-<seed>`.
    fn fake_gen(dir: &Path) -> PathBuf {
        script(
            dir,
            "gen",
            "#!/bin/sh\ni=0\nwhile IFS= read -r seed; do\n  printf 'in-%s\\n' \"$seed\" > \"$3/$(printf '%04d' \"$i\").txt\"\n  i=$((i+1))\ndone < \"$1\"\n",
        )
    }

    /// Fake batch solver: echoes stdin (the input file) to stdout.
    fn fake_solver(dir: &Path) -> PathBuf {
        script(dir, "solver", "#!/bin/sh\ncat\n")
    }

    /// Fake `vis` scorer: derives the score from the answer content
    /// (`in-<seed>` → `<seed>`) and prints `Score =` on stdout.
    fn fake_vis(dir: &Path) -> PathBuf {
        script(
            dir,
            "vis",
            "#!/bin/sh\nscore=$(sed 's/in-//' \"$2\")\necho \"Score = $score\"\n",
        )
    }

    /// Fake old-style `vis` (ahc001): accepts exactly two arguments and
    /// prints the bare score integer — no `--no-vis`, no `Score =`.
    fn fake_vis_legacy(dir: &Path) -> PathBuf {
        script(
            dir,
            "vis-legacy",
            "#!/bin/sh\nif [ \"$#\" -ne 2 ]; then\n  echo 'Usage: vis <input> <output>' >&2\n  exit 0\nfi\necho 42\n",
        )
    }

    /// Fake `vis` that reports a diagnostic alongside the score — the
    /// official \"invalid output\" shape (spike #11 §8.2).
    fn fake_vis_invalid(dir: &Path) -> PathBuf {
        script(
            dir,
            "vis",
            "#!/bin/sh\necho 'wrong answer: malformed output'\necho 'Score = 0'\n",
        )
    }

    /// Fake `tester`: runs the solver (`$1` + args, inheriting the input
    /// file on stdin) and prints the score on **stderr** like the real
    /// interactive tester (spike #11 §3).
    fn fake_tester(dir: &Path) -> PathBuf {
        script(
            dir,
            "tester",
            "#!/bin/sh\n\"$1\" >/dev/null\necho 'Score = 99' >&2\n",
        )
    }

    fn batch_handle(dir: &Path, id: &str, vis: PathBuf) -> ToolsetHandle {
        let mut binaries = BTreeMap::new();
        binaries.insert(ToolKind::Generator, fake_gen(dir));
        binaries.insert(ToolKind::Visualizer, vis);
        ToolsetHandle {
            id: EvaluationToolsetId::new(id),
            protocol: ToolProtocol::Batch,
            binaries,
            limits: EvaluationLimits {
                time_limit_ms: Some(10_000),
                memory_limit_mb: None,
            },
        }
    }

    fn interactive_handle(dir: &Path, id: &str) -> ToolsetHandle {
        let mut binaries = BTreeMap::new();
        binaries.insert(ToolKind::Generator, fake_gen(dir));
        binaries.insert(ToolKind::Tester, fake_tester(dir));
        ToolsetHandle {
            id: EvaluationToolsetId::new(id),
            protocol: ToolProtocol::Interactive,
            binaries,
            limits: EvaluationLimits {
                time_limit_ms: Some(10_000),
                memory_limit_mb: None,
            },
        }
    }

    fn store() -> Store {
        let mut store = Store::open_in_memory().expect("store");
        store.migrate().expect("migrate");
        store
    }

    fn jobs(dir: &Path) -> JobManager {
        JobManager::in_memory(JobManagerConfig::new(dir).with_bulk_concurrency(2)).expect("jobs")
    }

    fn define_seeds(store: &Store, toolset: &EvaluationToolsetId, seeds: &[u64]) -> SeedSetId {
        SeedSetManager::new(store)
            .define(toolset, SeedKind::Eval, &SeedSpec::Values(seeds.to_vec()))
            .expect("define seeds")
            .id
    }

    fn plan(
        id: &str,
        toolset: &EvaluationToolsetId,
        seed_set: &SeedSetId,
        solver: &Path,
    ) -> EvaluationPlan {
        EvaluationPlan {
            id: ExperimentId::new(id),
            session_id: None,
            problem: ProblemId::new("ahc001", "ahc001_a").expect("valid problem"),
            toolset: toolset.clone(),
            seed_set: seed_set.clone(),
            candidates: vec![
                SolverBinding {
                    candidate: CandidateId::new("cand-a"),
                    program: solver.to_path_buf(),
                    args: Vec::new(),
                    build: None,
                },
                SolverBinding {
                    candidate: CandidateId::new("cand-b"),
                    program: solver.to_path_buf(),
                    args: Vec::new(),
                    build: None,
                },
            ],
        }
    }

    #[test]
    fn batch_run_scores_every_seed_and_candidate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = store();
        let jobs = jobs(dir.path());
        let runner = EvaluationRunner::new(Arc::new(jobs), dir.path().join("work"));
        let toolset_id = EvaluationToolsetId::new("ts-batch");
        let handle = batch_handle(dir.path(), "ts-batch", fake_vis(dir.path()));
        let seed_set = define_seeds(&store, &toolset_id, &[7, 42]);
        let solver = fake_solver(dir.path());
        let plan = plan("exp-batch", &toolset_id, &seed_set, &solver);

        let summary = runner.run(&store, &plan, &handle).expect("run");

        assert_eq!(summary.completed, 4);
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.unfinished(), 0);
        let mut scores: Vec<i64> = summary
            .trials
            .iter()
            .map(|trial| trial.score.expect("score").value())
            .collect();
        scores.sort_unstable();
        assert_eq!(scores, vec![7, 7, 42, 42]);
        assert!(
            summary
                .trials
                .iter()
                .all(|trial| trial.status == TrialStatus::Completed)
        );

        let record = store
            .experiments()
            .get("exp-batch")
            .expect("get")
            .expect("present");
        assert_eq!(record.status, "completed");
        assert!(record.finished_at.is_some());
        assert_eq!(
            store
                .trials()
                .list_by_experiment("exp-batch")
                .expect("list")
                .len(),
            4
        );

        // Re-running the same plan is a no-op: every trial is terminal.
        let again = runner.run(&store, &plan, &handle).expect("resume");
        assert_eq!(again.completed, 4);
        assert_eq!(
            store
                .trials()
                .list_by_experiment("exp-batch")
                .expect("list")
                .len(),
            4
        );
    }

    #[test]
    fn interactive_run_reads_score_from_tester_stderr() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = store();
        let jobs = jobs(dir.path());
        let runner = EvaluationRunner::new(Arc::new(jobs), dir.path().join("work"));
        let toolset_id = EvaluationToolsetId::new("ts-interactive");
        let handle = interactive_handle(dir.path(), "ts-interactive");
        let seed_set = define_seeds(&store, &toolset_id, &[3]);
        let solver = fake_solver(dir.path());
        let plan = plan("exp-interactive", &toolset_id, &seed_set, &solver);

        let summary = runner.run(&store, &plan, &handle).expect("run");

        assert_eq!(summary.completed, 2);
        assert!(
            summary
                .trials
                .iter()
                .all(|trial| trial.score == Some(Score::new(99)))
        );
    }

    #[test]
    fn batch_run_retries_legacy_vis_without_no_vis() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = store();
        let jobs = jobs(dir.path());
        let runner = EvaluationRunner::new(Arc::new(jobs), dir.path().join("work"));
        let toolset_id = EvaluationToolsetId::new("ts-legacy-vis");
        let handle = batch_handle(dir.path(), "ts-legacy-vis", fake_vis_legacy(dir.path()));
        let seed_set = define_seeds(&store, &toolset_id, &[9]);
        let solver = fake_solver(dir.path());
        let plan = plan("exp-legacy-vis", &toolset_id, &seed_set, &solver);

        let summary = runner.run(&store, &plan, &handle).expect("run");

        assert_eq!(summary.completed, 2);
        assert!(summary.trials.iter().all(|trial| {
            trial.status == TrialStatus::Completed && trial.score == Some(Score::new(42))
        }));
    }

    #[test]
    fn scorer_diagnostics_mark_invalid_output_with_score() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = store();
        let jobs = jobs(dir.path());
        let runner = EvaluationRunner::new(Arc::new(jobs), dir.path().join("work"));
        let toolset_id = EvaluationToolsetId::new("ts-invalid");
        let handle = batch_handle(dir.path(), "ts-invalid", fake_vis_invalid(dir.path()));
        let seed_set = define_seeds(&store, &toolset_id, &[1]);
        let solver = fake_solver(dir.path());
        let plan = plan("exp-invalid", &toolset_id, &seed_set, &solver);

        let summary = runner.run(&store, &plan, &handle).expect("run");

        assert_eq!(summary.failed, 2);
        assert!(summary.trials.iter().all(|trial| {
            trial.status == TrialStatus::Failed
                && trial.failure == Some(TrialFailure::InvalidOutput)
                && trial.score == Some(Score::new(0))
                && trial
                    .failure_detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("malformed output"))
        }));
    }

    #[test]
    fn solver_timeout_maps_to_time_limit_failure() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = store();
        let jobs = jobs(dir.path());
        let runner = EvaluationRunner::new(Arc::new(jobs), dir.path().join("work"));
        let toolset_id = EvaluationToolsetId::new("ts-timeout");
        let mut handle = batch_handle(dir.path(), "ts-timeout", fake_vis(dir.path()));
        handle.limits.time_limit_ms = Some(100);
        let seed_set = define_seeds(&store, &toolset_id, &[1]);
        // Solver sleeps far past the 100ms limit.
        let solver = script(dir.path(), "slow-solver", "#!/bin/sh\nsleep 30\n");
        let plan = plan("exp-timeout", &toolset_id, &seed_set, &solver);

        let summary = runner.run(&store, &plan, &handle).expect("run");

        assert_eq!(summary.failed, 2);
        assert!(summary.trials.iter().all(|trial| {
            trial.status == TrialStatus::Failed && trial.failure == Some(TrialFailure::TimeLimit)
        }));
    }

    #[test]
    fn resume_redispatches_stale_trials_and_skips_terminal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = store();
        let jobs = jobs(dir.path());
        let runner = EvaluationRunner::new(Arc::new(jobs), dir.path().join("work"));
        let toolset_id = EvaluationToolsetId::new("ts-resume");
        let handle = batch_handle(dir.path(), "ts-resume", fake_vis(dir.path()));
        let seed_set = define_seeds(&store, &toolset_id, &[5, 6]);
        let solver = fake_solver(dir.path());

        // Simulate a crashed run: one completed, one stale running, one
        // pending trial under a pre-existing experiment.
        store
            .experiments()
            .insert(&ExperimentRecord {
                id: "exp-resume".to_owned(),
                session_id: None,
                problem: "ahc001_a".to_owned(),
                toolset: toolset_id.as_str().to_owned(),
                seed_set: seed_set.as_str().to_owned(),
                candidates: vec!["cand-a".to_owned()],
                status: "running".to_owned(),
                created_at: 0,
                finished_at: None,
                detail: None,
                promoted_candidate: None,
            })
            .expect("insert experiment");
        let trial = |id: &str, candidate: &str, seed: &str, status: &str| TrialRecord {
            id: id.to_owned(),
            experiment_id: "exp-resume".to_owned(),
            candidate: candidate.to_owned(),
            seed: seed.to_owned(),
            seed_line: None,
            status: status.to_owned(),
            score: None,
            failure: None,
            failure_detail: None,
            job_id: None,
            duration_ms: None,
            started_at: None,
            finished_at: None,
            detail: None,
        };
        store
            .trials()
            .insert(&trial("t-done", "cand-a", "5", "completed"))
            .expect("insert done");
        store
            .trials()
            .record_outcome("t-done", "completed", Some(111), None, None, Some(1))
            .expect("outcome");
        store
            .trials()
            .insert(&trial("t-stale", "cand-a", "6", "running"))
            .expect("insert stale");

        // Plan with a single candidate so only cand-a × {5,6} exists.
        let mut plan = plan("exp-resume", &toolset_id, &seed_set, &solver);
        plan.candidates.truncate(1);
        let summary = runner.run(&store, &plan, &handle).expect("run");

        // cand-a/5 was terminal → skipped; cand-a/6 re-dispatched.
        // cand-b was not in the plan → never created.
        assert_eq!(summary.trials.len(), 2);
        let done = summary
            .trials
            .iter()
            .find(|trial| trial.candidate.as_str() == "cand-a" && trial.seed == 5)
            .expect("done trial");
        assert_eq!(done.score, Some(Score::new(111)));
        let resumed = summary
            .trials
            .iter()
            .find(|trial| trial.candidate.as_str() == "cand-a" && trial.seed == 6)
            .expect("resumed trial");
        assert_eq!(resumed.status, TrialStatus::Completed);
        assert_eq!(resumed.score, Some(Score::new(6)));
        assert_eq!(summary.completed, 2);
    }

    #[test]
    fn cancel_settles_active_run() {
        let dir = tempfile::tempdir().expect("tempdir");
        // File-backed store: the run thread and the cancelling thread each
        // need their own connection (Store is Send, not Sync).
        let db_path = dir.path().join("ac.db");
        let mut setup = Store::open(&db_path).expect("open");
        setup.migrate().expect("migrate");
        drop(setup);

        let jobs = jobs(dir.path());
        let runner = EvaluationRunner::new(Arc::new(jobs), dir.path().join("work"));
        let toolset_id = EvaluationToolsetId::new("ts-cancel");
        let handle = batch_handle(dir.path(), "ts-cancel", fake_vis(dir.path()));
        let solver = script(dir.path(), "slow", "#!/bin/sh\nsleep 30\n");

        // Seed set + plan are prepared up front; each thread opens its own
        // store connection because `Store` is Send but not Sync.
        let seed_set = {
            let mut store = Store::open(&db_path).expect("open prep store");
            store.migrate().expect("migrate prep store");
            define_seeds(&store, &toolset_id, &[1, 2, 3, 4])
        };
        let plan = plan("exp-cancel", &toolset_id, &seed_set, &solver);

        std::thread::scope(|scope| {
            let run_db = db_path.clone();
            let runner_ref = &runner;
            let plan_ref = &plan;
            let handle_ref = &handle;
            let run_handle = scope.spawn(move || {
                let mut store = Store::open(&run_db).expect("open run store");
                store.migrate().expect("migrate run store");
                runner_ref.run(&store, plan_ref, handle_ref)
            });

            // Wait until at least one trial is running, then cancel.
            let mut cancel_store = Store::open(&db_path).expect("open cancel store");
            cancel_store.migrate().expect("migrate cancel store");
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            loop {
                let running = cancel_store
                    .trials()
                    .list_by_experiment("exp-cancel")
                    .map_or(0, |rows| {
                        rows.iter().filter(|row| row.status == "running").count()
                    });
                if running > 0 || std::time::Instant::now() > deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            runner
                .cancel(&cancel_store, &ExperimentId::new("exp-cancel"))
                .expect("cancel");

            let summary = run_handle.join().expect("join").expect("run result");
            assert!(
                summary.cancelled > 0,
                "expected cancelled trials: {summary:?}"
            );
            assert_eq!(summary.unfinished(), 0);
            let record = cancel_store
                .experiments()
                .get("exp-cancel")
                .expect("get")
                .expect("present");
            assert_eq!(record.status, "cancelled");
        });
    }

    #[test]
    fn cancel_without_active_run_settles_persisted_trials() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = store();
        let jobs = jobs(dir.path());
        let runner = EvaluationRunner::new(Arc::new(jobs), dir.path().join("work"));
        let toolset_id = EvaluationToolsetId::new("ts-idle-cancel");
        let seed_set = define_seeds(&store, &toolset_id, &[9]);

        store
            .experiments()
            .insert(&ExperimentRecord {
                id: "exp-idle".to_owned(),
                session_id: None,
                problem: "ahc001_a".to_owned(),
                toolset: toolset_id.as_str().to_owned(),
                seed_set: seed_set.as_str().to_owned(),
                candidates: vec!["cand-a".to_owned()],
                status: "running".to_owned(),
                created_at: 0,
                finished_at: None,
                detail: None,
                promoted_candidate: None,
            })
            .expect("insert experiment");
        store
            .trials()
            .insert(&TrialRecord {
                id: "t-pending".to_owned(),
                experiment_id: "exp-idle".to_owned(),
                candidate: "cand-a".to_owned(),
                seed: "9".to_owned(),
                seed_line: None,
                status: "pending".to_owned(),
                score: None,
                failure: None,
                failure_detail: None,
                job_id: None,
                duration_ms: None,
                started_at: None,
                finished_at: None,
                detail: None,
            })
            .expect("insert trial");

        runner
            .cancel(&store, &ExperimentId::new("exp-idle"))
            .expect("cancel");

        let trial = store
            .trials()
            .get("t-pending")
            .expect("get")
            .expect("present");
        assert_eq!(trial.status, "cancelled");
        let record = store
            .experiments()
            .get("exp-idle")
            .expect("get")
            .expect("present");
        assert_eq!(record.status, "cancelled");
    }

    #[test]
    fn missing_gen_fails_before_trials_are_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = store();
        let jobs = jobs(dir.path());
        let runner = EvaluationRunner::new(Arc::new(jobs), dir.path().join("work"));
        let toolset_id = EvaluationToolsetId::new("ts-nogen");
        let mut handle = batch_handle(dir.path(), "ts-nogen", fake_vis(dir.path()));
        handle.binaries.remove(&ToolKind::Generator);
        let seed_set = define_seeds(&store, &toolset_id, &[1]);
        let solver = fake_solver(dir.path());
        let plan = plan("exp-nogen", &toolset_id, &seed_set, &solver);

        let err = runner.run(&store, &plan, &handle).expect_err("must fail");
        assert!(matches!(err, Error::MissingTool { .. }));
        assert_eq!(
            store
                .trials()
                .list_by_experiment("exp-nogen")
                .expect("list")
                .len(),
            0
        );
    }
}
