//! Same-seed candidate comparison with explicit condition diffing
//! (H-05, issue #32).
//!
//! [`compare`] pairs the persisted trials of one candidate against a
//! baseline side — another candidate of the same experiment, or a
//! candidate of a *different* experiment — on the seed values both
//! sides actually evaluated. Trials are only paired when both produced
//! a [`ScoreValidity::Valid`] score under the subject experiment's
//! [`ScoreContract`]; everything else is reported as an explicit gap,
//! never silently dropped (spike #11 §9).
//!
//! **Condition differences are never hidden.** Both sides' manifests
//! are reduced to [`ExperimentConditions`] (toolset pin, seed-set
//! pins, limits, environment) and diffed field-by-field; the report
//! carries the full [`ConditionReport`] so callers can render or gate
//! on [`ConditionReport::matches`]. Comparing across experiments with
//! different toolset archives, seed contents, or limits is allowed —
//! the pairs are still computed — but the differences are part of the
//! result, not an error.
//!
//! Statistics reuse [`ScoreStats`] from [`super::aggregate`]
//! (sum/mean/median/Q1/Q3/population variance). Outlier flagging uses
//! the **Tukey fence** method: a seed is flagged when the candidate's
//! raw score on it falls outside `[Q1 − 1.5·IQR, Q3 + 1.5·IQR]` of that
//! candidate's own valid scores. The fence is direction-agnostic (it
//! flags distribution outliers, not bad scores) and is computed over
//! all valid trials of the candidate, not only paired ones; with fewer
//! than ~4 scores it is statistically weak but still reported.

use serde::{Deserialize, Serialize};

use ac_services::store::Store;

use crate::evaluation::{Error, trial_from_record};
use crate::experiment::aggregate::{self, CandidateAggregate};
use crate::experiment::contract::{ScoreContract, trial_score};
use crate::experiment::manager::ExperimentManager;
use crate::experiment::manifest::{EnvInfo, ExperimentManifest, SeedSetPin, ToolsetPin};
use crate::ids::{CandidateId, ExperimentId, ProblemId};
use crate::score::Score;
use crate::toolset::EvaluationLimits;
use crate::trial::Trial;

use crate::comparison::SeedComparison;

/// The baseline side of a comparison: an experiment plus a candidate
/// inside it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompareSide {
    /// Experiment the baseline candidate was evaluated in.
    pub experiment: ExperimentId,
    /// Baseline candidate.
    pub candidate: CandidateId,
}

/// How the caller picks the baseline when it is not named explicitly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BaselineChoice {
    /// A candidate inside the compared experiment.
    Candidate(CandidateId),
    /// A candidate of another experiment (conditions get diffed).
    CrossExperiment {
        /// Experiment holding the baseline candidate.
        experiment: ExperimentId,
        /// Baseline candidate.
        candidate: CandidateId,
    },
}

/// Comparison-relevant conditions extracted from an experiment
/// manifest. Everything that can change what a score *means* is pinned
/// here; candidate source/build pins are deliberately excluded — they
/// are the thing being compared.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExperimentConditions {
    /// Pinned toolset identity and archive fingerprint.
    pub toolset: ToolsetPin,
    /// Pinned seed sets, in evaluation order.
    pub seed_sets: Vec<SeedSetPin>,
    /// Evaluation limits in force.
    pub limits: EvaluationLimits,
    /// Platform/toolchain environment recorded at definition time.
    #[serde(rename = "environment")]
    pub env: EnvInfo,
}

impl ExperimentConditions {
    /// Extracts the comparison conditions of a manifest.
    #[must_use]
    pub fn of_manifest(manifest: &ExperimentManifest) -> Self {
        Self {
            toolset: manifest.toolset.clone(),
            seed_sets: manifest.seed_sets.clone(),
            limits: manifest.limits,
            env: manifest.env.clone(),
        }
    }
}

/// One field-level difference between two [`ExperimentConditions`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConditionDifference {
    /// Dotted field path (e.g. `toolset.archive_sha256`, `limits.time_limit_ms`).
    pub field: String,
    /// Value on the subject (compared) side.
    pub subject: String,
    /// Value on the baseline side.
    pub baseline: String,
}

