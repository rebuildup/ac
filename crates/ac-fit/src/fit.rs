//! Resource-fit contract and derivation (issue #502, §8.2, I-19).
//!
//! [`assess`] combines three evidence sources per resource — static
//! [`BoundResult`]s, measured run observations, and the declared limit —
//! into a [`ResourceFit`]. The module is deliberately conservative:
//!
//! - Only bounds whose [`CostKind`] unit matches the resource are
//!   compared. Time accepts `elapsed_ms_estimate`; memory accepts
//!   `bytes_peak`/`bytes_allocated`. Everything else — including
//!   unitless work counts — is ignored rather than compared across
//!   units.
//! - A sound *upper* endpoint at or below the limit is the only bound
//!   evidence for fit; a sound *lower* endpoint above the limit is the
//!   only bound evidence for guaranteed exceed. An upper bound above the
//!   limit proves nothing about the actual cost and yields only an
//!   `Inconclusive` record.
//! - `Estimate`/`Empirical` derivations compare their `estimate`
//!   endpoint and are always `sound: false`.
//! - No probability or percentage is ever produced.

use std::cmp::Ordering;
use std::fmt::Write as _;

use ac_analysis::{BoundResult, CostKind, Derivation, NumericValue};
use serde::{Deserialize, Serialize};

/// The resource axis a fit verdict covers. The two axes are never
/// compared against each other (time milliseconds vs. memory bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    /// Wall-clock time limit, milliseconds.
    TimeMs,
    /// Memory limit, bytes.
    MemoryBytes,
}

impl ResourceKind {
    /// Display label used in reports.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::TimeMs => "time",
            Self::MemoryBytes => "memory",
        }
    }

    /// Whether a [`CostKind`] carries this resource's unit and may be
    /// compared against its limit.
    fn accepts_cost_kind(self, kind: &CostKind) -> bool {
        match self {
            // Only a millisecond-denominated estimate is comparable to a
            // time limit. Work counts (iterations, abstract steps, ...)
            // have no time unit and must never be compared to ms.
            Self::TimeMs => matches!(kind, CostKind::ElapsedMsEstimate),
            Self::MemoryBytes => {
                matches!(kind, CostKind::BytesPeak | CostKind::BytesAllocated)
            }
        }
    }
}

/// Which evidence family a [`FitEvidence`] item belongs to. The rank is
/// the contradiction-ordering strength: a sound bound outranks an
/// observation, which outranks a model estimate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceBasis {
    /// Explicit estimate model — unproven by construction.
    Estimate = 1,
    /// Measured run observation on a recorded case set.
    Measured = 2,
    /// Sound bound endpoint from static analysis.
    Bound = 3,
}

/// Comparison outcome of one evidence item against the limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceOutcome {
    /// Evidence indicates the resource stays within the limit.
    WithinLimit,
    /// Evidence indicates the resource exceeds the limit.
    ExceedsLimit,
    /// The evidence cannot decide fit either way (e.g. an upper bound
    /// above the limit, a missing endpoint, or no declared limit).
    Inconclusive,
}

/// One retained piece of fit evidence. Both fit-direction and
/// non-fit-direction items are kept so consumers can see coexistence
/// instead of a collapsed verdict.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitEvidence {
    /// Evidence family.
    pub basis: EvidenceBasis,
    /// Comparison outcome against the limit.
    pub outcome: EvidenceOutcome,
    /// Whether the item carries a proof-grade claim. Sound bound
    /// endpoints are `true`; measurements and estimates are `false`
    /// (an observation is not a proof, an estimate is not either).
    pub sound: bool,
    /// Canonical numeric text that was compared, when one exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Machine-readable detail: cost kind and subject for bounds, case
    /// set / profile / environment / hashes for measurements, model name
    /// for estimates.
    pub detail: String,
    /// Case names that exceeded the limit (measured evidence only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exceeded_cases: Vec<String>,
}

/// The declared limit a [`ResourceFit`] was evaluated against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FitLimit {
    /// Limit value in the resource's unit (ms or bytes).
    pub value: u64,
    /// Where the limit came from (e.g. `official`, `override`,
    /// `default`, `spec.limits`, `problem.toml`).
    pub origin: String,
}

