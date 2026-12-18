//! Experiment lifecycle service (H-04, issue #31).
//!
//! [`ExperimentManager`] is the API entry point for the experiment model:
//! "run request → fixed inputs/candidates → trials → aggregation →
//! comparison → candidate selection". It owns everything *around* trial
//! execution, which stays in [`crate::evaluation::EvaluationRunner`]:
//!
//! - [`ExperimentManager::define`] turns an [`ExperimentRequest`] into a
//!   persisted experiment row plus its [`ExperimentManifest`] — the
//!   reproducibility record pinning toolset, seed sets, candidate source
//!   snapshots, solver build identities, environment, limits, and policy.
//! - [`ExperimentManager::manifest`] / [`ExperimentManager::verify`]
//!   recall and re-check the pins (drift detection for
//!   [`SnapshotMode::Reference`] sources).
//! - [`ExperimentManager::recover`] is the restart-restore entry point
//!   (AC-06/H-10): after a daemon restart it requeues trials whose jobs
//!   are provably dead, settles experiments whose trials all reached
//!   terminal states, and reports which experiments remain resumable.
//! - [`ExperimentManager::mark_artifacts_pruned`] records retention gaps
//!   explicitly on the trial row before artifact files are removed.
//!
//! Like the other managers, it borrows the [`Store`] and is used from
//! the store-owning thread (`Store` is `Send`, not `Sync`).

use std::collections::BTreeSet;
use std::time::SystemTime;

use ac_services::files::{self, fingerprint_bytes};
use ac_services::jobs::JobManager;
use ac_services::repos::{ExperimentRecord, TrialRecord};
use ac_services::store::Store;
use serde_json::json;

use crate::candidate::Candidate;
use crate::evaluation::{Error, SeedSetManager, trial_from_record};
use crate::experiment::aggregate;
use crate::experiment::build::{SolverBuild, build_identity};
use crate::experiment::contract::ScoreContract;
use crate::experiment::manifest::{
    CandidatePin, EnvInfo, ExperimentManifest, MANIFEST_FORMAT, PinReport, PinStatus,
    ProvenanceCandidate, ProvenanceReport, ProvenanceSubmission, SeedSetPin, SourcePin, ToolsetPin,
    VerifyReport,
};
use crate::experiment::policy::{self, ExperimentPolicy};
use crate::experiment::snapshot::{self, SnapshotMode};
use crate::experiment::solver_build::{self, SolverBuildSpec};
use crate::ids::{CandidateId, EvaluationToolsetId, ExperimentId, ProblemId, SeedSetId};
use crate::seed_set::SeedSet;
use crate::toolset::{ContestToolConfig, EvaluationLimits};
use crate::trial::{Trial, TrialStatus};

/// How a candidate's solver binary is supplied to [`ExperimentManager::define`].
#[derive(Clone, Debug)]
pub enum SolverBuildInput {
    /// An already-produced binary described by the caller (external or
    /// script solver); its provenance fields are recorded as given.
    Provided(SolverBuild),
    /// Compile the pinned source during `define`; requires the manager
    /// to hold a [`JobManager`] ([`ExperimentManager::with_jobs`]).
    Compile(SolverBuildSpec),
}

/// One candidate input to [`ExperimentManager::define`].
#[derive(Clone, Debug)]
pub struct CandidateInput {
    /// Candidate domain record (source path, parameters, git commit).
    pub candidate: Candidate,
    /// Solver build description or compile request, when the caller
    /// tracks builds. `None` pins source only (the source itself is
    /// what evaluation runs — script solvers).
    pub build: Option<SolverBuildInput>,
    /// Source snapshot mode; defaults to [`SnapshotMode::Reference`].
    pub snapshot: SnapshotMode,
}

/// A run request: everything needed to define a reproducible experiment.
#[derive(Clone, Debug)]
pub struct ExperimentRequest {
    /// Experiment identifier (also the resume key for the runner).
    pub id: ExperimentId,
    /// Owning session, persisted on the record.
    pub session_id: Option<String>,
    /// Problem under evaluation.
    pub problem: ProblemId,
    /// Evaluation toolset (must be persisted and `ready`).
    pub toolset: EvaluationToolsetId,
    /// Seed sets to evaluate, in order. Trials key on the seed *value*,
    /// so overlapping values across sets deduplicate naturally.
    pub seed_sets: Vec<SeedSetId>,
    /// Candidates evaluated on every seed.
    pub candidates: Vec<CandidateInput>,
    /// Policy override; `None` uses the global `meta` default (or
    /// [`ExperimentPolicy::default`]).
    pub policy: Option<ExperimentPolicy>,
}

/// Result of [`ExperimentManager::define`].
#[derive(Clone, Debug)]
pub struct DefinedExperiment {
    /// Persisted experiment row (scalar projection + `detail`).
    pub record: ExperimentRecord,
    /// The reproducibility manifest that was stored.
    pub manifest: ExperimentManifest,
}

/// Outcome of [`ExperimentManager::recover`].
#[derive(Clone, Debug, Default)]
pub struct RecoveryReport {
    /// Experiments that still have non-terminal trials and can be
    /// resumed by re-running their [`crate::evaluation::EvaluationPlan`].
    pub resumable: Vec<ExperimentId>,
    /// Experiments settled to a terminal status by recovery (all trials
    /// already terminal — typically a crash between the last trial
    /// outcome and the experiment status update).
    pub settled: Vec<ExperimentId>,
    /// Trials requeued because their recorded job is provably dead.
    pub requeued_trials: usize,
}

/// Creates, recalls, verifies, and recovers experiments.
pub struct ExperimentManager<'a> {
    store: &'a Store,
    jobs: Option<&'a JobManager>,
}

impl<'a> ExperimentManager<'a> {
    /// Creates a manager over `store`.
    #[must_use]
    pub fn new(store: &'a Store) -> Self {
        Self { store, jobs: None }
    }

    /// Attaches the [`JobManager`] used to compile candidates whose
    /// [`CandidateInput::build`] is [`SolverBuildInput::Compile`].
    #[must_use]
    pub fn with_jobs(mut self, jobs: Option<&'a JobManager>) -> Self {
        self.jobs = jobs;
        self
    }

