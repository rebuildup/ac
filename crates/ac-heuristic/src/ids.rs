//! Identifier types for the Heuristic domain.
//!
//! IDs are opaque strings except for official problem identity, which is the
//! common `ac_services::ProblemRef` value type. Legacy problem fields keep
//! their task-slug JSON representation through [`problem_ref_string`].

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
/// Compatibility name for the common official problem reference.
pub type ProblemId = ac_services::ProblemRef;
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

/// Serde adapter for the preexisting heuristic task-slug JSON contract.
pub mod problem_ref_string {
    use serde::{Deserialize, Deserializer, Serializer};

    use ac_services::ProblemRef;

    /// Serializes the common identity as the legacy `contest_task` string.
    ///
    /// # Errors
    ///
    /// Returns the serializer's error when it cannot encode a string.
    pub fn serialize<S>(problem: &ProblemRef, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(problem.task())
    }

    /// Reads the legacy `contest_task` string and validates it as an official
    /// problem reference.
    ///
    /// # Errors
    ///
    /// Returns a deserialization error when the value is not a string or
    /// does not contain a valid official problem identity.
    pub fn deserialize<'de, D>(deserializer: D) -> Result<ProblemRef, D::Error>
    where
        D: Deserializer<'de>,
    {
        let task = String::deserialize(deserializer)?;
        ProblemRef::from_task_slug(task).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn problem_id_builds_from_contest_and_label() {
        let contest = ContestId::new("ahc001");
        let problem = ProblemId::new(contest.as_str(), "ahc001_a").expect("valid problem");
        assert_eq!(problem.task(), "ahc001_a");
    }

    #[test]
    fn ids_roundtrip_through_string() {
        let id = TrialId::new("trial-7");
        let parsed: TrialId = "trial-7".parse().expect("infallible parse");
        assert_eq!(parsed, id);
    }

    #[test]
    fn legacy_problem_json_stays_a_task_slug_string() {
        #[derive(Serialize, Deserialize)]
        struct LegacyRecord {
            #[serde(with = "problem_ref_string")]
            problem: ProblemId,
        }

        let problem = ProblemId::new("ahc001", "ahc001_a").expect("valid problem");
        let record = LegacyRecord {
            problem: problem.clone(),
        };
        let json = serde_json::to_string(&record).expect("serialize");
        assert_eq!(json, r#"{"problem":"ahc001_a"}"#);
        let restored: LegacyRecord = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored.problem, problem);
    }
}