/// Per-resource fit classification — the conservative headline verdict.
/// Exceed directions are first-class: the four §8.2 fit categories
/// alone cannot express limit-exceeded or low-fit-likelihood.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FitVerdict {
    /// A sound upper bound is at or below the limit.
    FitsBound,
    /// Every recorded measured case stayed within the limit.
    FitsMeasured,
    /// An explicit estimate model indicates the resource fits.
    EstimatedFits,
    /// A sound lower bound proves the resource exceeds the limit.
    GuaranteedExceeds,
    /// A recorded measured case exceeded the limit.
    MeasuredExceeds,
    /// An explicit estimate model indicates exceed/concern.
    EstimatedConcern,
    /// No usable evidence; unknown is never treated as likely.
    InsufficientEvidence,
}

impl FitVerdict {
    /// Whether the verdict is a positive fit claim (any basis).
    #[must_use]
    pub fn is_fit(self) -> bool {
        matches!(
            self,
            Self::FitsBound | Self::FitsMeasured | Self::EstimatedFits
        )
    }

    /// Whether the verdict records an exceed/concern direction.
    #[must_use]
    pub fn is_exceed(self) -> bool {
        matches!(
            self,
            Self::GuaranteedExceeds | Self::MeasuredExceeds | Self::EstimatedConcern
        )
    }
}

/// The §8.2/I-19 fit category — the policy-facing vocabulary a
/// conditional-submission requirement names. `unknown` is a verdict
/// state, not a requirement: no policy can require "unknown".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FitCategory {
    /// `fits_bound`: sound static bound within the limit.
    FitsBound,
    /// `fits_measured`: measured within the limit on the recorded set.
    FitsMeasured,
    /// `estimated`: explicit estimate model within the limit.
    Estimated,
}

/// Per-resource fit result: headline verdict plus every retained
/// evidence item. This is the contract type the conditional-submission
/// evaluator (#501) consumes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceFit {
    /// Resource axis.
    pub resource: ResourceKind,
    /// Declared limit, when one exists. `None` means no limit was
    /// available — every comparison is then inconclusive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<FitLimit>,
    /// Conservative headline classification.
    pub verdict: FitVerdict,
    /// All retained evidence, fit and non-fit alike.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<FitEvidence>,
}

impl ResourceFit {
    /// The §8.2/I-19 category projection of the verdict. Exceed
    /// verdicts project to the category of their evidence basis'
    /// *opposite* — they are reported through [`Self::verdict`], never
    /// smoothed into a fit category; this projection exists for ledger
    /// display of the fit direction only.
    #[must_use]
    pub fn category(&self) -> Option<FitCategory> {
        match self.verdict {
            FitVerdict::FitsBound => Some(FitCategory::FitsBound),
            FitVerdict::FitsMeasured => Some(FitCategory::FitsMeasured),
            FitVerdict::EstimatedFits | FitVerdict::EstimatedConcern => {
                Some(FitCategory::Estimated)
            }
            _ => None,
        }
    }
}

/// What a conditional-submission policy may require of one resource
/// (§8.2 / §7.1(b); consumed by #501).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FitRequirement {
    /// Satisfied only when the headline verdict attains *any* positive
    /// fit category (bound, measured, or estimate).
    AnyFit,
    /// Satisfied by [`FitCategory::FitsBound`] evidence: a sound upper
    /// bound within the limit, not contradicted by equal-or-stronger
    /// exceed evidence.
    Category(FitCategory),
}

/// Per-resource requirements a policy may set; `None` leaves the
/// resource unconstrained.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FitRequirements {
    /// Time-resource requirement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<FitRequirement>,
    /// Memory-resource requirement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<FitRequirement>,
}

impl FitRequirement {
    /// Whether `fit` satisfies this requirement.
    ///
    /// `AnyFit` consults the headline verdict: it holds only when the
    /// conservative classification is a positive fit — passing measured
    /// cases alone never upgrades the verdict past contradicting
    /// evidence.
    ///
    /// `Category` is evidence-level so coexisting evidence is honored:
    /// it holds when at least one retained within-limit item of the
    /// required basis exists and no exceeds-limit item of
    /// equal-or-stronger [`EvidenceBasis`] rank contradicts it. A sound
    /// bound fit therefore survives a weaker estimate concern, while a
    /// measured exceed blocks a measured-fit requirement and a sound
    /// lower-bound exceed blocks every weaker fit claim.
    #[must_use]
    pub fn satisfied_by(&self, fit: &ResourceFit) -> bool {
        match self {
            Self::AnyFit => fit.verdict.is_fit(),
            Self::Category(category) => {
                let wanted = match category {
                    FitCategory::FitsBound => EvidenceBasis::Bound,
                    FitCategory::FitsMeasured => EvidenceBasis::Measured,
                    FitCategory::Estimated => EvidenceBasis::Estimate,
                };
                fit.evidence
                    .iter()
                    .any(|e| e.outcome == EvidenceOutcome::WithinLimit && e.basis == wanted)
                    && !fit
                        .evidence
                        .iter()
                        .any(|e| e.outcome == EvidenceOutcome::ExceedsLimit && e.basis >= wanted)
            }
        }
    }
}