    /// Defines an experiment: validates the request, snapshots every
    /// candidate source, pins build identities, and persists the
    /// experiment row with its manifest in `detail`.
    ///
    /// Trial rows are *not* created here — [`crate::evaluation::EvaluationRunner::run`]
    /// expands the seed × candidate product idempotently on dispatch.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidPlan`] for empty/duplicate candidates or
    /// seed sets, problem mismatches, or missing sources;
    /// [`Error::ToolsetNotFound`] / [`Error::ToolsetNotReady`] for an
    /// unusable toolset; [`Error::SeedSetNotFound`] for unknown seed
    /// sets; [`Error::Io`]/[`Error::Store`]/[`Error::Json`] on
    /// filesystem, persistence, or serialization failures.
    pub fn define(&self, request: &ExperimentRequest) -> Result<DefinedExperiment, Error> {
        validate_request(request)?;

        let toolset_record = self
            .store
            .toolsets()
            .get(request.toolset.as_str())?
            .ok_or_else(|| Error::ToolsetNotFound(request.toolset.clone()))?;
        if toolset_record.status != "ready" {
            return Err(Error::ToolsetNotReady {
                id: request.toolset.clone(),
                status: toolset_record.status.clone(),
            });
        }
        let limits = toolset_limits(&toolset_record)?;
        let seed_pins = self.resolve_seed_pins(request)?;

        let policy = match &request.policy {
            Some(policy) => policy.clone(),
            None => ExperimentPolicy::load_default(self.store)?,
        };

        let mut candidate_pins = Vec::with_capacity(request.candidates.len());
        for input in &request.candidates {
            candidate_pins.push(self.pin_candidate(&request.id, input)?);
        }

        let manifest = ExperimentManifest {
            format: MANIFEST_FORMAT,
            toolset: toolset_pin(&toolset_record),
            seed_sets: seed_pins,
            candidates: candidate_pins,
            env: EnvInfo::current(),
            limits,
            policy,
        };

        let record = ExperimentRecord {
            id: request.id.as_str().to_owned(),
            session_id: request.session_id.clone(),
            problem: request.problem.task().to_owned(),
            toolset: request.toolset.as_str().to_owned(),
            // Scalar projection keeps the first seed set; the manifest
            // carries the full list.
            seed_set: request.seed_sets[0].as_str().to_owned(),
            candidates: request
                .candidates
                .iter()
                .map(|input| input.candidate.id.as_str().to_owned())
                .collect(),
            status: "planned".to_owned(),
            created_at: 0,
            finished_at: None,
            detail: Some(serde_json::to_value(&manifest)?),
            promoted_candidate: None,
        };
        self.store.experiments().insert(&record)?;
        let _ = self.store.events().append(
            "experiment.defined",
            json!({
                "experiment": request.id.as_str(),
                "problem": request.problem.task(),
                "toolset": request.toolset.as_str(),
                "candidates": record.candidates.len(),
                "seed_sets": request.seed_sets.len(),
            }),
        );
        Ok(DefinedExperiment { record, manifest })
    }

    /// Fetches and decodes the manifest of a persisted experiment.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ExperimentNotFound`] when the experiment does not
    /// exist, [`Error::CorruptRecord`] when `detail` is absent or
    /// undecodable, and [`Error::Store`]/[`Error::Json`] otherwise.
    pub fn manifest(&self, id: &ExperimentId) -> Result<ExperimentManifest, Error> {
        let record = self
            .store
            .experiments()
            .get(id.as_str())?
            .ok_or_else(|| Error::ExperimentNotFound(id.clone()))?;
        let detail = record.detail.ok_or_else(|| {
            Error::CorruptRecord(format!("experiments.{} missing detail", record.id))
        })?;
        serde_json::from_value(detail)
            .map_err(|err| Error::CorruptRecord(format!("experiments.{} detail: {err}", record.id)))
    }

    /// Re-checks every pin of the experiment's manifest against the
    /// filesystem: candidate source snapshots (and solver binaries when
    /// pinned). `Reference` snapshots verify the *workspace* file still
    /// matches; `Copy` snapshots verify the stored copy — both detect
    /// drift identically.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ExperimentNotFound`], [`Error::CorruptRecord`],
    /// and [`Error::Io`] on unreadable pin targets.
    pub fn verify(&self, id: &ExperimentId) -> Result<VerifyReport, Error> {
        let manifest = self.manifest(id)?;
        let mut pins = Vec::new();
        for candidate in &manifest.candidates {
            pins.push(PinReport {
                candidate: candidate.id.clone(),
                pin: "source".to_owned(),
                status: check_pin(&candidate.source.path, &candidate.source.sha256)?,
            });
            if let Some(build) = &candidate.build {
                pins.push(PinReport {
                    candidate: candidate.id.clone(),
                    pin: "solver-binary".to_owned(),
                    status: check_pin(&build.program, &build.program_sha256)?,
                });
            }
        }
        // Trial → build binding: every trial that recorded a
        // `solver_build_id` must name the build id the manifest pins
        // for that candidate. Trials without a recorded id (script
        // solvers, pre-#76 runs) are skipped — absence is not proof of
        // drift, only inconsistency is.
        for record in self.store.trials().list_by_experiment(id.as_str())? {
            let Some(build_id) = trial_build_id(&record) else {
                continue;
            };
            let status = manifest
                .candidates
                .iter()
                .find(|pin| pin.id.as_str() == record.candidate)
                .and_then(|pin| pin.build.as_ref())
                .map_or(PinStatus::Drifted, |build| {
                    if build.build_id.as_str() == build_id {
                        PinStatus::Verified
                    } else {
                        PinStatus::Drifted
                    }
                });
            pins.push(PinReport {
                candidate: CandidateId::new(record.candidate.clone()),
                pin: format!("trial-build:{}", record.id),
                status,
            });
        }
        Ok(VerifyReport {
            experiment: id.clone(),
            pins,
        })
    }

    /// Reads the experiment's provenance chain (issue #76): per
    /// candidate the pinned source/build identity plus the distinct
    /// build ids its trials recorded, the promoted selection, and the
    /// linked submission records.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ExperimentNotFound`], [`Error::CorruptRecord`],
    /// and [`Error::Store`] on lookup failures.
    pub fn provenance(&self, id: &ExperimentId) -> Result<ProvenanceReport, Error> {
        let manifest = self.manifest(id)?;
        let record = self
            .store
            .experiments()
            .get(id.as_str())?
            .ok_or_else(|| Error::ExperimentNotFound(id.clone()))?;
        let trials = self.store.trials().list_by_experiment(id.as_str())?;
        let submissions = self.store.submissions().list_by_experiment(id.as_str())?;

        let mut candidates = Vec::with_capacity(manifest.candidates.len());
        for pin in &manifest.candidates {
            let mut trial_build_ids = BTreeSet::new();
            let mut trial_count = 0usize;
            for trial in &trials {
                if trial.candidate != pin.id.as_str() {
                    continue;
                }
                trial_count += 1;
                if let Some(build_id) = trial_build_id(trial) {
                    trial_build_ids.insert(build_id.to_owned());
                }
            }
            candidates.push(ProvenanceCandidate {
                candidate: pin.id.clone(),
                source_sha256: pin.source.sha256.clone(),
                build_id: pin.build.as_ref().map(|build| build.build_id.clone()),
                program_sha256: pin.build.as_ref().map(|build| build.program_sha256.clone()),
                promoted: record.promoted_candidate.as_deref() == Some(pin.id.as_str()),
                trials: trial_count,
                trial_build_ids: trial_build_ids.into_iter().collect(),
            });
        }
        Ok(ProvenanceReport {
            experiment: id.clone(),
            promoted: record.promoted_candidate.map(CandidateId::new),
            candidates,
            submissions: submissions
                .iter()
                .map(|submission| ProvenanceSubmission {
                    id: submission.id.clone(),
                    candidate: submission.candidate.clone(),
                    state: submission.state.clone(),
                    source_sha256: submission.source_sha256.clone(),
                })
                .collect(),
        })
    }