/// Both sides' conditions plus their explicit differences.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConditionReport {
    /// Conditions of the compared experiment.
    pub subject: ExperimentConditions,
    /// Conditions of the baseline experiment.
    pub baseline: ExperimentConditions,
    /// Field-level differences; empty means identical conditions.
    pub differences: Vec<ConditionDifference>,
}

impl ConditionReport {
    /// `true` when both sides ran under identical conditions.
    #[must_use]
    pub fn matches(&self) -> bool {
        self.differences.is_empty()
    }
}

/// Diffs two condition sets field-by-field. Compared fields: every
/// [`ToolsetPin`] member, the seed-set pin list (compared as a whole —
/// order and content both matter), every [`EvaluationLimits`] member,
/// and the recorded environment.
#[must_use]
pub fn diff_conditions(
    subject: &ExperimentConditions,
    baseline: &ExperimentConditions,
) -> Vec<ConditionDifference> {
    fn val<T: serde::Serialize>(v: &T) -> serde_json::Value {
        serde_json::to_value(v).unwrap_or(serde_json::Value::Null)
    }
    fn push(
        diffs: &mut Vec<ConditionDifference>,
        field: &str,
        a: &serde_json::Value,
        b: &serde_json::Value,
    ) {
        if a != b {
            diffs.push(ConditionDifference {
                field: field.to_owned(),
                subject: render_value(a),
                baseline: render_value(b),
            });
        }
    }
    macro_rules! push {
        ($diffs:ident, $field:expr, $a:expr, $b:expr) => {
            push(&mut $diffs, $field, &val($a), &val($b))
        };
    }
    let mut diffs = Vec::new();
    let st = &subject.toolset;
    let bt = &baseline.toolset;
    push!(diffs, "toolset.id", &st.id, &bt.id);
    push!(
        diffs,
        "toolset.archive_sha256",
        &st.archive_sha256,
        &bt.archive_sha256
    );
    push!(diffs, "toolset.protocol", &st.protocol, &bt.protocol);
    push!(
        diffs,
        "toolset.score_direction",
        &st.score_direction,
        &bt.score_direction
    );
    push!(diffs, "toolset.score_kind", &st.score_kind, &bt.score_kind);
    push!(
        diffs,
        "toolset.seeds_version",
        &st.seeds_version,
        &bt.seeds_version
    );
    push_opt(
        &mut diffs,
        "toolset.toolchain",
        st.toolchain.as_ref(),
        bt.toolchain.as_ref(),
    );
    push!(diffs, "toolset.status", &st.status, &bt.status);
    if subject.seed_sets != baseline.seed_sets {
        diffs.push(ConditionDifference {
            field: "seed_sets".to_owned(),
            subject: format!(
                "{} set(s): {:?}",
                subject.seed_sets.len(),
                subject.seed_sets
            ),
            baseline: format!(
                "{} set(s): {:?}",
                baseline.seed_sets.len(),
                baseline.seed_sets
            ),
        });
    }
    push!(
        diffs,
        "limits.time_limit_ms",
        &subject.limits.time_limit_ms,
        &baseline.limits.time_limit_ms
    );
    push!(
        diffs,
        "limits.memory_limit_mb",
        &subject.limits.memory_limit_mb,
        &baseline.limits.memory_limit_mb
    );
    let se = &subject.env;
    let be = &baseline.env;
    push!(diffs, "environment.os", &se.os, &be.os);
    push!(diffs, "environment.arch", &se.arch, &be.arch);
    push_opt(
        &mut diffs,
        "environment.rustc_version",
        se.rustc_version.as_ref(),
        be.rustc_version.as_ref(),
    );
    push_opt(
        &mut diffs,
        "environment.cargo_version",
        se.cargo_version.as_ref(),
        be.cargo_version.as_ref(),
    );
    diffs
}

/// Renders a JSON value for display inside a [`ConditionDifference`].
fn render_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Null => "-".to_owned(),
        other => other.to_string(),
    }
}

