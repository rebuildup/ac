//! [`ProblemRef`]: the single domain value type for an official problem
//! identity (contest slug + task screen name).
//!
//! This is the one canonical representation shared by the algorithm and
//! heuristic engines, the network layer, workspace metadata, and the
//! submission pipeline. Before this type existed each of those layers
//! carried its own `{contest, task}` string pair, and `ProblemReference`
//! in the CLI crate was only a positional-argument interpretation.
//!
//! A `ProblemRef` is only constructed for a genuinely official problem.
//! Local-only work units carry no `ProblemRef` at all — callers must not
//! fabricate a contest, task, or URL to fill the gap (see
//! [`crate::work_unit`]).

use serde::{Deserialize, Serialize, de};

/// Official problem identity: contest slug plus task screen name
/// (e.g. contest `abc351`, task `abc351_c`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct ProblemRef {
    /// Contest slug as it appears in `AtCoder` URLs (`abc351`).
    contest: String,
    /// Task screen name (`abc351_c`).
    task: String,
}

impl ProblemRef {
    /// Builds a problem reference, rejecting empty or path-like parts so a
    /// local directory name can never silently become an official identity.
    ///
    /// # Errors
    ///
    /// Returns `Err` when either part is empty, contains `/` or whitespace,
    /// or when `task` does not start with `{contest}_` — the screen-name
    /// convention every `AtCoder` adapter in this workspace relies on.
    pub fn new(
        contest: impl Into<String>,
        task: impl Into<String>,
    ) -> Result<Self, ProblemRefError> {
        let contest = contest.into();
        let task = task.into();
        for (label, value) in [("contest", &contest), ("task", &task)] {
            if value.is_empty()
                || value.contains('/')
                || value.contains('\\')
                || value.chars().any(char::is_whitespace)
            {
                return Err(ProblemRefError::InvalidPart {
                    part: label.to_owned(),
                    value: value.clone(),
                });
            }
        }
        if !task.starts_with(&format!("{contest}_")) {
            return Err(ProblemRefError::TaskContestMismatch { contest, task });
        }
        Ok(Self { contest, task })
    }

    /// Parses the stable task slug form used by legacy algorithm and
    /// heuristic records (for example `abc351_c`). The contest is the
    /// prefix before the final underscore; the full slug remains the task.
    ///
    /// # Errors
    ///
    /// Returns [`ProblemRefError`] when the slug has no contest separator
    /// or does not satisfy the official identity rules.
    pub fn from_task_slug(task: impl Into<String>) -> Result<Self, ProblemRefError> {
        let task = task.into();
        let Some((contest, _)) = task.rsplit_once('_') else {
            return Err(ProblemRefError::InvalidPart {
                part: "task".to_owned(),
                value: task,
            });
        };
        Self::new(contest.to_owned(), task)
    }

    /// Contest slug as it appears in `AtCoder` URLs (`abc351`).
    #[must_use]
    pub fn contest(&self) -> &str {
        &self.contest
    }

    /// Task screen name (`abc351_c`).
    #[must_use]
    pub fn task(&self) -> &str {
        &self.task
    }

    /// Short label of the task (`abc351_c` → `c`), derived from the screen
    /// name. This is the directory label contest workspaces use.
    #[must_use]
    pub fn label(&self) -> &str {
        self.task.rsplit('_').next().unwrap_or(&self.task)
    }

    /// Canonical `AtCoder` task URL for this problem.
    #[must_use]
    pub fn url(&self) -> String {
        format!(
            "https://atcoder.jp/contests/{}/tasks/{}",
            self.contest, self.task
        )
    }
}

impl<'de> Deserialize<'de> for ProblemRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum WireProblemRef {
            Pair { contest: String, task: String },
            LegacyTask(String),
        }

        match WireProblemRef::deserialize(deserializer)? {
            WireProblemRef::Pair { contest, task } => {
                Self::new(contest, task).map_err(de::Error::custom)
            }
            WireProblemRef::LegacyTask(task) => {
                Self::from_task_slug(task).map_err(de::Error::custom)
            }
        }
    }
}

impl std::fmt::Display for ProblemRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.contest, self.task)
    }
}

/// Why a [`ProblemRef`] could not be constructed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProblemRefError {
    /// A part was empty or contained a path separator / whitespace.
    #[error("invalid problem ref {part} `{value}`")]
    InvalidPart {
        /// Which part (`contest` or `task`) was invalid.
        part: String,
        /// The offending value.
        value: String,
    },
    /// The task screen name does not belong to the contest.
    #[error("task `{task}` does not belong to contest `{contest}`")]
    TaskContestMismatch {
        /// Contest slug supplied.
        contest: String,
        /// Task screen name supplied.
        task: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_problem_ref_roundtrips_and_derives_label_and_url() {
        let problem = ProblemRef::new("abc351", "abc351_c").expect("valid");
        assert_eq!(problem.label(), "c");
        assert_eq!(
            problem.url(),
            "https://atcoder.jp/contests/abc351/tasks/abc351_c"
        );
        assert_eq!(problem.to_string(), "abc351/abc351_c");
        let json = serde_json::to_string(&problem).expect("json");
        let back: ProblemRef = serde_json::from_str(&json).expect("parse");
        assert_eq!(back, problem);
    }

    #[test]
    fn problem_ref_rejects_fabricated_or_mismatched_identity() {
        assert!(matches!(
            ProblemRef::new("", "abc351_c"),
            Err(ProblemRefError::InvalidPart { .. })
        ));
        assert!(matches!(
            ProblemRef::new("abc351", "abc487_a"),
            Err(ProblemRefError::TaskContestMismatch { .. })
        ));
        assert!(matches!(
            ProblemRef::new("abc351", "local/task"),
            Err(ProblemRefError::InvalidPart { .. })
        ));
    }

    #[test]
    fn task_slug_parsing_preserves_underscored_contest_ids() {
        let problem = ProblemRef::from_task_slug("adt_all_20240109_2_a").expect("valid");
        assert_eq!(problem.contest(), "adt_all_20240109_2");
        assert_eq!(problem.task(), "adt_all_20240109_2_a");
    }
}
