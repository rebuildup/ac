//! Comparisons: per-seed score deltas between a candidate and a baseline
//! (H-05).
//!
//! Only seeds where both sides produced a valid score are paired; aggregate
//! statistics (mean/median/quantiles) are computed by the analysis layer in
//! later work units — this type carries the paired evidence.

use serde::{Deserialize, Serialize};

use crate::ids::{BaselineId, CandidateId, ProblemId};
use crate::score::Score;

/// Score delta on a single seed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedComparison {
    /// Seed the pair was evaluated on.
    pub seed: u64,
    /// Baseline score on this seed.
    pub baseline: Score,
    /// Candidate score on this seed.
    pub candidate: Score,
}

impl SeedComparison {
    /// Signed difference `candidate - baseline`. Interpretation depends on
    /// the toolset's [`crate::toolset::ScoreDirection`]; this is a raw
    /// arithmetic delta, not a verdict.
    #[must_use]
    pub fn delta(self) -> i64 {
        self.candidate.value() - self.baseline.value()
    }
}

/// A paired comparison between one candidate and one baseline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    /// Problem compared.
    #[serde(with = "crate::ids::problem_ref_string")]
    pub problem: ProblemId,
    /// Baseline side of the comparison.
    pub baseline: BaselineId,
    /// Candidate side of the comparison.
    pub candidate: CandidateId,
    /// Per-seed pairs where both sides have valid scores.
    pub seeds: Vec<SeedComparison>,
    /// Seeds present on only one side (unequal evaluation coverage).
    pub unpaired_seeds: Vec<u64>,
}

impl Comparison {
    /// Number of paired seeds.
    #[must_use]
    pub fn paired_count(&self) -> usize {
        self.seeds.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delta_is_candidate_minus_baseline() {
        let pair = SeedComparison {
            seed: 1,
            baseline: Score::new(10),
            candidate: Score::new(15),
        };
        assert_eq!(pair.delta(), 5);
    }
}