fn push_opt<T: serde::Serialize>(
    diffs: &mut Vec<ConditionDifference>,
    field: &str,
    subject: Option<&T>,
    baseline: Option<&T>,
) {
    let render = |value: Option<&T>| {
        value.map_or_else(
            || "-".to_owned(),
            |v| serde_json::to_value(v).map_or_else(|_| "?".to_owned(), |json| render_value(&json)),
        )
    };
    let (a, b) = (render(subject), render(baseline));
    if a != b {
        diffs.push(ConditionDifference {
            field: field.to_owned(),
            subject: a,
            baseline: b,
        });
    }
}

/// Why a seed could not enter the candidate↔baseline pairing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnpairedReason {
    /// No trial of the candidate exists for this seed.
    CandidateMissing,
    /// No trial of the baseline exists for this seed.
    BaselineMissing,
    /// The candidate's trial produced no valid score.
    CandidateNoValidScore,
    /// The baseline's trial produced no valid score.
    BaselineNoValidScore,
}

/// A seed that exists on at least one side but could not be paired.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnpairedSeed {
    /// Seed value.
    pub seed: u64,
    /// Why pairing failed.
    pub reason: UnpairedReason,
}

/// Head-to-head result of one candidate against the baseline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VersusBaseline {
    /// Baseline side the pairing was computed against.
    pub baseline: CompareSide,
    /// Seeds where both sides produced valid scores.
    pub paired: usize,
    /// Paired seeds where the candidate beat the baseline under the
    /// contract direction.
    pub improved: usize,
    /// Paired seeds where the candidate lost to the baseline.
    pub regressed: usize,
    /// Paired seeds with equal scores.
    pub tied: usize,
    /// Mean of `candidate − baseline` raw deltas over paired seeds;
    /// `None` when nothing paired. Raw arithmetic delta — direction
    /// interpretation belongs to [`ScoreContract`].
    pub mean_delta: Option<f64>,
    /// Per-seed score pairs.
    pub seeds: Vec<SeedComparison>,
    /// Seeds that could not be paired, with the reason.
    pub unpaired: Vec<UnpairedSeed>,
    /// Seeds whose candidate score is a Tukey-fence outlier within the
    /// candidate's own valid-score distribution.
    pub outliers: Vec<u64>,
}

/// One candidate's row in an [`ExperimentComparison`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CandidateComparison {
    /// Candidate compared.
    pub candidate: CandidateId,
    /// Candidate's aggregate statistics over its valid scores.
    pub aggregate: CandidateAggregate,
    /// Head-to-head result against the baseline; `None` for the
    /// baseline candidate itself.
    pub versus_baseline: Option<VersusBaseline>,
}

/// Full comparison report: conditions, contract, and every candidate's
/// statistics and head-to-head pairing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExperimentComparison {
    /// Experiment the candidates belong to.
    pub experiment: ExperimentId,
    /// Problem under evaluation.
    #[serde(with = "crate::ids::problem_ref_string")]
    pub problem: ProblemId,
    /// Score contract of the compared experiment.
    pub contract: ScoreContract,
    /// Condition sets of both sides and their differences.
    pub conditions: ConditionReport,
    /// Baseline side used for pairing.
    pub baseline: CompareSide,
    /// Per-candidate rows, in manifest registration order minus the
    /// baseline candidate when it lives in the compared experiment.
    pub candidates: Vec<CandidateComparison>,
}

