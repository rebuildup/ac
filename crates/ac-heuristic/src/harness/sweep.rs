//! Parameter sweeps: systematic exploration of candidate parameters within
//! an explicit budget (H-07, P6).
//!
//! A sweep is a *specification* — which parameter, over which values, on
//! which seeds, under what trial budget. Execution reuses the ordinary
//! experiment/trial machinery so results stay comparable.

use serde::{Deserialize, Serialize};

use crate::ids::{CandidateId, ProblemId};

/// A declared parameter search.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sweep {
    /// Problem swept.
    #[serde(with = "crate::ids::problem_ref_string")]
    pub problem: ProblemId,
    /// Candidate whose parameters are varied; other parameters stay fixed.
    pub base_candidate: CandidateId,
    /// Name of the parameter being swept (matches a key in
    /// [`crate::candidate::Candidate::parameters`]).
    pub parameter: String,
    /// Values to try, in order.
    pub values: Vec<String>,
    /// Restrict evaluation to these seeds; `None` means the full seed set.
    pub seed_subset: Option<Vec<u64>>,
    /// Maximum number of trials the sweep may dispatch.
    pub trial_budget: Option<u32>,
}
