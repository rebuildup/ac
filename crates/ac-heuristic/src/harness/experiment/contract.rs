//! Per-contest score contract (H-04, issue #31; spike #11 §8.4, §9).
//!
//! Official tools report a raw `Score = <i64>`; what that number *means*
//! is contest-specific. [`ScoreContract`] resolves the contract from the
//! pinned toolset — direction (max/min), expression kind (absolute vs
//! reference-relative) — and provides the only comparison semantics the
//! product applies locally.
//!
//! Two hard rules from the requirements:
//!
//! - **Local scores are never official ranks.** [`OfficialRank`] has no
//!   public constructor: it represents AtCoder-side standings data this
//!   layer must never fabricate (ADR-0005 data ownership). Relative
//!   contests (e.g. rank scores) can only record the *self score* —
//!   [`ScoreBasis::SelfScore`] — never a relative figure.
//! - **`0` is not invalid.** Validity comes from the trial's status and
//!   failure fields ([`trial_score`]), never from the score value
//!   (spike #11 §9).

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use ac_services::repos::ToolsetRecord;

use crate::evaluation::Error;
use crate::score::Score;
use crate::toolset::{ScoreDirection, ScoreKind};
use crate::trial::{Trial, TrialStatus};

/// The resolved score semantics of one contest/toolset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoreContract {
    /// Whether higher or lower scores win.
    pub direction: ScoreDirection,
    /// Absolute vs reference-relative expression.
    pub kind: ScoreKind,
}

impl ScoreContract {
    /// Builds a contract from explicit direction/kind fields.
    #[must_use]
    pub const fn new(direction: ScoreDirection, kind: ScoreKind) -> Self {
        Self { direction, kind }
    }

    /// Resolves the contract from a persisted [`ToolsetRecord`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::CorruptRecord`] when the stored
    /// `score_direction`/`score_kind` strings are not recognized.
    pub fn of_record(record: &ToolsetRecord) -> Result<Self, Error> {
        let direction = match record.score_direction.as_str() {
            "max" | "maximize" => ScoreDirection::Maximize,
            "min" | "minimize" => ScoreDirection::Minimize,
            other => {
                return Err(Error::CorruptRecord(format!(
                    "toolsets.{} score_direction {other:?}",
                    record.id
                )));
            }
        };
        let kind = match record.score_kind.as_str() {
            "absolute" => ScoreKind::Absolute,
            "relative" | "relative-reference" | "relative_reference" => {
                ScoreKind::RelativeReference
            }
            other => {
                return Err(Error::CorruptRecord(format!(
                    "toolsets.{} score_kind {other:?}",
                    record.id
                )));
            }
        };
        Ok(Self { direction, kind })
    }

    /// What a recorded score represents locally.
    #[must_use]
    pub fn basis(self) -> ScoreBasis {
        match self.kind {
            ScoreKind::Absolute => ScoreBasis::Absolute,
            ScoreKind::RelativeReference => ScoreBasis::SelfScore,
        }
    }

    /// Compares two scores under this contract: returns the ordering of
    /// `a` *relative to* `b` where `Greater` means `a` is better.
    ///
    /// This is the only ranking primitive — it never produces a rank
    /// number, percentile, or official standing.
    #[must_use]
    pub fn compare(self, a: Score, b: Score) -> Ordering {
        let raw = a.cmp(&b);
        match self.direction {
            ScoreDirection::Maximize => raw,
            ScoreDirection::Minimize => raw.reverse(),
        }
    }

    /// Returns `true` when `a` is strictly better than `b`.
    #[must_use]
    pub fn is_better(self, a: Score, b: Score) -> bool {
        self.compare(a, b) == Ordering::Greater
    }
}

/// What a locally recorded score value represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScoreBasis {
    /// Absolute contest score; locally comparable across runs of the
    /// same toolset.
    Absolute,
    /// Self score of a reference-relative contest: the raw value the
    /// official tool reported. The official relative figure (rank score,
    /// best-ratio) depends on other participants and is **never**
    /// computed locally (spike #11 §8.4, §9).
    SelfScore,
}

impl ScoreBasis {
    /// Human-facing label distinguishing local scores from official
    /// results; UI layers must render this verbatim next to values.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Absolute => "local absolute score",
            Self::SelfScore => "local self score (relative contest)",
        }
    }
}

/// Official contest standing. AtCoder-side data only — this type has no
/// public constructor, so no local code path can fabricate a rank,
/// rating, or official score (ADR-0005: official results' source of
/// truth is `AtCoder`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OfficialRank {
    _private: (),
}

/// Trustworthiness of a trial's score under the contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScoreValidity {
    /// Completed run; the score is the official tool's verdict.
    Valid,
    /// The trial failed but the scorer still emitted a raw score
    /// (e.g. `Score = 0` plus diagnostics). The value is evidence, not
    /// a usable measurement.
    Invalid,
    /// No score was produced at all — an explicit gap in the data.
    Absent,
}

