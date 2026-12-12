//! Experiments: a run of one or more candidates over a seed set under a
//! fixed evaluation contract (H-03, H-04).
//!
//! An experiment is the reproducibility anchor: toolset, seed set, candidate
//! snapshots, and environment are all referenced so any trial can be
//! re-evaluated or compared later.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::ids::{CandidateId, EvaluationToolsetId, ExperimentId, ProblemId, SeedSetId};

pub mod aggregate;
pub mod build;
pub mod compare;
pub mod contract;
pub mod manager;
pub mod manifest;
pub mod policy;
pub mod selection;
pub mod snapshot;
pub mod solver_build;

/// Lifecycle of an [`Experiment`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExperimentStatus {
    /// Defined but not yet dispatched.
    Planned,
    /// Trials are executing.
    Running,
    /// Every planned trial reached a terminal state.
    Completed,
    /// The experiment failed before completing (e.g. toolset build error).
    Failed,
    /// Cancelled by the user; partial trials remain recorded.
    Cancelled,
}

/// A defined evaluation run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Experiment {
    /// Experiment identifier.
    pub id: ExperimentId,
    /// Problem under evaluation.
    #[serde(with = "crate::ids::problem_ref_string")]
    pub problem: ProblemId,
    /// Evaluation contract and official tools used.
    pub toolset: EvaluationToolsetId,
    /// Seeds evaluated.
    pub seed_set: SeedSetId,
    /// Candidates evaluated, in registration order.
    pub candidates: Vec<CandidateId>,
    /// Current lifecycle state.
    pub status: ExperimentStatus,
    /// When the experiment was defined.
    pub created_at: SystemTime,
    /// When the experiment reached a terminal state.
    pub finished_at: Option<SystemTime>,
}