    /// Restart recovery (AC-06/H-10): scans all experiments and settles
    /// the durable state after a daemon restart.
    ///
    /// For every `planned`/`running` experiment:
    ///
    /// - trials stuck `running` whose recorded job is missing or already
    ///   terminal are [`TrialRepo::requeue`](ac_services::repos::TrialRepo::requeue)d —
    ///   the runner re-dispatches them on resume;
    /// - experiments whose trials are *all* terminal are finished with
    ///   the computed status (`cancelled` if any trial was cancelled,
    ///   else `completed`) — covering the crash window between the last
    ///   trial outcome and the status update;
    /// - everything else is reported `resumable`.
    ///
    /// Terminal experiments (`completed`/`failed`/`cancelled`) are left
    /// untouched — persisted results are never rewritten.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] on query/update failure.
    pub fn recover(&self) -> Result<RecoveryReport, Error> {
        let mut report = RecoveryReport::default();
        for record in self.store.experiments().list_by_session(None)? {
            if !matches!(record.status.as_str(), "planned" | "running") {
                continue;
            }
            let mut trials = self
                .store
                .trials()
                .list_by_experiment(&record.id)?
                .iter()
                .map(trial_from_record)
                .collect::<Result<Vec<Trial>, _>>()?;

            // Requeue running trials whose job cannot still produce a
            // result. A missing job row or a terminal job state means the
            // outcome will never arrive.
            for trial in &trials {
                if trial.status != TrialStatus::Running {
                    continue;
                }
                let Some(job_id) = &trial.job else { continue };
                let dead = match self.store.jobs().get(job_id.as_str())? {
                    None => true,
                    Some(job) => matches!(
                        job.status.as_str(),
                        "succeeded" | "failed" | "cancelled" | "lost"
                    ),
                };
                if dead {
                    self.store.trials().requeue(trial.id.as_str())?;
                    report.requeued_trials += 1;
                }
            }

            // Re-read statuses after requeue.
            trials = self
                .store
                .trials()
                .list_by_experiment(&record.id)?
                .iter()
                .map(trial_from_record)
                .collect::<Result<Vec<Trial>, _>>()?;

            let id = ExperimentId::new(record.id.clone());
            if trials.is_empty() {
                // Defined but never dispatched — resumable as-is.
                report.resumable.push(id);
                continue;
            }
            if trials.iter().all(|trial| trial.status.is_terminal()) {
                let any_cancelled = trials
                    .iter()
                    .any(|trial| trial.status == TrialStatus::Cancelled);
                let status = if any_cancelled {
                    "cancelled"
                } else {
                    "completed"
                };
                self.store.experiments().finish(&record.id, status)?;
                report.settled.push(id);
            } else {
                report.resumable.push(id);
            }
        }
        if !report.resumable.is_empty() || !report.settled.is_empty() {
            let _ = self.store.events().append(
                "experiment.recovered",
                json!({
                    "resumable": report.resumable.iter().map(ExperimentId::as_str).collect::<Vec<_>>(),
                    "settled": report.settled.iter().map(ExperimentId::as_str).collect::<Vec<_>>(),
                    "requeued_trials": report.requeued_trials,
                }),
            );
        }
        Ok(report)
    }

    /// Records an artifact-pruning gap on a trial's `detail` JSON before
    /// the retention sweeper deletes files. The trial row and score are
    /// never touched — only the explicit gap marker is added, merged
    /// into any existing detail object.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] on query/update failure.
    pub fn mark_artifacts_pruned(&self, trial: &crate::ids::TrialId) -> Result<(), Error> {
        let record =
            self.store.trials().get(trial.as_str())?.ok_or_else(|| {
                Error::CorruptRecord(format!("trials.{} missing", trial.as_str()))
            })?;
        let mut detail = record.detail.unwrap_or_else(|| json!({}));
        if let Some(object) = detail.as_object_mut() {
            object.insert("artifacts_pruned".to_owned(), json!(true));
            object.insert("artifacts_pruned_at".to_owned(), json!(unix_millis_now()));
        } else {
            detail = json!({
                "artifacts_pruned": true,
                "artifacts_pruned_at": unix_millis_now(),
            });
        }
        self.store
            .trials()
            .set_detail(trial.as_str(), Some(&detail))?;
        Ok(())
    }

    /// Lists retention actions for an experiment under its manifest
    /// policy (or an explicit override).
    ///
    /// # Errors
    ///
    /// Returns [`Error::ExperimentNotFound`], [`Error::CorruptRecord`],
    /// and [`Error::Store`]/[`Error::Json`] on lookup/decoding failures.
    pub fn retention_plan(&self, id: &ExperimentId) -> Result<Vec<policy::RetentionAction>, Error> {
        let manifest = self.manifest(id)?;
        let trials = self
            .store
            .trials()
            .list_by_experiment(id.as_str())?
            .iter()
            .map(trial_from_record)
            .collect::<Result<Vec<Trial>, _>>()?;
        Ok(policy::plan_retention(
            &trials,
            &manifest.policy,
            SystemTime::now(),
        ))
    }

    /// Selects trials for re-evaluation under the experiment's
    /// manifest policy.
    ///
    /// # Errors
    ///
    /// Same as [`ExperimentManager::retention_plan`].
    pub fn reevaluation_plan(&self, id: &ExperimentId) -> Result<Vec<crate::ids::TrialId>, Error> {
        let manifest = self.manifest(id)?;
        let trials = self
            .store
            .trials()
            .list_by_experiment(id.as_str())?
            .iter()
            .map(trial_from_record)
            .collect::<Result<Vec<Trial>, _>>()?;
        Ok(policy::select_reevaluation(
            &trials,
            &manifest.policy.reevaluation,
        ))
    }

    /// Aggregates an experiment's trials under its pinned toolset
    /// contract (resolved from the toolset record — the same contract
    /// the manifest pins).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`]/[`Error::CorruptRecord`] on lookup
    /// failures.
    pub fn aggregate(&self, id: &ExperimentId) -> Result<aggregate::ExperimentAggregate, Error> {
        let manifest = self.manifest(id)?;
        let contract = ScoreContract {
            direction: manifest.toolset.score_direction,
            kind: manifest.toolset.score_kind,
        };
        aggregate::aggregate(self.store, id, contract)
    }