/// Compares every candidate of `experiment` against `baseline`.
///
/// `baseline` defaults are the caller's job — pass
/// [`BaselineChoice::Candidate`] with the promoted or first candidate.
///
/// # Errors
///
/// Returns [`Error::ExperimentNotFound`] for unknown experiments,
/// [`Error::CorruptRecord`] for undecodable manifests, and
/// [`Error::InvalidPlan`] when the baseline candidate is not part of
/// its experiment's manifest.
pub fn compare(
    store: &Store,
    experiment: &ExperimentId,
    baseline: BaselineChoice,
) -> Result<ExperimentComparison, Error> {
    let manager = ExperimentManager::new(store);
    let manifest = manager.manifest(experiment)?;
    let baseline_side = resolve_baseline(&manager, experiment, baseline)?;
    let baseline_manifest = if baseline_side.experiment == *experiment {
        // Same manifest already loaded; avoid a second decode.
        manifest.clone()
    } else {
        manager.manifest(&baseline_side.experiment)?
    };

    let subject_trials = load_trials(store, experiment)?;
    let baseline_trials = if baseline_side.experiment == *experiment {
        subject_trials.clone()
    } else {
        load_trials(store, &baseline_side.experiment)?
    };

    let contract = ScoreContract {
        direction: manifest.toolset.score_direction,
        kind: manifest.toolset.score_kind,
    };
    let aggregate_report = aggregate::aggregate(store, experiment, contract)?;
    let aggregates: std::collections::BTreeMap<String, CandidateAggregate> = aggregate_report
        .ranking
        .into_iter()
        .map(|agg| (agg.candidate.as_str().to_owned(), agg))
        .collect();

    let mut candidates = Vec::new();
    for pin in &manifest.candidates {
        let candidate = pin.id.clone();
        if baseline_side.experiment == *experiment && candidate == baseline_side.candidate {
            continue;
        }
        let agg = aggregates
            .get(candidate.as_str())
            .cloned()
            .unwrap_or_else(|| empty_aggregate(candidate.clone()));
        let versus = pair_against(
            &subject_trials,
            &candidate,
            &baseline_trials,
            &baseline_side.candidate,
            baseline_side.clone(),
            contract,
        );
        candidates.push(CandidateComparison {
            candidate,
            aggregate: agg,
            versus_baseline: Some(versus),
        });
    }
    let problem = manifest
        .candidates
        .first()
        .map(|pin| pin.problem.clone())
        .ok_or_else(|| {
            Error::CorruptRecord(format!("experiment {experiment} pins no candidates"))
        })?;

    Ok(ExperimentComparison {
        experiment: experiment.clone(),
        problem,
        contract,
        conditions: ConditionReport {
            subject: ExperimentConditions::of_manifest(&manifest),
            baseline: ExperimentConditions::of_manifest(&baseline_manifest),
            differences: Vec::new(),
        }
        .with_differences(),
        baseline: baseline_side,
        candidates,
    })
}

impl ConditionReport {
    fn with_differences(mut self) -> Self {
        self.differences = diff_conditions(&self.subject, &self.baseline);
        self
    }
}

fn empty_aggregate(candidate: CandidateId) -> CandidateAggregate {
    CandidateAggregate {
        candidate,
        valid: 0,
        invalid: 0,
        absent: 0,
        stats: None,
    }
}

/// Resolves a [`BaselineChoice`] into a concrete [`CompareSide`],
/// validating that the candidate is pinned by its experiment's
/// manifest.
fn resolve_baseline(
    manager: &ExperimentManager<'_>,
    experiment: &ExperimentId,
    choice: BaselineChoice,
) -> Result<CompareSide, Error> {
    let side = match choice {
        BaselineChoice::Candidate(candidate) => CompareSide {
            experiment: experiment.clone(),
            candidate,
        },
        BaselineChoice::CrossExperiment {
            experiment,
            candidate,
        } => CompareSide {
            experiment,
            candidate,
        },
    };
    let manifest = manager.manifest(&side.experiment)?;
    if !manifest
        .candidates
        .iter()
        .any(|pin| pin.id == side.candidate)
    {
        return Err(Error::UnknownCandidate {
            experiment: side.experiment.clone(),
            candidate: side.candidate.clone(),
        });
    }
    Ok(side)
}

fn load_trials(store: &Store, experiment: &ExperimentId) -> Result<Vec<Trial>, Error> {
    store
        .trials()
        .list_by_experiment(experiment.as_str())?
        .iter()
        .map(trial_from_record)
        .collect()
}

