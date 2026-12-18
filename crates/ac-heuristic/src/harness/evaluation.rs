//! Evaluation execution (H-02/H-03, issue #30): seed-set management,
//! input materialization through the official `gen`, and parallel trial
//! execution through the official `tester`/`vis`/`score` binaries.
//!
//! Execution follows the thin-runner model from spike #11 §8.5 and
//! ADR-0004: the product never reimplements contest semantics — it spawns
//! the official tool binaries as child processes via the C-06
//! [`JobManager`], which supplies concurrency classes, cancellation,
//! timeouts, env scrubbing, and restart re-adoption. This module owns the
//! orchestration around those jobs and the persistence of trial outcomes.
//!
//! Protocol contracts (spike #11 §3, §8.2):
//!
//! - **batch**: `solver < in/{seed}.txt > out.txt`, then
//!   `vis|score in out [--no-vis]`. The solver's stdout log *is* the
//!   output file handed to the scorer. `Score = <i64>` is parsed from the
//!   scorer's stdout.
//! - **interactive**: `tester <solver> [args] < in/{seed}.txt >
//!   transcript`. The tester drives the solver itself; `Score = <i64>`
//!   arrives on the tester's **stderr**.
//!
//! Validity: official tools print `Score = 0` for invalid output too, so
//! the score value alone never decides validity (spike #11 §9). A scorer
//! report with diagnostic lines alongside the score is recorded as
//! `InvalidOutput` with the raw text preserved; harness-level failures
//! (timeout, crash, lost job, missing score) map to their own
//! [`TrialFailure`] classes.

mod inputs;
mod runner;
mod score;
mod seeds;

pub use inputs::{InputLayout, InputSet, materialize_inputs};
pub(crate) use runner::trial_from_record;
pub use runner::{
    EvaluationPlan, EvaluationRunner, RunSummary, RunnerOptions, SolverBinding, ToolsetHandle,
};
pub use score::{JobOutcome, ScoreReport, classify_job, parse_score_report};
pub use seeds::SeedSetManager;

use crate::ids::{EvaluationToolsetId, ExperimentId, SeedSetId};

/// Errors surfaced by seed-set management and evaluation runs.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Evaluation runs are unix-only in Phase 1 (ADR-0006); the official
    /// tool binaries and process-group cancellation assume unix.
    #[error("unsupported platform: evaluation requires a unix environment")]
    UnsupportedPlatform,
    /// Persistence failure.
    #[error("store error: {0}")]
    Store(#[from] ac_services::data::Error),
    /// Job submission/wait failure.
    #[error("job error: {0}")]
    Job(#[from] ac_services::jobs::JobError),
    /// Filesystem failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON (de)serialization failure.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// Seed spec resolution failure.
    #[error("seed spec error: {0}")]
    SeedSpec(#[from] crate::seed_set::SeedSpecError),
    /// The referenced seed set is not persisted.
    #[error("seed set not found: {0}")]
    SeedSetNotFound(SeedSetId),
    /// The referenced experiment is not persisted.
    #[error("experiment not found: {0}")]
    ExperimentNotFound(ExperimentId),
    /// The referenced seed set contains no seeds.
    #[error("seed set is empty: {0}")]
    EmptySeedSet(SeedSetId),
    /// The referenced toolset is not persisted.
    #[error("toolset not found: {0}")]
    ToolsetNotFound(EvaluationToolsetId),
    /// The toolset exists but is not in `ready` state.
    #[error("toolset {id} is not ready (status: {status})")]
    ToolsetNotReady {
        /// Toolset identifier.
        id: EvaluationToolsetId,
        /// Current persisted status.
        status: String,
    },
    /// A built tool binary is missing under the toolset install.
    #[error("tool binary missing for {tool} in toolset {toolset}")]
    MissingBinary {
        /// Toolset the binary belongs to.
        toolset: EvaluationToolsetId,
        /// Tool kind whose binary is absent.
        tool: crate::toolset::ToolKind,
    },
    /// The toolset lacks a tool the protocol requires (e.g. `gen`, or a
    /// scorer for batch evaluation).
    #[error("toolset {toolset} has no {tool} binary")]
    MissingTool {
        /// Toolset missing the tool.
        toolset: EvaluationToolsetId,
        /// Required tool kind.
        tool: crate::toolset::ToolKind,
    },
    /// Input generation through `gen` failed or produced an unexpected
    /// layout.
    #[error("input generation failed: {detail}")]
    Generation {
        /// Failure detail (job error or layout description).
        detail: String,
    },
    /// The evaluation plan itself is invalid.
    #[error("invalid evaluation plan: {0}")]
    InvalidPlan(String),
    /// Solver compilation failed or produced no binary.
    #[error("solver build failed: {0}")]
    BuildFailed(String),
    /// The named candidate is not pinned by the experiment's manifest.
    #[error("candidate {candidate} is not part of experiment {experiment}")]
    UnknownCandidate {
        /// Experiment searched.
        experiment: ExperimentId,
        /// Candidate looked up.
        candidate: crate::ids::CandidateId,
    },
    /// No candidate is promoted and none was named explicitly.
    #[error("experiment {0} has no promoted candidate")]
    NotPromoted(ExperimentId),
    /// The promoted candidate's pinned source no longer matches its
    /// manifest fingerprint — submitting it would not send the evaluated
    /// bytes (H-08 byte-equality guarantee).
    #[error(
        "submit source drifted for candidate {candidate}: pin {expected_sha256}, file {actual_sha256}"
    )]
    SourceDrift {
        /// Candidate whose pin failed verification.
        candidate: crate::ids::CandidateId,
        /// Fingerprint recorded in the manifest.
        expected_sha256: String,
        /// Fingerprint of the file currently at the pinned path.
        actual_sha256: String,
    },
    /// A persisted record could not be mapped to its domain type.
    #[error("corrupt persisted record: {0}")]
    CorruptRecord(String),
    /// An experiment is already being run by this runner instance.
    #[error("experiment {0} already has an active run")]
    AlreadyRunning(String),
}