    /// Resolves and validates every seed set of the request, returning
    /// their manifest pins.
    fn resolve_seed_pins(&self, request: &ExperimentRequest) -> Result<Vec<SeedSetPin>, Error> {
        let seed_manager = SeedSetManager::new(self.store);
        let mut pins = Vec::with_capacity(request.seed_sets.len());
        for id in &request.seed_sets {
            let set = seed_manager
                .get(id)?
                .ok_or_else(|| Error::SeedSetNotFound(id.clone()))?;
            if set.toolset != request.toolset {
                return Err(Error::InvalidPlan(format!(
                    "seed set {id} belongs to {}, not {}",
                    set.toolset, request.toolset
                )));
            }
            pins.push(seed_set_pin(&set));
        }
        Ok(pins)
    }

    /// Snapshots and pins one candidate input, compiling the solver
    /// first when the input requests it. The compile always reads the
    /// *pinned* path (the snapshot copy under `Copy` mode), so the
    /// recorded build provably derives from the pinned bytes.
    fn pin_candidate(
        &self,
        experiment: &ExperimentId,
        input: &CandidateInput,
    ) -> Result<CandidatePin, Error> {
        let outcome = snapshot::snapshot_source(
            self.store,
            &input.candidate.id,
            &input.candidate.source_path,
            input.snapshot,
        )?;
        let source_sha256 = outcome.fingerprint.sha256.clone();
        let build = match &input.build {
            None => None,
            Some(SolverBuildInput::Provided(build)) => Some(build_identity(build, &source_sha256)?),
            Some(SolverBuildInput::Compile(spec)) => {
                let built = self.compile_candidate_build(experiment, input, &outcome.path, spec)?;
                Some(build_identity(&built, &source_sha256)?)
            }
        };
        Ok(CandidatePin {
            id: input.candidate.id.clone(),
            problem: input.candidate.problem.clone(),
            source: SourcePin {
                path: outcome.path,
                workspace_path: outcome.workspace_path,
                mode: outcome.mode,
                sha256: outcome.fingerprint.sha256,
                byte_length: outcome.fingerprint.byte_length,
                file_ref_kind: outcome.file_ref_kind.to_owned(),
            },
            parameters: input.candidate.parameters.clone(),
            git_commit: input.candidate.git_commit.clone(),
            build,
        })
    }

    /// Compiles one candidate's pinned source into `<solver-builds>/
    /// <experiment>/<candidate>/solver` and returns the [`SolverBuild`]
    /// to pin. Requires a [`JobManager`] (see [`Self::with_jobs`]) and
    /// a file-backed store (binaries must persist for evaluation).
    fn compile_candidate_build(
        &self,
        experiment: &ExperimentId,
        input: &CandidateInput,
        pinned_source: &std::path::Path,
        spec: &SolverBuildSpec,
    ) -> Result<SolverBuild, Error> {
        let jobs = self.jobs.ok_or_else(|| {
            Error::InvalidPlan(format!(
                "candidate {} requests a solver build but no job manager is attached",
                input.candidate.id
            ))
        })?;
        let out_dir = solver_build::solver_build_dir(self.store, experiment, &input.candidate.id)
            .ok_or_else(|| {
            Error::InvalidPlan("store has no files directory for solver builds".to_owned())
        })?;
        solver_build::compile_solver(jobs, pinned_source, spec, &out_dir)
    }
}

/// Validates the structural invariants of a run request.
fn validate_request(request: &ExperimentRequest) -> Result<(), Error> {
    if request.candidates.is_empty() {
        return Err(Error::InvalidPlan("no candidates".to_owned()));
    }
    if request.seed_sets.is_empty() {
        return Err(Error::InvalidPlan("no seed sets".to_owned()));
    }
    let mut candidate_ids = BTreeSet::new();
    for input in &request.candidates {
        if input.candidate.problem != request.problem {
            return Err(Error::InvalidPlan(format!(
                "candidate {} solves {}, not {}",
                input.candidate.id, input.candidate.problem, request.problem
            )));
        }
        if !candidate_ids.insert(input.candidate.id.as_str().to_owned()) {
            return Err(Error::InvalidPlan(format!(
                "duplicate candidate {}",
                input.candidate.id
            )));
        }
    }
    let mut seed_ids = BTreeSet::new();
    for id in &request.seed_sets {
        if !seed_ids.insert(id.as_str().to_owned()) {
            return Err(Error::InvalidPlan(format!("duplicate seed set {id}")));
        }
    }
    Ok(())
}

/// Extracts the [`EvaluationLimits`] pinned into a manifest from the
/// toolset's stored contest config.
fn toolset_limits(record: &ac_services::repos::ToolsetRecord) -> Result<EvaluationLimits, Error> {
    let limits = record
        .config
        .clone()
        .map(serde_json::from_value::<ContestToolConfig>)
        .transpose()
        .map_err(|err| Error::CorruptRecord(format!("toolsets.{} config: {err}", record.id)))?
        .map_or(EvaluationLimits::default(), |config| config.limits);
    Ok(limits)
}

/// Builds the [`ToolsetPin`] from a persisted toolset record.
fn toolset_pin(record: &ac_services::repos::ToolsetRecord) -> ToolsetPin {
    let protocol = match record.protocol.as_str() {
        "interactive" => crate::toolset::ToolProtocol::Interactive,
        _ => crate::toolset::ToolProtocol::Batch,
    };
    let score_direction = match record.score_direction.as_str() {
        "min" | "minimize" => crate::toolset::ScoreDirection::Minimize,
        _ => crate::toolset::ScoreDirection::Maximize,
    };
    let score_kind = match record.score_kind.as_str() {
        "relative" | "relative-reference" | "relative_reference" => {
            crate::toolset::ScoreKind::RelativeReference
        }
        _ => crate::toolset::ScoreKind::Absolute,
    };
    ToolsetPin {
        id: EvaluationToolsetId::new(record.id.clone()),
        archive_sha256: record.archive_sha256.clone(),
        protocol,
        score_direction,
        score_kind,
        seeds_version: record.seeds_version.clone(),
        toolchain: record
            .toolchain
            .clone()
            .and_then(|value| serde_json::from_value(value).ok()),
        status: record.status.clone(),
    }
}

/// Builds the [`SeedSetPin`] for a resolved seed set.
fn seed_set_pin(set: &SeedSet) -> SeedSetPin {
    let canonical = json!({
        "id": set.id.as_str(),
        "kind": set.kind.as_str(),
        "entries": set.entries,
    });
    SeedSetPin {
        id: set.id.clone(),
        kind: set.kind,
        seed_count: set.len(),
        entries_sha256: fingerprint_bytes(canonical.to_string().as_bytes()).sha256,
    }
}

/// Extracts the `solver_build_id` a trial recorded in its `detail`
/// JSON at dispatch time (issue #76), when present.
fn trial_build_id(record: &TrialRecord) -> Option<&str> {
    record.detail.as_ref()?.get("solver_build_id")?.as_str()
}