/// Both resource verdicts for one evaluation point — the top-level
/// contract #501's policy evaluator consumes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitAssessment {
    /// Time-resource verdict.
    pub time: ResourceFit,
    /// Memory-resource verdict.
    pub memory: ResourceFit,
}

impl FitAssessment {
    /// An assessment with no evidence on either axis — the serde
    /// default for reports produced before this contract existed, and
    /// the honest value when nothing was evaluated.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            time: ResourceFit {
                resource: ResourceKind::TimeMs,
                limit: None,
                verdict: FitVerdict::InsufficientEvidence,
                evidence: Vec::new(),
            },
            memory: ResourceFit {
                resource: ResourceKind::MemoryBytes,
                limit: None,
                verdict: FitVerdict::InsufficientEvidence,
                evidence: Vec::new(),
            },
        }
    }

    /// Whether every configured requirement is satisfied. Resources
    /// without a requirement are unconstrained.
    #[must_use]
    pub fn satisfied_by(&self, requirements: &FitRequirements) -> bool {
        requirements
            .time
            .as_ref()
            .is_none_or(|req| req.satisfied_by(&self.time))
            && requirements
                .memory
                .as_ref()
                .is_none_or(|req| req.satisfied_by(&self.memory))
    }
}

/// A measured run observation for one resource: the recorded case set,
/// the maximum observed value, and the cases that exceeded the limit.
/// Provenance fields are carried verbatim into the evidence detail —
/// measured fit never generalizes beyond the recorded set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeasuredObservation {
    /// Source-content hash the run measured, when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hash: Option<String>,
    /// Description of the case set that was run (kinds and count).
    pub case_set: String,
    /// Runner/profile identity the measurement was taken under.
    pub profile: String,
    /// Environment label (OS/arch and judge snapshot); serialized as
    /// `environment` — the catalog abbreviation is `env`.
    #[serde(rename = "environment")]
    pub env: String,
    /// Number of cases that produced a measurement.
    pub cases_run: usize,
    /// Maximum observed value in the resource's unit.
    pub max_value: u64,
    /// Names of cases whose verdict already classified a limit
    /// failure (TLE/MLE) for this resource.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exceeded_cases: Vec<String>,
}

/// Evaluates fit for one resource.
///
/// `bounds` is the static-analysis result set; only entries whose
/// [`CostKind`] unit matches `resource` are considered. `measured` is an
/// optional recorded run observation. `limit` is the declared limit with
/// its origin; `None` leaves every comparison inconclusive.
#[must_use]
pub fn assess_resource(
    resource: ResourceKind,
    bounds: &[BoundResult],
    measured: Option<&MeasuredObservation>,
    limit: Option<FitLimit>,
) -> ResourceFit {
    let mut evidence = Vec::new();
    for bound in bounds {
        if !resource.accepts_cost_kind(&bound.cost_kind) {
            continue;
        }
        evidence.push(bound_evidence(bound, limit.as_ref()));
    }
    if let Some(measured) = measured {
        evidence.push(measured_evidence(resource, measured, limit.as_ref()));
    }
    let verdict = headline_verdict(&evidence);
    ResourceFit {
        resource,
        limit,
        verdict,
        evidence,
    }
}

/// Evaluates both resources against static bounds and declared limits
/// (no measured run). Used by the analyze path, where only the bound
/// side of the evidence exists.
#[must_use]
pub fn assess_bounds(
    bounds: &[BoundResult],
    time_limit_ms: Option<u64>,
    memory_limit_bytes: Option<u64>,
) -> FitAssessment {
    FitAssessment {
        time: assess_resource(
            ResourceKind::TimeMs,
            bounds,
            None,
            time_limit_ms.map(|value| FitLimit {
                value,
                origin: "spec.limits".to_owned(),
            }),
        ),
        memory: assess_resource(
            ResourceKind::MemoryBytes,
            bounds,
            None,
            memory_limit_bytes.map(|value| FitLimit {
                value,
                origin: "spec.limits".to_owned(),
            }),
        ),
    }
}