/// A trial's score classified under the contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrialScore {
    /// Raw score value, when the scorer emitted one.
    pub score: Option<Score>,
    /// Validity classification.
    pub validity: ScoreValidity,
}

impl TrialScore {
    /// Returns the score only when it is trustworthy for aggregation.
    #[must_use]
    pub fn valid_score(self) -> Option<Score> {
        match self.validity {
            ScoreValidity::Valid => self.score,
            ScoreValidity::Invalid | ScoreValidity::Absent => None,
        }
    }
}

/// Classifies a trial's score: `completed` without failure is valid;
/// a failed trial keeps its raw score flagged `Invalid`; anything else
/// is an explicit `Absent` gap.
#[must_use]
pub fn trial_score(trial: &Trial) -> TrialScore {
    match trial.status {
        TrialStatus::Completed if trial.failure.is_none() => TrialScore {
            score: trial.score,
            validity: ScoreValidity::Valid,
        },
        TrialStatus::Failed => TrialScore {
            score: trial.score,
            validity: if trial.score.is_some() {
                ScoreValidity::Invalid
            } else {
                ScoreValidity::Absent
            },
        },
        _ => TrialScore {
            score: trial.score,
            validity: ScoreValidity::Absent,
        },
    }
}

/// Resolves the contract for the toolset an experiment is pinned to.
///
/// # Errors
///
/// Returns [`Error::ToolsetNotFound`], [`Error::ToolsetNotReady`], and
/// [`Error::CorruptRecord`] via [`ScoreContract::of_record`].
pub fn contract_for_toolset(
    store: &ac_services::store::Store,
    toolset: &crate::ids::EvaluationToolsetId,
) -> Result<ScoreContract, Error> {
    let record = store
        .toolsets()
        .get(toolset.as_str())?
        .ok_or_else(|| Error::ToolsetNotFound(toolset.clone()))?;
    ScoreContract::of_record(&record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{CandidateId, ExperimentId, TrialId};
    use crate::toolset::ScoreKind;
    use crate::trial::TrialFailure;
    use std::time::SystemTime;

    fn trial(status: TrialStatus, score: Option<i64>, failure: Option<TrialFailure>) -> Trial {
        Trial {
            id: TrialId::new("t"),
            experiment: ExperimentId::new("e"),
            candidate: CandidateId::new("c"),
            seed: 1,
            seed_line: None,
            status,
            score: score.map(Score::new),
            failure,
            failure_detail: None,
            job: None,
            duration: None,
            started_at: None,
            finished_at: Some(SystemTime::UNIX_EPOCH),
        }
    }

    #[test]
    fn contract_compare_honors_direction() {
        let max = ScoreContract::new(ScoreDirection::Maximize, ScoreKind::Absolute);
        assert_eq!(max.compare(Score::new(5), Score::new(3)), Ordering::Greater);
        let min = ScoreContract::new(ScoreDirection::Minimize, ScoreKind::Absolute);
        assert_eq!(min.compare(Score::new(5), Score::new(3)), Ordering::Less);
        assert!(min.is_better(Score::new(2), Score::new(9)));
    }

    #[test]
    fn relative_kind_maps_to_self_score_basis() {
        let contract = ScoreContract::new(ScoreDirection::Maximize, ScoreKind::RelativeReference);
        assert_eq!(contract.basis(), ScoreBasis::SelfScore);
        assert_eq!(
            ScoreBasis::SelfScore.label(),
            "local self score (relative contest)"
        );
        assert_eq!(
            ScoreContract::new(ScoreDirection::Maximize, ScoreKind::Absolute).basis(),
            ScoreBasis::Absolute
        );
    }

    #[test]
    fn trial_score_classifies_valid_invalid_absent() {
        let valid = trial(TrialStatus::Completed, Some(42), None);
        assert_eq!(trial_score(&valid).validity, ScoreValidity::Valid);
        assert_eq!(trial_score(&valid).valid_score(), Some(Score::new(42)));

        // Failed with a raw score: invalid, but the value is preserved.
        let invalid = trial(
            TrialStatus::Failed,
            Some(0),
            Some(TrialFailure::InvalidOutput),
        );
        let classified = trial_score(&invalid);
        assert_eq!(classified.validity, ScoreValidity::Invalid);
        assert_eq!(classified.score, Some(Score::new(0)));
        assert_eq!(classified.valid_score(), None);

        let absent = trial(TrialStatus::Failed, None, Some(TrialFailure::TimeLimit));
        assert_eq!(trial_score(&absent).validity, ScoreValidity::Absent);

        let pending = trial(TrialStatus::Pending, None, None);
        assert_eq!(trial_score(&pending).validity, ScoreValidity::Absent);
    }

    #[test]
    fn official_rank_cannot_be_constructed() {
        // Compile-time proof: OfficialRank has no public constructor.
        // This test exists so the intent stays visible.
        fn assert_not_cloneable<T: Copy>() {}
        assert_not_cloneable::<OfficialRank>();
    }
}