/// Pairs one candidate's trials against the baseline candidate's on
/// shared seed values and computes the head-to-head statistics.
#[allow(clippy::cast_precision_loss)]
fn pair_against(
    subject_trials: &[Trial],
    candidate: &CandidateId,
    baseline_trials: &[Trial],
    baseline_candidate: &CandidateId,
    baseline_side: CompareSide,
    contract: ScoreContract,
) -> VersusBaseline {
    fn by_seed<'a>(
        trials: &'a [Trial],
        id: &CandidateId,
    ) -> std::collections::BTreeMap<u64, &'a Trial> {
        trials
            .iter()
            .filter(|trial| &trial.candidate == id)
            .map(|trial| (trial.seed, trial))
            .collect()
    }
    let cand = by_seed(subject_trials, candidate);
    let base = by_seed(baseline_trials, baseline_candidate);

    let mut seeds = Vec::new();
    let mut unpaired = Vec::new();
    let mut improved = 0usize;
    let mut regressed = 0usize;
    let mut tied = 0usize;
    let mut delta_sum = 0i128;

    let all_seeds: std::collections::BTreeSet<u64> =
        cand.keys().chain(base.keys()).copied().collect();
    for seed in all_seeds {
        let cand_trial = cand.get(&seed).copied();
        let base_trial = base.get(&seed).copied();
        let cand_score = cand_trial.and_then(valid_score);
        let base_score = base_trial.and_then(valid_score);
        if let (Some(c), Some(b)) = (cand_score, base_score) {
            seeds.push(SeedComparison {
                seed,
                baseline: b,
                candidate: c,
            });
            delta_sum += i128::from(c.value()) - i128::from(b.value());
            if contract.is_better(c, b) {
                improved += 1;
            } else if contract.is_better(b, c) {
                regressed += 1;
            } else {
                tied += 1;
            }
        } else {
            let reason = if cand_trial.is_none() {
                UnpairedReason::CandidateMissing
            } else if base_trial.is_none() {
                UnpairedReason::BaselineMissing
            } else if cand_score.is_none() {
                UnpairedReason::CandidateNoValidScore
            } else {
                UnpairedReason::BaselineNoValidScore
            };
            unpaired.push(UnpairedSeed { seed, reason });
        }
    }

    let paired = seeds.len();
    let mean_delta = (paired > 0).then(|| delta_sum as f64 / paired as f64);
    let outliers = tukey_outlier_seeds(subject_trials, candidate);

    VersusBaseline {
        baseline: baseline_side,
        paired,
        improved,
        regressed,
        tied,
        mean_delta,
        seeds,
        unpaired,
        outliers,
    }
}

fn valid_score(trial: &Trial) -> Option<Score> {
    trial_score(trial).valid_score()
}

/// Seeds whose candidate score is a Tukey-fence outlier: outside
/// `[Q1 − 1.5·IQR, Q3 + 1.5·IQR]` of the candidate's valid scores
/// (population quantiles as in [`ScoreStats`]). Direction-agnostic —
/// see the module docs for the method contract.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn tukey_outlier_seeds(trials: &[Trial], candidate: &CandidateId) -> Vec<u64> {
    let mut scores: Vec<(u64, i64)> = trials
        .iter()
        .filter(|trial| &trial.candidate == candidate)
        .filter_map(|trial| valid_score(trial).map(|s| (trial.seed, s.value())))
        .collect();
    if scores.len() < 4 {
        // The fence is meaningless below four points; report nothing
        // rather than flag noise.
        return Vec::new();
    }
    scores.sort_by_key(|(_, value)| *value);
    let values: Vec<f64> = scores.iter().map(|(_, v)| *v as f64).collect();
    let quantile = |q: f64| -> f64 {
        let pos = q * (values.len() - 1) as f64;
        let lo = pos.floor() as usize;
        let hi = pos.ceil() as usize;
        let frac = pos - lo as f64;
        values[lo] + (values[hi] - values[lo]) * frac
    };
    let q1 = quantile(0.25);
    let q3 = quantile(0.75);
    let iqr = q3 - q1;
    let (lo, hi) = (q1 - 1.5 * iqr, q3 + 1.5 * iqr);
    scores
        .into_iter()
        .filter(|(_, value)| {
            let v = *value as f64;
            v < lo || v > hi
        })
        .map(|(seed, _)| seed)
        .collect()
}