/// Evaluates both resources with measured observations but no static
/// bounds (the test path, where analysis results are not at hand).
/// Callers may also pass bounds via [`assess_resource`] directly when a
/// persisted analysis report is available.
#[must_use]
pub fn assess_measured(
    time: Option<(&MeasuredObservation, Option<u64>)>,
    memory: Option<(&MeasuredObservation, Option<u64>)>,
) -> FitAssessment {
    let observation = |slot: Option<(&MeasuredObservation, Option<u64>)>,
                       resource: ResourceKind| match slot {
        Some((measured, limit)) => assess_resource(
            resource,
            &[],
            Some(measured),
            limit.map(|value| FitLimit {
                value,
                origin: "effective limits".to_owned(),
            }),
        ),
        None => assess_resource(resource, &[], None, None),
    };
    FitAssessment {
        time: observation(time, ResourceKind::TimeMs),
        memory: observation(memory, ResourceKind::MemoryBytes),
    }
}

/// Converts one [`BoundResult`] into fit evidence for its resource.
///
/// Sound derivations compare their lower endpoint first (a proven
/// exceed outranks everything else the same bound could say), then the
/// upper endpoint. `Estimate`/`Empirical` derivations compare only their
/// `estimate` payload and are never sound. `Unknown` yields an
/// inconclusive record with no numeric claim.
fn bound_evidence(bound: &BoundResult, limit: Option<&FitLimit>) -> FitEvidence {
    let detail = format!(
        "{} bound on `{}` ({})",
        cost_kind_label(&bound.cost_kind),
        bound.subject.scope,
        derivation_label(bound.derivation)
    );
    match bound.derivation {
        Derivation::Estimate | Derivation::Empirical => {
            let endpoint = bound.value.estimate.as_ref();
            FitEvidence {
                basis: EvidenceBasis::Estimate,
                outcome: endpoint
                    .and_then(|v| compare_endpoint(v, limit))
                    .map_or(EvidenceOutcome::Inconclusive, outcome_of_ordering),
                sound: false,
                value: endpoint.map(|v| v.as_str().to_owned()),
                detail: format!("{detail}; estimate model, not a proof"),
                exceeded_cases: Vec::new(),
            }
        }
        Derivation::Unknown => FitEvidence {
            basis: EvidenceBasis::Bound,
            outcome: EvidenceOutcome::Inconclusive,
            sound: true,
            value: None,
            detail: format!("{detail}; no numeric claim"),
            exceeded_cases: Vec::new(),
        },
        _ => {
            // Sound derivations: a proven lower endpoint above the limit
            // is a guaranteed exceed; otherwise a proven upper endpoint
            // at or below the limit is a fit. Direction matters: lower
            // `Greater` is an exceed, while upper `Greater` is merely
            // inconclusive — an upper bound above the limit never
            // asserts actual exceedance.
            let lower = bound.sound_lower_bound();
            let upper = bound.sound_upper_bound();
            let (outcome, value) = if let Some(lower) = lower {
                match compare_endpoint(lower, limit) {
                    Some(Ordering::Greater) => (
                        EvidenceOutcome::ExceedsLimit,
                        Some(lower.as_str().to_owned()),
                    ),
                    _ => upper_outcome(upper, limit),
                }
            } else {
                upper_outcome(upper, limit)
            };
            FitEvidence {
                basis: EvidenceBasis::Bound,
                outcome,
                sound: true,
                value,
                detail,
                exceeded_cases: Vec::new(),
            }
        }
    }
}

/// Converts a measured observation into fit evidence. The recorded
/// maximum above the limit — or any case already classified as a limit
/// failure — is a measured exceed; otherwise the recorded set fits.
/// With no declared limit the observation is inconclusive.
fn measured_evidence(
    resource: ResourceKind,
    measured: &MeasuredObservation,
    limit: Option<&FitLimit>,
) -> FitEvidence {
    let mut detail = format!(
        "{} cases on `{}`; max {} (profile {}, env {})",
        measured.cases_run, measured.case_set, measured.max_value, measured.profile, measured.env
    );
    if let Some(hash) = &measured.source_hash {
        let _ = write!(detail, "; source {hash}");
    }
    let _ = write!(detail, "; {} resource", resource.label());
    let outcome = match limit {
        Some(limit) if !measured.exceeded_cases.is_empty() || measured.max_value > limit.value => {
            EvidenceOutcome::ExceedsLimit
        }
        Some(_) => EvidenceOutcome::WithinLimit,
        None => EvidenceOutcome::Inconclusive,
    };
    FitEvidence {
        basis: EvidenceBasis::Measured,
        outcome,
        sound: false,
        value: Some(measured.max_value.to_string()),
        detail,
        exceeded_cases: measured.exceeded_cases.clone(),
    }
}

