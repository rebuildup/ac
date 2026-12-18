//! Experiment policy model: retention, re-evaluation, and candidate
//! protection (H-04, issue #31).
//!
//! Long-running AHC sessions accumulate huge solver outputs and partial
//! results; this module defines *what may be dropped, re-run, or must be
//! preserved* so multi-day experiments stay auditable (AC-06) without
//! unbounded disk growth. Policies are plain data: the per-experiment
//! copy rides inside the reproducibility manifest
//! ([`crate::experiment::manifest::ExperimentManifest`]), and a global
//! default is persisted in the `meta` table under [`META_KEY`].
//!
//! Invariants the policy encodes:
//!
//! - Trial rows and scores are **never** deleted — they are the
//!   experiment's results. Retention may only prune artifact *files*
//!   (logs, outputs), and only after recording the gap explicitly in
//!   `trials.detail`.
//! - Completed trials are evidence. Re-evaluation re-runs failed or
//!   cancelled trials; completed trials re-run only under an explicit
//!   `force_completed` opt-in.
//! - Protected candidates and baselines are exempt from artifact
//!   pruning — "important" results stay inspectable.

use std::collections::BTreeSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use ac_services::store::Store;

use crate::evaluation::Error;
use crate::ids::{BaselineId, CandidateId, TrialId};
use crate::trial::{Trial, TrialStatus};

/// `meta` key holding the global default [`ExperimentPolicy`] as JSON.
pub const META_KEY: &str = "heuristic.experiment.policy";

/// How long trial artifact files (logs, solver outputs) are kept.
///
/// `None` means keep forever — the AHC default, because contest
/// debugging routinely needs old outputs. `Some(ttl)` allows a sweeper
/// to prune artifacts of terminal trials older than `ttl`, always
/// recording the gap on the trial row first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionPolicy {
    /// Artifact retention window; `None` keeps artifacts indefinitely.
    pub artifact_ttl: Option<Duration>,
    /// Per-artifact byte cap recorded for the job layer. This is a
    /// *policy statement* — enforcement happens where artifacts are
    /// produced (`JobLimits::max_output_bytes`); the manifest records it
    /// so truncation stays attributable.
    pub max_artifact_bytes: Option<u64>,
    /// Whether failed trials keep their artifacts. Failure diagnostics
    /// are usually the point of keeping them; default `true`.
    pub keep_failed_artifacts: bool,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            artifact_ttl: None,
            max_artifact_bytes: None,
            keep_failed_artifacts: true,
        }
    }
}

/// Which non-terminal or suspect trials a re-evaluation pass may
/// re-dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReevaluationPolicy {
    /// Re-run trials that finished `failed` (timeout, invalid output,
    /// tool error). Default `true`: failures are often transient.
    pub rerun_failed: bool,
    /// Re-run trials that finished `cancelled`. Default `true`.
    pub rerun_cancelled: bool,
    /// Re-run trials that finished `completed`. Default `false` —
    /// completed results are evidence and re-running them silently
    /// would invalidate comparisons.
    pub force_completed: bool,
}

impl Default for ReevaluationPolicy {
    fn default() -> Self {
        Self {
            rerun_failed: true,
            rerun_cancelled: true,
            force_completed: false,
        }
    }
}

/// Candidates and baselines whose artifacts must survive retention
/// sweeps. Membership is by identifier, so protection follows the
/// candidate across experiments.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectionPolicy {
    /// Candidate ids exempt from artifact pruning.
    pub candidates: BTreeSet<CandidateId>,
    /// Baseline ids exempt from artifact pruning.
    pub baselines: BTreeSet<BaselineId>,
}

impl ProtectionPolicy {
    /// Returns `true` when `candidate` is protected.
    #[must_use]
    pub fn protects_candidate(&self, candidate: &CandidateId) -> bool {
        self.candidates.contains(candidate)
    }

    /// Returns `true` when `baseline` is protected.
    #[must_use]
    pub fn protects_baseline(&self, baseline: &BaselineId) -> bool {
        self.baselines.contains(baseline)
    }
}