/// Convenience: the default baseline for `experiment` — its promoted
/// candidate when set, else its first manifest candidate.
///
/// # Errors
///
/// Same as [`compare`]; additionally [`Error::InvalidPlan`] when the
/// experiment has no candidates.
pub fn default_baseline(store: &Store, experiment: &ExperimentId) -> Result<CompareSide, Error> {
    let manager = ExperimentManager::new(store);
    let record = store
        .experiments()
        .get(experiment.as_str())?
        .ok_or_else(|| Error::ExperimentNotFound(experiment.clone()))?;
    let manifest = manager.manifest(experiment)?;
    let candidate = record
        .promoted_candidate
        .map(CandidateId::new)
        .filter(|id| manifest.candidates.iter().any(|pin| &pin.id == id))
        .or_else(|| manifest.candidates.first().map(|pin| pin.id.clone()))
        .ok_or_else(|| Error::InvalidPlan(format!("experiment {experiment} has no candidates")))?;
    Ok(CompareSide {
        experiment: experiment.clone(),
        candidate,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::toolset::{ScoreDirection, ScoreKind, ToolProtocol};
    use crate::trial::TrialStatus;

    fn conditions(
        archive: &str,
        seeds: Vec<SeedSetPin>,
        time_limit: Option<u64>,
    ) -> ExperimentConditions {
        ExperimentConditions {
            toolset: ToolsetPin {
                id: crate::ids::EvaluationToolsetId::new("ts"),
                archive_sha256: archive.to_owned(),
                protocol: ToolProtocol::Batch,
                score_direction: ScoreDirection::Maximize,
                score_kind: ScoreKind::Absolute,
                seeds_version: None,
                toolchain: None,
                status: "ready".to_owned(),
            },
            seed_sets: seeds,
            limits: EvaluationLimits {
                time_limit_ms: time_limit,
                memory_limit_mb: None,
            },
            env: EnvInfo::default(),
        }
    }

    #[test]
    fn diff_conditions_reports_field_level_differences() {
        let a = conditions("aa", vec![], Some(1000));
        let b = conditions("bb", vec![], Some(2000));
        let diffs = diff_conditions(&a, &b);
        let fields: Vec<&str> = diffs.iter().map(|d| d.field.as_str()).collect();
        assert!(fields.contains(&"toolset.archive_sha256"));
        assert!(fields.contains(&"limits.time_limit_ms"));
        assert!(!fields.contains(&"toolset.id"));
    }

    #[test]
    fn identical_conditions_have_no_differences() {
        let a = conditions("aa", vec![], None);
        assert_eq!(diff_conditions(&a, &a), Vec::<ConditionDifference>::new());
    }

    #[test]
    fn tukey_fence_flags_only_distribution_outliers() {
        // 10,11,12,13,14,15,16,17 plus one huge outlier.
        let trials: Vec<Trial> = [10i64, 11, 12, 13, 14, 15, 16, 17, 1000]
            .into_iter()
            .enumerate()
            .map(|(i, v)| Trial {
                id: crate::ids::TrialId::new(format!("t{i}")),
                experiment: ExperimentId::new("e"),
                candidate: CandidateId::new("c"),
                seed: i as u64 + 1,
                seed_line: None,
                status: TrialStatus::Completed,
                score: Some(Score::new(v)),
                failure: None,
                failure_detail: None,
                job: None,
                duration: None,
                started_at: None,
                finished_at: None,
            })
            .collect();
        let outliers = tukey_outlier_seeds(&trials, &CandidateId::new("c"));
        assert_eq!(outliers, vec![9]);
    }

    #[test]
    fn small_samples_never_flag_outliers() {
        let trials: Vec<Trial> = [1i64, 2, 1000]
            .into_iter()
            .enumerate()
            .map(|(i, v)| Trial {
                id: crate::ids::TrialId::new(format!("t{i}")),
                experiment: ExperimentId::new("e"),
                candidate: CandidateId::new("c"),
                seed: i as u64 + 1,
                seed_line: None,
                status: TrialStatus::Completed,
                score: Some(Score::new(v)),
                failure: None,
                failure_detail: None,
                job: None,
                duration: None,
                started_at: None,
                finished_at: None,
            })
            .collect();
        assert_eq!(
            tukey_outlier_seeds(&trials, &CandidateId::new("c")),
            Vec::<u64>::new()
        );
    }
}
