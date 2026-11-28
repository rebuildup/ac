//! Trials: the atomic unit of heuristic evaluation — one candidate on one
//! seed under one experiment (H-03, spike #11 §8.2).
//!
//! Persisting the seed × candidate product as trials is what makes
//! interruption and partial resume natural (H-10). Failure reasons keep the
//! raw official message alongside a coarse classification, because official
//! wording is contest-specific (spike #11 §8.2).

use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use ac_services::jobs::JobId;

use crate::ids::{CandidateId, ExperimentId, TrialId};
use crate::score::Score;

/// Lifecycle of a [`Trial`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrialStatus {
    /// Planned as part of an experiment, not yet dispatched.
    Pending,
    /// Executing under a [`JobId`].
    Running,
    /// Finished with a score (validity still depends on `failure`).
    Completed,
    /// The trial failed (timeout, invalid output, tool error, lost job).
    Failed,
    /// Cancelled by the user or the experiment.
    Cancelled,
}

/// Coarse failure classification. The authoritative detail is always kept
/// in [`Trial::failure_detail`] as the raw official/harness message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrialFailure {
    /// Exceeded the contest time limit (enforced by the job layer, C-06).
    TimeLimit,
    /// Exceeded the contest memory limit.
    MemoryLimit,
    /// Output violated the contest's validity rules.
    InvalidOutput,
    /// The official tool or harness reported an error.
    ToolError,
    /// The executing job was lost (e.g. daemon restart).
    Lost,
}

/// One candidate evaluated on one seed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trial {
    /// Trial identifier.
    pub id: TrialId,
    /// Experiment this trial belongs to.
    pub experiment: ExperimentId,
    /// Candidate evaluated.
    pub candidate: CandidateId,
    /// Seed value used.
    pub seed: u64,
    /// `seeds.txt` line number the seed came from, when applicable.
    pub seed_line: Option<u32>,
    /// Current lifecycle state.
    pub status: TrialStatus,
    /// Raw score reported by the official tool. `Some` does not imply a
    /// valid run — check `failure`.
    pub score: Option<Score>,
    /// Coarse failure classification, when the trial did not produce a
    /// trustworthy score.
    pub failure: Option<TrialFailure>,
    /// Raw failure message from the official tool or harness.
    pub failure_detail: Option<String>,
    /// Job that executes the trial, once dispatched.
    pub job: Option<JobId>,
    /// Wall-clock duration of the evaluation.
    pub duration: Option<Duration>,
    /// When execution started.
    pub started_at: Option<SystemTime>,
    /// When execution finished.
    pub finished_at: Option<SystemTime>,
}