/// The conservative headline verdict: any exceed evidence outranks all
/// fit evidence; within a direction the strongest basis wins
/// (bound > measured > estimate).
fn headline_verdict(evidence: &[FitEvidence]) -> FitVerdict {
    let strongest = |outcome: EvidenceOutcome| {
        evidence
            .iter()
            .filter(|e| e.outcome == outcome)
            .map(|e| e.basis)
            .max()
    };
    if let Some(basis) = strongest(EvidenceOutcome::ExceedsLimit) {
        return match basis {
            EvidenceBasis::Bound => FitVerdict::GuaranteedExceeds,
            EvidenceBasis::Measured => FitVerdict::MeasuredExceeds,
            EvidenceBasis::Estimate => FitVerdict::EstimatedConcern,
        };
    }
    match strongest(EvidenceOutcome::WithinLimit) {
        Some(EvidenceBasis::Bound) => FitVerdict::FitsBound,
        Some(EvidenceBasis::Measured) => FitVerdict::FitsMeasured,
        Some(EvidenceBasis::Estimate) => FitVerdict::EstimatedFits,
        _ => FitVerdict::InsufficientEvidence,
    }
}

/// Outcome of a *sound upper* endpoint against the limit: at or below
/// is a fit, above is inconclusive (never an asserted exceed).
fn upper_outcome(
    upper: Option<&NumericValue>,
    limit: Option<&FitLimit>,
) -> (EvidenceOutcome, Option<String>) {
    match upper {
        Some(upper) => {
            let outcome = match compare_endpoint(upper, limit) {
                Some(Ordering::Less | Ordering::Equal) => EvidenceOutcome::WithinLimit,
                _ => EvidenceOutcome::Inconclusive,
            };
            (outcome, Some(upper.as_str().to_owned()))
        }
        None => (EvidenceOutcome::Inconclusive, None),
    }
}

/// Maps a comparison ordering to an outcome for point estimates, where
/// `Greater` is a model-indicated exceed/concern.
fn outcome_of_ordering(ordering: Ordering) -> EvidenceOutcome {
    match ordering {
        Ordering::Greater => EvidenceOutcome::ExceedsLimit,
        Ordering::Less | Ordering::Equal => EvidenceOutcome::WithinLimit,
    }
}

fn cost_kind_label(kind: &CostKind) -> String {
    match kind {
        CostKind::IterationCount => "iteration_count",
        CostKind::ComparisonCount => "comparison_count",
        CostKind::AbstractSteps => "abstract_steps",
        CostKind::CallCount => "call_count",
        CostKind::BytesPeak => "bytes_peak",
        CostKind::BytesAllocated => "bytes_allocated",
        CostKind::ElapsedMsEstimate => "elapsed_ms_estimate",
        CostKind::Custom(name) => return format!("custom:{name}"),
    }
    .to_owned()
}

fn derivation_label(derivation: Derivation) -> &'static str {
    match derivation {
        Derivation::Exact => "exact",
        Derivation::UpperBound => "upper_bound",
        Derivation::LowerBound => "lower_bound",
        Derivation::Interval => "interval",
        Derivation::Estimate => "estimate",
        Derivation::Empirical => "empirical",
        Derivation::Unknown => "unknown",
    }
}

/// Compares a bound endpoint against the limit, returning `None` when
/// the comparison cannot be decided exactly (non-canonical or
/// non-integer endpoints stay inconclusive rather than approximated).
fn compare_endpoint(value: &NumericValue, limit: Option<&FitLimit>) -> Option<Ordering> {
    let limit = limit?;
    match value {
        NumericValue::Integer(int) => Some(compare_integer(int.as_str(), limit.value)),
        NumericValue::Decimal(dec) => compare_decimal(dec.as_str(), limit.value),
    }
}

