//! Trial aggregation and candidate ranking input (H-04/H-05 groundwork,
//! issue #31).
//!
//! [`aggregate`] folds an experiment's persisted trials into per-candidate
//! [`CandidateAggregate`]s under a resolved [`ScoreContract`]. The
//! aggregation is deliberately explicit about gaps:
//!
//! - only [`ScoreValidity::Valid`] scores enter statistics — invalid and
//!   absent outcomes are counted separately, never silently dropped or
//!   coerced to `0` (spike #11 §9);
//! - ranking uses [`ScoreContract::compare`], so max/min contests order
//!   correctly, and candidates without any valid score rank last;
//! - results are **local scores** under the contract's [`ScoreBasis`] —
//!   never official ranks (see [`crate::experiment::contract`]).
//!
//! This is the input #32 (comparison/candidate selection) builds on.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use ac_services::store::Store;

use crate::evaluation::{Error, trial_from_record};
use crate::experiment::contract::{ScoreContract, ScoreValidity, trial_score};
use crate::ids::{CandidateId, ExperimentId};
use crate::score::Score;
use crate::trial::Trial;

/// Summary statistics over a candidate's valid scores.
///
/// Quantiles and the median use linear interpolation on the ascending
/// order statistics of the raw `i64` values (the same convention as
/// `numpy`'s default "linear" method): for quantile `q` the position is
/// `q * (n - 1)` and the result interpolates between the two nearest
/// order statistics. `variance` is the **population** variance
/// (`Σ(x-mean)² / n`), not the sample variance. Median/quantiles are
/// direction-agnostic order statistics; `best`/`worst` follow the
/// contract's [`ScoreDirection`]. All `f64` fields are derived from
/// `i64` scores, so they are exact only up to `2^53`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScoreStats {
    /// Number of valid scores aggregated.
    pub count: usize,
    /// Exact sum of valid scores (`i128` avoids overflow on large sets).
    pub sum: i128,
    /// Arithmetic mean of valid scores.
    pub mean: f64,
    /// Median (0.5-quantile) of valid scores.
    pub median: f64,
    /// 0.25-quantile of valid scores.
    pub q1: f64,
    /// 0.75-quantile of valid scores.
    pub q3: f64,
    /// Population variance of valid scores.
    pub variance: f64,
    /// Best valid score under the contract direction.
    pub best: Score,
    /// Worst valid score under the contract direction.
    pub worst: Score,
}

/// Per-candidate rollup of one experiment's trials.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CandidateAggregate {
    /// Candidate identifier.
    pub candidate: CandidateId,
    /// Trials that produced a valid score.
    pub valid: usize,
    /// Trials that failed but emitted a raw (invalid) score.
    pub invalid: usize,
    /// Trials with no score at all — explicit gaps.
    pub absent: usize,
    /// Statistics over valid scores; `None` when the candidate has none.
    pub stats: Option<ScoreStats>,
}

/// Whole-experiment aggregation: contract, per-candidate rollups, and
/// the contract-ordered ranking.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExperimentAggregate {
    /// Experiment aggregated.
    pub experiment: ExperimentId,
    /// Contract the aggregation was computed under.
    pub contract: ScoreContract,
    /// Total trial rows considered.
    pub trials_total: usize,
    /// Candidates ordered best-first under the contract; candidates
    /// without valid scores sort last (ties by candidate id).
    pub ranking: Vec<CandidateAggregate>,
}

impl ExperimentAggregate {
    /// Candidate ids in ranking order — the candidate-selection input
    /// for #32.
    #[must_use]
    pub fn ranked_candidates(&self) -> Vec<CandidateId> {
        self.ranking
            .iter()
            .map(|agg| agg.candidate.clone())
            .collect()
    }
}

