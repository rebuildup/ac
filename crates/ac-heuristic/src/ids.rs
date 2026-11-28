//! Identifier types for the Heuristic domain.
//!
//! IDs are opaque strings: their format is an implementation detail and they
//! serialize as plain strings for IPC and persistence. These are distinct
//! types from the Algorithm domain's IDs — the two domains share no
//! identifier space.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

macro_rules! id_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub struct $name(String);

        impl $name {
            /// Creates an identifier from its string form.
            #[must_use]
            pub fn new(id: impl Into<String>) -> Self {
                Self(id.into())
            }

            /// Returns the identifier as a string slice.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = std::convert::Infallible;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Ok(Self(s.to_owned()))
            }
        }
    };
}

id_type!(
    /// Identifier of an `AHC` contest (e.g. `ahc001`).
    ContestId
);
id_type!(
    /// Identifier of a single problem within an `AHC` contest.
    ProblemId
);
id_type!(
    /// Identifier of a versioned evaluation toolset.
    EvaluationToolsetId
);
id_type!(
    /// Identifier of a seed set.
    SeedSetId
);
id_type!(
    /// Identifier of a solution candidate.
    CandidateId
);
id_type!(
    /// Identifier of an experiment.
    ExperimentId
);
id_type!(
    /// Identifier of a trial (one candidate on one seed).
    TrialId
);
id_type!(
    /// Identifier of a named baseline.
    BaselineId
);
id_type!(
    /// Identifier of a solver build identity (content-derived from
    /// source hash, toolchain, profile, and flags).
    BuildId
);

impl ProblemId {
    /// Builds a problem identifier from contest and problem label.
    #[must_use]
    pub fn for_problem(contest: &ContestId, label: &str) -> Self {
        Self(format!("{contest}_{label}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn problem_id_builds_from_contest_and_label() {
        let contest = ContestId::new("ahc001");
        let problem = ProblemId::for_problem(&contest, "a");
        assert_eq!(problem.as_str(), "ahc001_a");
    }

    #[test]
    fn ids_roundtrip_through_string() {
        let id = TrialId::new("trial-7");
        let parsed: TrialId = "trial-7".parse().expect("infallible parse");
        assert_eq!(parsed, id);
    }
}