/// The full policy bundle persisted per experiment (and optionally as
/// the global default in `meta`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExperimentPolicy {
    /// Artifact retention rules.
    pub retention: RetentionPolicy,
    /// Re-evaluation selection rules.
    pub reevaluation: ReevaluationPolicy,
    /// Important-candidate/baseline protection.
    pub protection: ProtectionPolicy,
}

impl ExperimentPolicy {
    /// Loads the global default policy from `meta`, falling back to
    /// [`ExperimentPolicy::default`] when unset or undecodable.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] on query failure.
    pub fn load_default(store: &Store) -> Result<Self, Error> {
        let Some(text) = store.meta().get(META_KEY)? else {
            return Ok(Self::default());
        };
        Ok(serde_json::from_str(&text).unwrap_or_default())
    }

    /// Persists the global default policy to `meta`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] on write failure and [`Error::Json`] on
    /// serialization failure.
    pub fn save_default(&self, store: &Store) -> Result<(), Error> {
        store.meta().set(META_KEY, &serde_json::to_string(self)?)?;
        Ok(())
    }
}

/// A retention decision for one trial's artifacts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetentionAction {
    /// Artifacts may be pruned; the caller must record the gap on the
    /// trial row ([`crate::experiment::manager::ExperimentManager::mark_artifacts_pruned`])
    /// before deleting files.
    PruneArtifacts {
        /// Trial whose artifacts are eligible.
        trial: TrialId,
    },
    /// Artifacts must be kept (protected candidate, failed trial under
    /// `keep_failed_artifacts`, or within the retention window).
    Keep {
        /// Trial evaluated.
        trial: TrialId,
        /// Why artifacts are retained.
        reason: RetainReason,
    },
}

/// Why a trial's artifacts are retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetainReason {
    /// Candidate is in the protection set.
    Protected,
    /// Trial failed and `keep_failed_artifacts` is set.
    FailedArtifactsKept,
    /// Trial is not terminal yet — results are still being produced.
    InFlight,
    /// Within the retention TTL (or TTL disabled).
    WithinTtl,
}

/// Decides retention for every trial of an experiment.
///
/// `now` is the evaluation instant; `finished_at` ages are measured from
/// it. Trials without `finished_at` are treated as in-flight.
#[must_use]
pub fn plan_retention(
    trials: &[Trial],
    policy: &ExperimentPolicy,
    now: std::time::SystemTime,
) -> Vec<RetentionAction> {
    trials
        .iter()
        .map(|trial| {
            if policy.protection.protects_candidate(&trial.candidate) {
                return RetentionAction::Keep {
                    trial: trial.id.clone(),
                    reason: RetainReason::Protected,
                };
            }
            match trial.status {
                TrialStatus::Pending | TrialStatus::Running => RetentionAction::Keep {
                    trial: trial.id.clone(),
                    reason: RetainReason::InFlight,
                },
                TrialStatus::Failed if policy.retention.keep_failed_artifacts => {
                    RetentionAction::Keep {
                        trial: trial.id.clone(),
                        reason: RetainReason::FailedArtifactsKept,
                    }
                }
                _ => match (policy.retention.artifact_ttl, trial.finished_at) {
                    (Some(ttl), Some(finished))
                        if now.duration_since(finished).is_ok_and(|age| age > ttl) =>
                    {
                        RetentionAction::PruneArtifacts {
                            trial: trial.id.clone(),
                        }
                    }
                    _ => RetentionAction::Keep {
                        trial: trial.id.clone(),
                        reason: RetainReason::WithinTtl,
                    },
                },
            }
        })
        .collect()
}