/// Compares a pinned fingerprint against the file at `path`.
fn check_pin(path: &std::path::Path, expected_sha256: &str) -> Result<PinStatus, Error> {
    match files::fingerprint_file(path) {
        Ok(fingerprint) => Ok(if fingerprint.sha256 == expected_sha256 {
            PinStatus::Verified
        } else {
            PinStatus::Drifted
        }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(PinStatus::Missing),
        Err(err) => Err(Error::Io(err)),
    }
}

fn unix_millis_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::experiment::manifest::PinStatus;
    use crate::experiment::snapshot::SnapshotMode;
    use crate::ids::CandidateId;
    use crate::seed_set::{SeedKind, SeedSpec};
    use crate::toolset::{ScoreDirection, ScoreKind as TSK};
    use ac_services::repos::{JobRecord, ToolsetRecord, TrialRecord};
    use std::collections::BTreeMap;
    use std::time::SystemTime;

    fn migrated_store() -> Store {
        let mut store = Store::open_in_memory().expect("store");
        store.migrate().expect("migrate");
        store
    }

    fn file_store(dir: &std::path::Path) -> Store {
        let path = dir.join("state.db");
        let mut store = Store::open(&path).expect("open");
        store.migrate().expect("migrate");
        store
    }

    fn insert_toolset(store: &Store, id: &str) {
        store
            .toolsets()
            .insert(&ToolsetRecord {
                id: id.to_owned(),
                contest: "ahc001".to_owned(),
                problem: "ahc001_a".to_owned(),
                protocol: "batch".to_owned(),
                score_direction: "max".to_owned(),
                score_kind: "absolute".to_owned(),
                tools: serde_json::json!(["Generator", "Visualizer"]),
                source_url: "https://example.test/tools.zip".to_owned(),
                archive_sha256: "ab".repeat(32),
                seeds_version: None,
                toolchain: Some(serde_json::json!({
                    "rustc_version": "rustc 1.85.0",
                    "cargo_version": "cargo 1.85.0"
                })),
                status: "ready".to_owned(),
                failure: None,
                failure_detail: None,
                install_root: Some("/tmp/toolset".to_owned()),
                config: Some(serde_json::json!({
                    "contest": "ahc001",
                    "problem": "a",
                    "score_direction": "Maximize",
                    "score_kind": "Absolute",
                    "limits": {"time_limit_ms": 2000, "memory_limit_mb": 1024},
                    "visualizer": {"LocalTool": null}
                })),
                fetched_at: None,
                created_at: 0,
                updated_at: 0,
            })
            .expect("toolset");
    }

    fn define_seeds(store: &Store, toolset: &EvaluationToolsetId) -> SeedSetId {
        SeedSetManager::new(store)
            .define(toolset, SeedKind::Eval, &SeedSpec::Values(vec![1, 2]))
            .expect("seeds")
            .id
    }

    fn candidate(dir: &std::path::Path, name: &str, body: &str) -> Candidate {
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write source");
        Candidate {
            id: CandidateId::new(name.trim_end_matches(".rs")),
            problem: ProblemId::new("ahc001", "ahc001_a").expect("valid problem"),
            source_path: path,
            source_sha256: String::new(),
            git_commit: Some("deadbeef".to_owned()),
            parameters: BTreeMap::from([("iters".to_owned(), "1000".to_owned())]),
            created_at: SystemTime::UNIX_EPOCH,
        }
    }

    fn request(
        id: &str,
        toolset: &EvaluationToolsetId,
        seed_set: &SeedSetId,
        inputs: Vec<CandidateInput>,
    ) -> ExperimentRequest {
        ExperimentRequest {
            id: ExperimentId::new(id),
            session_id: None,
            problem: ProblemId::new("ahc001", "ahc001_a").expect("valid problem"),
            toolset: toolset.clone(),
            seed_sets: vec![seed_set.clone()],
            candidates: inputs,
            policy: None,
        }
    }

    #[test]
    fn define_persists_manifest_and_pins() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = migrated_store();
        let toolset = EvaluationToolsetId::new("ts-1");
        insert_toolset(&store, "ts-1");
        let seeds = define_seeds(&store, &toolset);
        let cand = candidate(dir.path(), "sol_a.rs", "fn main() {}");
        let input = CandidateInput {
            candidate: cand,
            build: Some(SolverBuildInput::Provided(SolverBuild {
                program: {
                    let p = dir.path().join("sol_a");
                    std::fs::write(&p, b"#!/bin/sh\n").expect("write bin");
                    p
                },
                toolchain: None,
                profile: "release".to_owned(),
                flags: vec![],
                mode: None,
                built_at: None,
            })),
            snapshot: SnapshotMode::Reference,
        };

        let manager = ExperimentManager::new(&store);
        let defined = manager
            .define(&request("exp-1", &toolset, &seeds, vec![input]))
            .expect("define");

        let manifest = &defined.manifest;
        assert_eq!(manifest.format, MANIFEST_FORMAT);
        assert_eq!(manifest.toolset.archive_sha256, "ab".repeat(32));
        assert_eq!(manifest.limits.time_limit_ms, Some(2000));
        assert_eq!(manifest.seed_sets.len(), 1);
        assert_eq!(manifest.seed_sets[0].seed_count, 2);
        assert_eq!(manifest.candidates.len(), 1);
        let pin = &manifest.candidates[0];
        assert_eq!(
            pin.parameters.get("iters").map(String::as_str),
            Some("1000")
        );
        assert_eq!(pin.git_commit.as_deref(), Some("deadbeef"));
        assert!(pin.build.is_some());
        assert!(
            pin.build
                .as_ref()
                .expect("build")
                .build_id
                .as_str()
                .starts_with("build-")
        );

        // Manifest round-trips through the store.
        let loaded = manager
            .manifest(&ExperimentId::new("exp-1"))
            .expect("manifest");
        assert_eq!(loaded, *manifest);

        // verify() passes while files are intact.
        let report = manager.verify(&ExperimentId::new("exp-1")).expect("verify");
        assert!(report.is_reproducible());
        assert_eq!(report.pins.len(), 2); // source + solver-binary
    }

    #[test]
    fn copy_snapshot_survives_workspace_drift() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = file_store(dir.path());
        let toolset = EvaluationToolsetId::new("ts-1");
        insert_toolset(&store, "ts-1");
        let seeds = define_seeds(&store, &toolset);
        let cand = candidate(dir.path(), "sol_b.rs", "v1");
        let input = CandidateInput {
            candidate: cand,
            build: None,
            snapshot: SnapshotMode::Copy,
        };

        let manager = ExperimentManager::new(&store);
        manager
            .define(&request("exp-copy", &toolset, &seeds, vec![input]))
            .expect("define");

        // Workspace source drifts; the snapshot copy must still verify.
        std::fs::write(dir.path().join("sol_b.rs"), "v2-edited").expect("rewrite");
        let report = manager
            .verify(&ExperimentId::new("exp-copy"))
            .expect("verify");
        assert!(report.is_reproducible());
        let manifest = manager
            .manifest(&ExperimentId::new("exp-copy"))
            .expect("manifest");
        let pin = &manifest.candidates[0].source;
        assert_eq!(pin.mode, SnapshotMode::Copy);
        assert_ne!(pin.path, pin.workspace_path);
        assert!(pin.path.to_string_lossy().contains("snapshots"));
    }

    #[test]
    fn verify_detects_reference_drift_and_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = migrated_store();
        let toolset = EvaluationToolsetId::new("ts-1");
        insert_toolset(&store, "ts-1");
        let seeds = define_seeds(&store, &toolset);
        let cand = candidate(dir.path(), "sol_c.rs", "original");
        let source_path = cand.source_path.clone();
        let input = CandidateInput {
            candidate: cand,
            build: None,
            snapshot: SnapshotMode::Reference,
        };

        let manager = ExperimentManager::new(&store);
        manager
            .define(&request("exp-ref", &toolset, &seeds, vec![input]))
            .expect("define");

        std::fs::write(&source_path, "changed").expect("rewrite");
        let report = manager
            .verify(&ExperimentId::new("exp-ref"))
            .expect("verify");
        assert!(!report.is_reproducible());
        assert_eq!(report.pins[0].status, PinStatus::Drifted);

        std::fs::remove_file(&source_path).expect("remove");
        let report = manager
            .verify(&ExperimentId::new("exp-ref"))
            .expect("verify");
        assert_eq!(report.pins[0].status, PinStatus::Missing);
    }

    #[test]
    fn define_rejects_unready_toolset_and_bad_requests() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = migrated_store();
        let manager = ExperimentManager::new(&store);
        let toolset = EvaluationToolsetId::new("ts-x");
        let seeds = SeedSetId::new("none");
        let cand = candidate(dir.path(), "s.rs", "x");
        let input = || CandidateInput {
            candidate: cand.clone(),
            build: None,
            snapshot: SnapshotMode::Reference,
        };

        // Missing toolset.
        assert!(matches!(
            manager.define(&request("e1", &toolset, &seeds, vec![input()])),
            Err(Error::ToolsetNotFound(_))
        ));

        insert_toolset(&store, "ts-x");
        store
            .toolsets()
            .set_status("ts-x", "failed", Some("build"), Some("boom"))
            .expect("status");
        assert!(matches!(
            manager.define(&request("e2", &toolset, &seeds, vec![input()])),
            Err(Error::ToolsetNotReady { .. })
        ));

        store
            .toolsets()
            .set_status("ts-x", "ready", None, None)
            .expect("status");
        // Empty candidates / seed sets.
        assert!(matches!(
            manager.define(&request("e3", &toolset, &seeds, vec![])),
            Err(Error::InvalidPlan(_))
        ));
        let real_seeds = define_seeds(&store, &toolset);
        let mut empty = request("e4", &toolset, &real_seeds, vec![input()]);
        empty.seed_sets.clear();
        assert!(matches!(manager.define(&empty), Err(Error::InvalidPlan(_))));
        // Unknown seed set.
        assert!(matches!(
            manager.define(&request(
                "e5",
                &toolset,
                &SeedSetId::new("nope"),
                vec![input()]
            )),
            Err(Error::SeedSetNotFound(_))
        ));
    }

    fn trial_record(
        id: &str,
        experiment: &str,
        candidate: &str,
        seed: &str,
        status: &str,
        job_id: Option<&str>,
    ) -> TrialRecord {
        TrialRecord {
            id: id.to_owned(),
            experiment_id: experiment.to_owned(),
            candidate: candidate.to_owned(),
            seed: seed.to_owned(),
            seed_line: None,
            status: status.to_owned(),
            score: None,
            failure: None,
            failure_detail: None,
            job_id: job_id.map(str::to_owned),
            duration_ms: None,
            started_at: None,
            finished_at: None,
            detail: None,
        }
    }

    fn job_record(id: &str, status: &str) -> JobRecord {
        JobRecord {
            id: id.to_owned(),
            kind: "evaluate".to_owned(),
            session_id: None,
            status: status.to_owned(),
            progress: None,
            cancel_requested: false,
            detail: None,
            created_at: 0,
            updated_at: 0,
            finished_at: None,
        }
    }

    #[test]
    fn recover_requeues_dead_jobs_and_settles_finished() {
        let store = migrated_store();
        let manager = ExperimentManager::new(&store);

        // Experiment A: running trial whose job is lost → requeue;
        // completed trial stays; experiment stays resumable.
        store
            .experiments()
            .insert(&ExperimentRecord {
                id: "exp-a".to_owned(),
                session_id: None,
                problem: "p".to_owned(),
                toolset: "ts".to_owned(),
                seed_set: "s".to_owned(),
                candidates: vec!["c".to_owned()],
                status: "running".to_owned(),
                created_at: 0,
                finished_at: None,
                detail: None,
                promoted_candidate: None,
            })
            .expect("exp a");
        store
            .jobs()
            .insert(&job_record("j-dead", "lost"))
            .expect("job");
        store
            .trials()
            .insert(&trial_record(
                "ta1",
                "exp-a",
                "c",
                "1",
                "running",
                Some("j-dead"),
            ))
            .expect("ta1");
        store
            .trials()
            .insert(&trial_record("ta2", "exp-a", "c", "2", "pending", None))
            .expect("ta2");

        // Experiment B: all trials terminal → settled completed.
        store
            .experiments()
            .insert(&ExperimentRecord {
                id: "exp-b".to_owned(),
                session_id: None,
                problem: "p".to_owned(),
                toolset: "ts".to_owned(),
                seed_set: "s".to_owned(),
                candidates: vec!["c".to_owned()],
                status: "running".to_owned(),
                created_at: 0,
                finished_at: None,
                detail: None,
                promoted_candidate: None,
            })
            .expect("exp b");
        store
            .trials()
            .insert(&trial_record("tb1", "exp-b", "c", "1", "completed", None))
            .expect("tb1");

        // Experiment C: terminal already → untouched.
        store
            .experiments()
            .insert(&ExperimentRecord {
                id: "exp-c".to_owned(),
                session_id: None,
                problem: "p".to_owned(),
                toolset: "ts".to_owned(),
                seed_set: "s".to_owned(),
                candidates: vec![],
                status: "completed".to_owned(),
                created_at: 0,
                finished_at: Some(1),
                detail: None,
                promoted_candidate: None,
            })
            .expect("exp c");

        let report = manager.recover().expect("recover");
        assert_eq!(report.requeued_trials, 1);
        assert_eq!(report.resumable, vec![ExperimentId::new("exp-a")]);
        assert_eq!(report.settled, vec![ExperimentId::new("exp-b")]);

        let ta1 = store.trials().get("ta1").expect("get").expect("present");
        assert_eq!(ta1.status, "pending");
        assert_eq!(ta1.job_id, None);
        let exp_b = store
            .experiments()
            .get("exp-b")
            .expect("get")
            .expect("present");
        assert_eq!(exp_b.status, "completed");
        assert!(exp_b.finished_at.is_some());
        // Terminal experiment untouched.
        let exp_c = store
            .experiments()
            .get("exp-c")
            .expect("get")
            .expect("present");
        assert_eq!(exp_c.status, "completed");

        // Second recover: exp-a is still resumable (ta2 pending), but
        // nothing is requeued or settled again.
        let again = manager.recover().expect("recover again");
        assert_eq!(again.resumable, vec![ExperimentId::new("exp-a")]);
        assert_eq!(again.settled, Vec::new());
        assert_eq!(again.requeued_trials, 0);
    }

    #[test]
    fn recover_settles_cancelled_when_any_trial_cancelled() {
        let store = migrated_store();
        let manager = ExperimentManager::new(&store);
        store
            .experiments()
            .insert(&ExperimentRecord {
                id: "exp-x".to_owned(),
                session_id: None,
                problem: "p".to_owned(),
                toolset: "ts".to_owned(),
                seed_set: "s".to_owned(),
                candidates: vec![],
                status: "running".to_owned(),
                created_at: 0,
                finished_at: None,
                detail: None,
                promoted_candidate: None,
            })
            .expect("exp");
        store
            .trials()
            .insert(&trial_record("tx1", "exp-x", "c", "1", "completed", None))
            .expect("t1");
        store
            .trials()
            .insert(&trial_record("tx2", "exp-x", "c", "2", "cancelled", None))
            .expect("t2");
        let report = manager.recover().expect("recover");
        assert_eq!(report.settled, vec![ExperimentId::new("exp-x")]);
        let exp = store
            .experiments()
            .get("exp-x")
            .expect("get")
            .expect("present");
        assert_eq!(exp.status, "cancelled");
    }

    #[test]
    fn restart_restores_manifest_from_file_store() {
        // AC-06 evidence: define on one Store, drop it, reopen the same
        // database file, and the manifest + trials are intact.
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("state.db");
        let toolset = EvaluationToolsetId::new("ts-r");
        let seeds;
        {
            let mut store = Store::open(&db).expect("open");
            store.migrate().expect("migrate");
            insert_toolset(&store, "ts-r");
            seeds = define_seeds(&store, &toolset);
            let cand = candidate(dir.path(), "sol_r.rs", "body");
            let input = CandidateInput {
                candidate: cand,
                build: None,
                snapshot: SnapshotMode::Reference,
            };
            ExperimentManager::new(&store)
                .define(&request("exp-r", &toolset, &seeds, vec![input]))
                .expect("define");
            // Simulate a persisted trial outcome before "restart".
            store
                .experiments()
                .set_status("exp-r", "running")
                .expect("status");
            store
                .trials()
                .insert(&trial_record(
                    "tr1",
                    "exp-r",
                    "sol_r",
                    "1",
                    "completed",
                    None,
                ))
                .expect("trial");
            store
                .trials()
                .record_outcome("tr1", "completed", Some(77), None, None, Some(5))
                .expect("outcome");
        }

        let mut store = Store::open(&db).expect("reopen");
        store.migrate().expect("migrate");
        let manager = ExperimentManager::new(&store);
        let manifest = manager
            .manifest(&ExperimentId::new("exp-r"))
            .expect("manifest");
        assert_eq!(manifest.candidates.len(), 1);
        assert_eq!(manifest.seed_sets[0].seed_count, 2);

        // Recovery settles the finished experiment.
        let report = manager.recover().expect("recover");
        assert_eq!(report.settled, vec![ExperimentId::new("exp-r")]);
        let trial = store.trials().get("tr1").expect("get").expect("present");
        assert_eq!(trial.score, Some(77));
        assert_eq!(trial.status, "completed");
    }

    #[test]
    fn policy_plans_and_gap_marking() {
        let store = migrated_store();
        let manager = ExperimentManager::new(&store);
        store
            .experiments()
            .insert(&ExperimentRecord {
                id: "exp-p".to_owned(),
                session_id: None,
                problem: "p".to_owned(),
                toolset: "ts".to_owned(),
                seed_set: "s".to_owned(),
                candidates: vec!["vip".to_owned(), "plain".to_owned()],
                status: "completed".to_owned(),
                created_at: 0,
                finished_at: None,
                detail: Some(serde_json::json!({
                    "format": 1,
                    "toolset": {
                        "id": "ts", "archive_sha256": "x", "protocol": "Batch",
                        "score_direction": "Maximize", "score_kind": "Absolute",
                        "seeds_version": null, "toolchain": null, "status": "ready"
                    },
                    "seed_sets": [],
                    "candidates": [],
                    "environment": {"os": "macos", "arch": "aarch64",
                                    "rustc_version": null, "cargo_version": null},
                    "limits": {},
                    "policy": {
                        "retention": {"artifact_ttl": null,
                                      "max_artifact_bytes": null,
                                      "keep_failed_artifacts": true},
                        "reevaluation": {"rerun_failed": true,
                                         "rerun_cancelled": true,
                                         "force_completed": false},
                        "protection": {"candidates": ["vip"], "baselines": []}
                    }
                })),
                promoted_candidate: None,
            })
            .expect("exp");
        // Old completed trial for protected candidate + plain candidate.
        let mut old = trial_record("tp1", "exp-p", "vip", "1", "completed", None);
        old.finished_at = Some(1);
        store.trials().insert(&old).expect("t1");
        let mut old2 = trial_record("tp2", "exp-p", "plain", "1", "completed", None);
        old2.finished_at = Some(1);
        store.trials().insert(&old2).expect("t2");
        let mut failed = trial_record("tp3", "exp-p", "plain", "2", "failed", None);
        failed.finished_at = Some(1);
        store.trials().insert(&failed).expect("t3");

        // TTL is null in the manifest → everything keeps; force a TTL by
        // checking the pure planner instead through reevaluation_plan.
        let reeval = manager
            .reevaluation_plan(&ExperimentId::new("exp-p"))
            .expect("reeval");
        assert_eq!(reeval, vec![crate::ids::TrialId::new("tp3")]);

        // mark_artifacts_pruned merges the gap marker into detail.
        manager
            .mark_artifacts_pruned(&crate::ids::TrialId::new("tp2"))
            .expect("mark");
        let got = store.trials().get("tp2").expect("get").expect("present");
        assert_eq!(
            got.detail,
            Some(json!({
                "artifacts_pruned": true,
                "artifacts_pruned_at": got.detail.as_ref().unwrap()["artifacts_pruned_at"]
            }))
        );
        // Score/status untouched.
        assert_eq!(got.status, "completed");

        // Aggregate under the manifest contract (max/absolute).
        store
            .trials()
            .record_outcome("tp1", "completed", Some(10), None, None, None)
            .expect("o1");
        store
            .trials()
            .record_outcome("tp2", "completed", Some(20), None, None, None)
            .expect("o2");
        let agg = manager
            .aggregate(&ExperimentId::new("exp-p"))
            .expect("aggregate");
        assert_eq!(agg.contract.direction, ScoreDirection::Maximize);
        assert_eq!(agg.contract.kind, TSK::Absolute);
        assert_eq!(agg.ranking[0].candidate.as_str(), "plain");
    }

    #[cfg(unix)]
    #[test]
    fn compile_build_pins_solver_binary() {
        use crate::experiment::build::SolverBuildMode;
        use crate::experiment::solver_build::SolverBuildSpec;
        use ac_services::jobs::{JobManager, JobManagerConfig};

        if std::process::Command::new("rustc")
            .arg("--version")
            .output()
            .is_err()
        {
            return; // no rustc on PATH
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let store = file_store(dir.path());
        let jobs =
            JobManager::in_memory(JobManagerConfig::new(dir.path().join("jobs"))).expect("jobs");
        let toolset = EvaluationToolsetId::new("ts-c");
        insert_toolset(&store, "ts-c");
        let seeds = define_seeds(&store, &toolset);
        let input = CandidateInput {
            candidate: candidate(dir.path(), "sol_c.rs", "fn main() {}\n"),
            build: Some(SolverBuildInput::Compile(SolverBuildSpec {
                mode: SolverBuildMode::Rustc,
                ..SolverBuildSpec::default()
            })),
            snapshot: SnapshotMode::Reference,
        };

        let manager = ExperimentManager::new(&store).with_jobs(Some(&jobs));
        let defined = manager
            .define(&request("exp-c", &toolset, &seeds, vec![input]))
            .expect("define");

        let pin = defined.manifest.candidates[0]
            .build
            .as_ref()
            .expect("build pin");
        assert_eq!(pin.mode, Some(SolverBuildMode::Rustc));
        assert_eq!(pin.profile, "release");
        assert!(pin.build_id.as_str().starts_with("build-"));
        assert!(pin.program.is_file());
        assert!(
            pin.program
                .components()
                .any(|c| c.as_os_str() == "solver-builds"),
            "binary must live under the solver-builds dir: {}",
            pin.program.display()
        );

        // verify() confirms the pinned binary still matches.
        let report = manager.verify(&ExperimentId::new("exp-c")).expect("verify");
        assert!(report.is_reproducible(), "pins: {:?}", report.pins);
    }

    #[test]
    fn compile_build_requires_jobs() {
        use crate::experiment::solver_build::SolverBuildSpec;

        let nj_dir = tempfile::tempdir().expect("tempdir");
        let store = file_store(nj_dir.path());
        let toolset = EvaluationToolsetId::new("ts-nj");
        insert_toolset(&store, "ts-nj");
        let seeds = define_seeds(&store, &toolset);
        let dir = tempfile::tempdir().expect("tempdir");
        let input = CandidateInput {
            candidate: candidate(dir.path(), "sol_nj.rs", "fn main() {}\n"),
            build: Some(SolverBuildInput::Compile(SolverBuildSpec::default())),
            snapshot: SnapshotMode::Reference,
        };
        let manager = ExperimentManager::new(&store);
        let err = manager
            .define(&request("exp-nj", &toolset, &seeds, vec![input]))
            .expect_err("must fail without a job manager");
        assert!(matches!(err, Error::InvalidPlan(_)));
    }

    #[test]
    fn verify_and_provenance_cover_trial_build_ids() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = file_store(dir.path());
        let toolset = EvaluationToolsetId::new("ts-p");
        insert_toolset(&store, "ts-p");
        let seeds = define_seeds(&store, &toolset);
        let cand = candidate(dir.path(), "sol_p.rs", "fn main() {}\n");
        let bin = dir.path().join("sol_p_bin");
        std::fs::write(&bin, b"#!/bin/sh\n").expect("write bin");
        let input = CandidateInput {
            candidate: cand,
            build: Some(SolverBuildInput::Provided(SolverBuild {
                program: bin,
                toolchain: None,
                profile: "release".to_owned(),
                flags: vec![],
                mode: None,
                built_at: None,
            })),
            snapshot: SnapshotMode::Reference,
        };
        let manager = ExperimentManager::new(&store);
        let defined = manager
            .define(&request("exp-p", &toolset, &seeds, vec![input]))
            .expect("define");
        let build_id = defined.manifest.candidates[0]
            .build
            .as_ref()
            .expect("build")
            .build_id
            .as_str()
            .to_owned();

        // A trial recording the pinned build verifies; one recording a
        // different build id is drift.
        let mut ok = trial_record("tr-ok", "exp-p", "sol_p", "1", "completed", None);
        ok.detail = Some(json!({"solver_build_id": build_id}));
        store.trials().insert(&ok).expect("trial ok");
        let mut bad = trial_record("tr-bad", "exp-p", "sol_p", "2", "completed", None);
        bad.detail = Some(json!({"solver_build_id": "build-deadbeefdeadbeef"}));
        store.trials().insert(&bad).expect("trial bad");
        // A trial without a recorded build id is skipped, not drifted.
        store
            .trials()
            .insert(&trial_record(
                "tr-none",
                "exp-p",
                "sol_p",
                "3",
                "completed",
                None,
            ))
            .expect("trial none");

        let report = manager.verify(&ExperimentId::new("exp-p")).expect("verify");
        let status = |pin: &str| {
            report
                .pins
                .iter()
                .find(|p| p.pin == pin)
                .map(|p| p.status.clone())
        };
        assert_eq!(status("trial-build:tr-ok"), Some(PinStatus::Verified));
        assert_eq!(status("trial-build:tr-bad"), Some(PinStatus::Drifted));
        assert!(report.pins.iter().all(|p| p.pin != "trial-build:tr-none"));
        assert!(!report.is_reproducible());

        // The provenance read model surfaces the whole chain.
        let provenance = manager
            .provenance(&ExperimentId::new("exp-p"))
            .expect("provenance");
        assert_eq!(provenance.candidates.len(), 1);
        let entry = &provenance.candidates[0];
        assert_eq!(entry.candidate.as_str(), "sol_p");
        assert_eq!(
            entry.build_id.as_ref().map(crate::ids::BuildId::as_str),
            Some(build_id.as_str())
        );
        assert_eq!(entry.trials, 3);
        let mut expected = vec!["build-deadbeefdeadbeef".to_owned(), build_id.clone()];
        expected.sort();
        assert_eq!(entry.trial_build_ids, expected);
    }
}