/// Exact comparison of a canonical integer literal against a `u64`
/// limit. Literals beyond `i128` resolve by sign: a positive one
/// certainly exceeds any `u64` limit, a negative one certainly does not.
fn compare_integer(text: &str, limit: u64) -> Ordering {
    match text.parse::<i128>() {
        Ok(value) => value.cmp(&i128::from(limit)),
        Err(_) => {
            if text.starts_with('-') {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
    }
}

/// Exact comparison of a canonical decimal literal (`d[.ddd]e±x`)
/// against a `u64` limit via cross-multiplication; returns `None` when
/// intermediate powers overflow — inconclusive beats approximate.
fn compare_decimal(text: &str, limit: u64) -> Option<Ordering> {
    let (mantissa, exp) = decimal_parts(text)?;
    if mantissa < 0 {
        // A negative value never exceeds a non-negative limit.
        return Some(Ordering::Less);
    }
    if mantissa == 0 {
        return Some(if limit == 0 {
            Ordering::Equal
        } else {
            Ordering::Less
        });
    }
    // value = mantissa * 10^exp.
    if exp >= 0 {
        let scale = 10i128.checked_pow(u32::try_from(exp).ok()?)?;
        let scaled = mantissa.checked_mul(scale)?;
        return Some(scaled.cmp(&i128::from(limit)));
    }
    // value = mantissa / 10^-exp; compare mantissa vs limit * 10^-exp.
    let scale = 10i128.checked_pow(u32::try_from(-exp).ok()?)?;
    let rhs = i128::from(limit).checked_mul(scale)?;
    Some(mantissa.cmp(&rhs))
}

/// Splits canonical decimal text into `(mantissa, base-10 exponent)` so
/// that `value = mantissa * 10^exp`. Returns `None` on any deviation
/// from the canonical shape.
fn decimal_parts(text: &str) -> Option<(i128, i32)> {
    let (mantissa_text, exp_text) = match text.split_once('e') {
        Some((m, e)) => (m, e),
        None => (text, "0"),
    };
    let exp: i32 = exp_text.parse().ok()?;
    let negative = mantissa_text.starts_with('-');
    let unsigned = mantissa_text.strip_prefix('-').unwrap_or(mantissa_text);
    let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if int_part.is_empty()
        || !int_part.bytes().all(|b| b.is_ascii_digit())
        || (!frac_part.is_empty() && !frac_part.bytes().all(|b| b.is_ascii_digit()))
        || (frac_part.is_empty() && unsigned.contains('.'))
    {
        return None;
    }
    let digits: String = int_part
        .chars()
        .chain(frac_part.chars())
        .collect::<String>()
        .trim_start_matches('0')
        .to_owned();
    let mantissa: i128 = if digits.is_empty() {
        0
    } else {
        let parsed: i128 = digits.parse().ok()?;
        if negative {
            parsed.checked_neg()?
        } else {
            parsed
        }
    };
    let frac_len = i32::try_from(frac_part.len()).ok()?;
    Some((mantissa, exp.checked_sub(frac_len)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limit(value: u64) -> FitLimit {
        FitLimit {
            value,
            origin: "test".to_owned(),
        }
    }

    fn bound(
        cost_kind: CostKind,
        derivation: Derivation,
        lower: Option<&str>,
        upper: Option<&str>,
        estimate: Option<&str>,
    ) -> BoundResult {
        use ac_analysis::{
            BoundSubject, BoundValue, Coverage, OptimizationStatus, Provenance, Termination,
            ValidationLevel, VersionedRef,
        };
        let num = |s: &str| {
            NumericValue::Integer(ac_analysis::IntegerText::new(s).expect("canonical int"))
        };
        BoundResult {
            schema_version: ac_analysis::BOUND_RESULT_SCHEMA_VERSION.to_owned(),
            subject: BoundSubject {
                scope: "function main".to_owned(),
                span: None,
                problem: None,
            },
            cost_kind,
            value: BoundValue {
                lower: lower.map(num),
                upper: upper.map(num),
                estimate: estimate.map(num),
                ..BoundValue::default()
            },
            derivation,
            domain: ac_analysis::CostDomain::WorstCase,
            probability_model: None,
            termination: Termination::ProvenTerminating,
            coverage: Coverage::Complete,
            validation: ValidationLevel::Unverified,
            optimization: OptimizationStatus::NotApplicable,
            provenance: Provenance {
                rule: VersionedRef {
                    id: "test".to_owned(),
                    version: "0".to_owned(),
                    digest: None,
                },
                library_model: None,
                problem: None,
                program: None,
                env: None,
            },
            assumptions: Vec::new(),
            evidence: Vec::new(),
            unresolved: Vec::new(),
        }
    }

    #[test]
    fn sound_upper_within_limit_is_fits_bound() {
        let bounds = [bound(
            CostKind::ElapsedMsEstimate,
            Derivation::UpperBound,
            None,
            Some("1500"),
            None,
        )];
        // elapsed_ms_estimate is an estimate axis product: an UpperBound
        // derivation on it is still sound evidence for the bound path.
        let fit = assess_resource(ResourceKind::TimeMs, &bounds, None, Some(limit(2000)));
        assert_eq!(fit.verdict, FitVerdict::FitsBound);
        assert_eq!(fit.category(), Some(FitCategory::FitsBound));
    }

    #[test]
    fn upper_bound_above_limit_is_never_asserted_as_exceed() {
        let bounds = [bound(
            CostKind::ElapsedMsEstimate,
            Derivation::UpperBound,
            None,
            Some("9000"),
            None,
        )];
        let fit = assess_resource(ResourceKind::TimeMs, &bounds, None, Some(limit(2000)));
        assert_eq!(fit.verdict, FitVerdict::InsufficientEvidence);
        assert_eq!(fit.evidence[0].outcome, EvidenceOutcome::Inconclusive);
    }

    #[test]
    fn sound_lower_above_limit_is_guaranteed_exceed() {
        let bounds = [bound(
            CostKind::BytesPeak,
            Derivation::LowerBound,
            Some("3000000"),
            None,
            None,
        )];
        let fit = assess_resource(
            ResourceKind::MemoryBytes,
            &bounds,
            None,
            Some(limit(1_048_576)),
        );
        assert_eq!(fit.verdict, FitVerdict::GuaranteedExceeds);
        assert!(fit.verdict.is_exceed());
        assert_eq!(fit.category(), None);
    }

    #[test]
    fn measured_exceed_and_fit_are_distinguished() {
        let exceed = MeasuredObservation {
            source_hash: Some("abc".to_owned()),
            case_set: "3 cases (sample)".to_owned(),
            profile: "rust".to_owned(),
            env: "macos-aarch64".to_owned(),
            cases_run: 3,
            max_value: 2100,
            exceeded_cases: vec!["sample_2".to_owned()],
        };
        let fit = assess_resource(ResourceKind::TimeMs, &[], Some(&exceed), Some(limit(2000)));
        assert_eq!(fit.verdict, FitVerdict::MeasuredExceeds);
        assert_eq!(fit.evidence[0].exceeded_cases, vec!["sample_2"]);

        let within = MeasuredObservation {
            max_value: 900,
            exceeded_cases: Vec::new(),
            ..exceed.clone()
        };
        let fit = assess_resource(ResourceKind::TimeMs, &[], Some(&within), Some(limit(2000)));
        assert_eq!(fit.verdict, FitVerdict::FitsMeasured);
        // Measured fit never claims beyond the recorded set: the
        // evidence detail carries case set/profile/environment.
        assert!(fit.evidence[0].detail.contains("sample"));
        assert!(!fit.evidence[0].sound);
    }

    #[test]
    fn estimate_concern_is_not_a_proof() {
        let bounds = [bound(
            CostKind::ElapsedMsEstimate,
            Derivation::Estimate,
            None,
            None,
            Some("5000"),
        )];
        let fit = assess_resource(ResourceKind::TimeMs, &bounds, None, Some(limit(2000)));
        assert_eq!(fit.verdict, FitVerdict::EstimatedConcern);
        assert_eq!(fit.category(), Some(FitCategory::Estimated));
        assert!(!fit.evidence[0].sound);
    }

    #[test]
    fn cross_unit_bounds_are_never_compared() {
        // A bytes bound must not feed the time verdict and vice versa.
        let bounds = [
            bound(
                CostKind::BytesPeak,
                Derivation::LowerBound,
                Some("999999999"),
                None,
                None,
            ),
            bound(
                CostKind::AbstractSteps,
                Derivation::UpperBound,
                None,
                Some("10"),
                None,
            ),
        ];
        let time = assess_resource(ResourceKind::TimeMs, &bounds, None, Some(limit(2000)));
        assert_eq!(time.verdict, FitVerdict::InsufficientEvidence);
        assert_eq!(time.evidence.len(), 0);
        let memory = assess_resource(ResourceKind::MemoryBytes, &bounds, None, Some(limit(1024)));
        assert_eq!(memory.verdict, FitVerdict::GuaranteedExceeds);
        assert_eq!(memory.evidence.len(), 1);
    }

    #[test]
    fn coexisting_evidence_is_kept_and_ranked() {
        let bounds = [
            bound(
                CostKind::ElapsedMsEstimate,
                Derivation::UpperBound,
                None,
                Some("1500"),
                None,
            ),
            bound(
                CostKind::ElapsedMsEstimate,
                Derivation::Estimate,
                None,
                None,
                Some("5000"),
            ),
        ];
        let fit = assess_resource(ResourceKind::TimeMs, &bounds, None, Some(limit(2000)));
        // Headline is the conservative exceed direction...
        assert_eq!(fit.verdict, FitVerdict::EstimatedConcern);
        // ...but the sound bound-fit evidence is retained, not dropped.
        assert_eq!(fit.evidence.len(), 2);
        assert!(
            fit.evidence
                .iter()
                .any(|e| e.outcome == EvidenceOutcome::WithinLimit && e.sound)
        );
        // A bound-category requirement is satisfied: the estimate
        // concern (rank 1) cannot contradict a sound bound (rank 3).
        assert!(FitRequirement::Category(FitCategory::FitsBound).satisfied_by(&fit));
        // AnyFit consults the headline verdict and stays unsatisfied.
        assert!(!FitRequirement::AnyFit.satisfied_by(&fit));
    }

    #[test]
    fn measured_exceed_blocks_measured_requirement() {
        let measured = MeasuredObservation {
            source_hash: None,
            case_set: "2 cases".to_owned(),
            profile: "p".to_owned(),
            env: "e".to_owned(),
            cases_run: 2,
            max_value: 5000,
            exceeded_cases: vec!["big".to_owned()],
        };
        let fit = assess_resource(
            ResourceKind::MemoryBytes,
            &[],
            Some(&measured),
            Some(limit(1024)),
        );
        assert!(!FitRequirement::Category(FitCategory::FitsMeasured).satisfied_by(&fit));
        assert!(!FitRequirement::AnyFit.satisfied_by(&fit));
    }

    #[test]
    fn no_limit_and_no_evidence_is_insufficient() {
        let fit = assess_resource(ResourceKind::TimeMs, &[], None, None);
        assert_eq!(fit.verdict, FitVerdict::InsufficientEvidence);
        assert_eq!(fit.limit, None);
        assert!(!FitRequirement::AnyFit.satisfied_by(&fit));
    }

    #[test]
    fn assessment_satisfies_configured_requirements() {
        let measured = MeasuredObservation {
            source_hash: None,
            case_set: "4 cases".to_owned(),
            profile: "p".to_owned(),
            env: "e".to_owned(),
            cases_run: 4,
            max_value: 100,
            exceeded_cases: Vec::new(),
        };
        let assessment =
            assess_measured(Some((&measured, Some(2000))), Some((&measured, Some(4096))));
        let reqs = FitRequirements {
            time: Some(FitRequirement::Category(FitCategory::FitsMeasured)),
            memory: Some(FitRequirement::AnyFit),
        };
        assert!(assessment.satisfied_by(&reqs));
        let strict = FitRequirements {
            time: Some(FitRequirement::Category(FitCategory::FitsBound)),
            memory: None,
        };
        assert!(!assessment.satisfied_by(&strict));
    }

    #[test]
    fn integer_and_decimal_endpoint_comparison() {
        let int = |s: &str| NumericValue::Integer(ac_analysis::IntegerText::new(s).expect("int"));
        assert_eq!(
            compare_endpoint(&int("2000"), Some(&limit(2000))),
            Some(Ordering::Equal)
        );
        assert_eq!(
            compare_endpoint(&int("2001"), Some(&limit(2000))),
            Some(Ordering::Greater)
        );
        // Beyond-i128 positive literal still resolves as greater.
        let huge = NumericValue::Integer(
            ac_analysis::IntegerText::new("99999999999999999999999999999999999999999")
                .expect("int"),
        );
        assert_eq!(
            compare_endpoint(&huge, Some(&limit(2000))),
            Some(Ordering::Greater)
        );
        // Decimal endpoints compare exactly.
        let dec = NumericValue::Decimal(ac_analysis::DecimalText::new("1.5e3").expect("dec"));
        assert_eq!(
            compare_endpoint(&dec, Some(&limit(2000))),
            Some(Ordering::Less)
        );
        let dec_over = NumericValue::Decimal(ac_analysis::DecimalText::new("2.5e3").expect("dec"));
        assert_eq!(
            compare_endpoint(&dec_over, Some(&limit(2000))),
            Some(Ordering::Greater)
        );
    }
}
