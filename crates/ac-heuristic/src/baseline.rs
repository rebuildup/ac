//! Baselines: named reference candidates that comparisons are measured
//! against (H-05).
//!
//! A baseline pins a candidate so later experiments can be compared on the
//! same seeds under the same toolset — the foundation of "did this change
//! actually help".

use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::ids::{BaselineId, CandidateId, ProblemId};

/// A named reference point for score comparisons.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Baseline {
    /// Baseline identifier.
    pub id: BaselineId,
    /// Problem the baseline applies to.
    #[serde(with = "crate::ids::problem_ref_string")]
    pub problem: ProblemId,
    /// Candidate serving as the reference.
    pub candidate: CandidateId,
    /// Human-facing label (e.g. `official`, `prev-best`, `round-1-final`).
    pub label: String,
    /// When the baseline was recorded.
    pub created_at: SystemTime,
}