/// Aggregates `experiment`'s trials under `contract`.
///
/// # Errors
///
/// Returns [`Error::Store`] on query failure and [`Error::CorruptRecord`]
/// when a persisted trial row cannot be mapped.
pub fn aggregate(
    store: &Store,
    experiment: &ExperimentId,
    contract: ScoreContract,
) -> Result<ExperimentAggregate, Error> {
    let trials: Vec<Trial> = store
        .trials()
        .list_by_experiment(experiment.as_str())?
        .iter()
        .map(trial_from_record)
        .collect::<Result<_, _>>()?;

    let mut by_candidate: BTreeMap<CandidateId, Vec<Trial>> = BTreeMap::new();
    for trial in trials {
        by_candidate
            .entry(trial.candidate.clone())
            .or_default()
            .push(trial);
    }

    let trials_total = by_candidate.values().map(Vec::len).sum();
    let mut ranking: Vec<CandidateAggregate> = by_candidate
        .into_iter()
        .map(|(candidate, trials)| candidate_aggregate(candidate, &trials, contract))
        .collect();

    // Best-first under the contract; scoreless candidates last; ties by id.
    ranking.sort_by(|a, b| match (a.stats, b.stats) {
        (Some(sa), Some(sb)) => contract
            .compare(sb.best, sa.best)
            .then_with(|| a.candidate.cmp(&b.candidate)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.candidate.cmp(&b.candidate),
    });

    Ok(ExperimentAggregate {
        experiment: experiment.clone(),
        contract,
        trials_total,
        ranking,
    })
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn candidate_aggregate(
    candidate: CandidateId,
    trials: &[Trial],
    contract: ScoreContract,
) -> CandidateAggregate {
    let mut valid_scores: Vec<Score> = Vec::new();
    let mut invalid = 0usize;
    let mut absent = 0usize;
    for trial in trials {
        match trial_score(trial).validity {
            ScoreValidity::Valid => {
                if let Some(score) = trial.score {
                    valid_scores.push(score);
                } else {
                    absent += 1;
                }
            }
            ScoreValidity::Invalid => invalid += 1,
            ScoreValidity::Absent => absent += 1,
        }
    }

    let stats = if valid_scores.is_empty() {
        None
    } else {
        let mut best = valid_scores[0];
        let mut worst = valid_scores[0];
        let mut sum = 0i128;
        for score in &valid_scores {
            if contract.is_better(*score, best) {
                best = *score;
            }
            if contract.is_better(worst, *score) {
                worst = *score;
            }
            sum += i128::from(score.value());
        }
        let mut ordered: Vec<i64> = valid_scores.iter().map(|score| score.value()).collect();
        ordered.sort_unstable();
        let n = ordered.len();
        let mean = sum as f64 / n as f64;
        let quantile = |q: f64| -> f64 {
            let pos = q * (n - 1) as f64;
            let lo = pos.floor() as usize;
            let hi = pos.ceil() as usize;
            let frac = pos - lo as f64;
            ordered[lo] as f64 + (ordered[hi] as f64 - ordered[lo] as f64) * frac
        };
        let variance = ordered
            .iter()
            .map(|value| {
                let diff = *value as f64 - mean;
                diff * diff
            })
            .sum::<f64>()
            / n as f64;
        Some(ScoreStats {
            count: n,
            sum,
            mean,
            median: quantile(0.5),
            q1: quantile(0.25),
            q3: quantile(0.75),
            variance,
            best,
            worst,
        })
    };

    CandidateAggregate {
        candidate,
        valid: valid_scores.len(),
        invalid,
        absent,
        stats,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::toolset::{ScoreDirection, ScoreKind};
    use ac_services::repos::{ExperimentRecord, TrialRecord};

    fn store() -> Store {
        let mut store = Store::open_in_memory().expect("store");
        store.migrate().expect("migrate");
        store
    }

    fn insert_experiment(store: &Store) {
        store
            .experiments()
            .insert(&ExperimentRecord {
                id: "exp-agg".to_owned(),
                session_id: None,
                problem: "ahc001_a".to_owned(),
                toolset: "ts".to_owned(),
                seed_set: "seeds".to_owned(),
                candidates: vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
                status: "completed".to_owned(),
                created_at: 0,
                finished_at: None,
                detail: None,
                promoted_candidate: None,
            })
            .expect("experiment");
    }

    fn insert_trial(
        store: &Store,
        id: &str,
        candidate: &str,
        seed: &str,
        status: &str,
        score_value: Option<i64>,
        failure: Option<&str>,
    ) {
        store
            .trials()
            .insert(&TrialRecord {
                id: id.to_owned(),
                experiment_id: "exp-agg".to_owned(),
                candidate: candidate.to_owned(),
                seed: seed.to_owned(),
                seed_line: None,
                status: status.to_owned(),
                score: score_value,
                failure: failure.map(str::to_owned),
                failure_detail: None,
                job_id: None,
                duration_ms: None,
                started_at: None,
                finished_at: None,
                detail: None,
            })
            .expect("trial");
    }

    #[test]
    fn aggregate_ranks_by_contract_and_counts_gaps() {
        let store = store();
        insert_experiment(&store);
        // candidate a: valid 10, 30 → best 30 (max contract)
        insert_trial(&store, "t1", "a", "1", "completed", Some(10), None);
        insert_trial(&store, "t2", "a", "2", "completed", Some(30), None);
        // candidate b: one valid 20, one invalid-with-score, one absent
        insert_trial(&store, "t3", "b", "1", "completed", Some(20), None);
        insert_trial(
            &store,
            "t4",
            "b",
            "2",
            "failed",
            Some(0),
            Some("invalid_output"),
        );
        insert_trial(&store, "t5", "b", "3", "failed", None, Some("time_limit"));
        // candidate c: no valid scores at all
        insert_trial(&store, "t6", "c", "1", "failed", None, Some("tool_error"));

        let contract = ScoreContract::new(ScoreDirection::Maximize, ScoreKind::Absolute);
        let result = aggregate(&store, &ExperimentId::new("exp-agg"), contract).expect("aggregate");

        assert_eq!(result.trials_total, 6);
        let ranking = result.ranked_candidates();
        assert_eq!(
            ranking,
            vec![
                CandidateId::new("a"),
                CandidateId::new("b"),
                CandidateId::new("c")
            ]
        );
        let a = &result.ranking[0];
        assert_eq!(a.valid, 2);
        assert_eq!(a.stats.expect("stats").best, Score::new(30));
        assert!((a.stats.expect("stats").mean - 20.0).abs() < f64::EPSILON);
        let b = &result.ranking[1];
        assert_eq!((b.valid, b.invalid, b.absent), (1, 1, 1));
        let c = &result.ranking[2];
        assert_eq!(c.stats, None);
        assert_eq!((c.valid, c.invalid, c.absent), (0, 0, 1));
    }

    #[test]
    fn aggregate_minimize_contract_reverses_ranking() {
        let store = store();
        insert_experiment(&store);
        insert_trial(&store, "t1", "a", "1", "completed", Some(50), None);
        insert_trial(&store, "t2", "b", "1", "completed", Some(10), None);

        let contract = ScoreContract::new(ScoreDirection::Minimize, ScoreKind::Absolute);
        let result = aggregate(&store, &ExperimentId::new("exp-agg"), contract).expect("aggregate");
        // Lower is better: b (10) beats a (50).
        assert_eq!(result.ranking[0].candidate, CandidateId::new("b"));
        assert_eq!(result.ranking[0].stats.expect("stats").best, Score::new(10));
        assert_eq!(
            result.ranking[0].stats.expect("stats").worst,
            Score::new(10)
        );
    }
}