/// Selects the trials a re-evaluation pass should re-dispatch, per
/// [`ReevaluationPolicy`]. Pending trials are not "re"-evaluations —
/// they have simply never run and are dispatched by the normal runner.
#[must_use]
pub fn select_reevaluation(trials: &[Trial], policy: &ReevaluationPolicy) -> Vec<TrialId> {
    trials
        .iter()
        .filter(|trial| match trial.status {
            TrialStatus::Failed => policy.rerun_failed,
            TrialStatus::Cancelled => policy.rerun_cancelled,
            TrialStatus::Completed => policy.force_completed,
            TrialStatus::Pending | TrialStatus::Running => false,
        })
        .map(|trial| trial.id.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{ExperimentId, TrialId};
    use std::time::{Duration, SystemTime};

    fn trial(id: &str, candidate: &str, status: TrialStatus) -> Trial {
        Trial {
            id: TrialId::new(id),
            experiment: ExperimentId::new("exp-1"),
            candidate: CandidateId::new(candidate),
            seed: 1,
            seed_line: None,
            status,
            score: None,
            failure: None,
            failure_detail: None,
            job: None,
            duration: None,
            started_at: None,
            finished_at: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(100)),
        }
    }

    #[test]
    fn retention_keeps_protected_and_failed_by_default() {
        let policy = ExperimentPolicy {
            protection: ProtectionPolicy {
                candidates: BTreeSet::from([CandidateId::new("vip")]),
                baselines: BTreeSet::new(),
            },
            ..ExperimentPolicy::default()
        };
        let trials = vec![
            trial("t1", "vip", TrialStatus::Completed),
            trial("t2", "other", TrialStatus::Completed),
            trial("t3", "other", TrialStatus::Failed),
            trial("t4", "other", TrialStatus::Running),
        ];
        let actions = plan_retention(
            &trials,
            &policy,
            SystemTime::UNIX_EPOCH + Duration::from_secs(200),
        );
        assert!(matches!(
            actions[0],
            RetentionAction::Keep {
                reason: RetainReason::Protected,
                ..
            }
        ));
        assert!(matches!(
            actions[2],
            RetentionAction::Keep {
                reason: RetainReason::FailedArtifactsKept,
                ..
            }
        ));
        assert!(matches!(
            actions[3],
            RetentionAction::Keep {
                reason: RetainReason::InFlight,
                ..
            }
        ));
        // Default TTL is None → completed non-protected trial keeps too.
        assert!(matches!(actions[1], RetentionAction::Keep { .. }));
    }

    #[test]
    fn retention_prunes_only_after_ttl() {
        let policy = ExperimentPolicy {
            retention: RetentionPolicy {
                artifact_ttl: Some(Duration::from_secs(50)),
                ..RetentionPolicy::default()
            },
            ..ExperimentPolicy::default()
        };
        let trials = vec![trial("t1", "c", TrialStatus::Completed)];
        // finished_at = epoch+100s; now = epoch+200s → age 100s > 50s.
        let actions = plan_retention(
            &trials,
            &policy,
            SystemTime::UNIX_EPOCH + Duration::from_secs(200),
        );
        assert!(matches!(actions[0], RetentionAction::PruneArtifacts { .. }));
        // now = epoch+120s → age 20s < 50s.
        let actions = plan_retention(
            &trials,
            &policy,
            SystemTime::UNIX_EPOCH + Duration::from_secs(120),
        );
        assert!(matches!(
            actions[0],
            RetentionAction::Keep {
                reason: RetainReason::WithinTtl,
                ..
            }
        ));
    }

    #[test]
    fn reeval_selects_failed_and_cancelled_not_completed() {
        let policy = ReevaluationPolicy::default();
        let trials = vec![
            trial("t1", "c", TrialStatus::Failed),
            trial("t2", "c", TrialStatus::Cancelled),
            trial("t3", "c", TrialStatus::Completed),
            trial("t4", "c", TrialStatus::Pending),
        ];
        let picked = select_reevaluation(&trials, &policy);
        assert_eq!(picked, vec![TrialId::new("t1"), TrialId::new("t2")]);

        let force = ReevaluationPolicy {
            force_completed: true,
            ..ReevaluationPolicy::default()
        };
        let picked = select_reevaluation(&trials, &force);
        assert_eq!(picked.len(), 3);
    }

    #[test]
    fn policy_meta_roundtrip() {
        let mut store = Store::open_in_memory().expect("store");
        store.migrate().expect("migrate");
        let policy = ExperimentPolicy {
            protection: ProtectionPolicy {
                candidates: BTreeSet::from([CandidateId::new("best")]),
                baselines: BTreeSet::new(),
            },
            ..ExperimentPolicy::default()
        };
        policy.save_default(&store).expect("save");
        let loaded = ExperimentPolicy::load_default(&store).expect("load");
        assert_eq!(loaded, policy);
        assert!(
            loaded
                .protection
                .protects_candidate(&CandidateId::new("best"))
        );
    }
}
