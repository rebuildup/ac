//! Orthogonal guarantee axes of a bound result (design doc §2.2).
//!
//! Each enum here is one axis of [`crate::BoundResult`]. They are deliberately
//! separate types — never combined into a single classification enum — so that
//! e.g. a probabilistic expected-cost result can still carry conditional
//! assumptions, bounded termination, and partial coverage independently
//! (issue #138 design correction).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// What resource quantity the bound measures (design doc §2.2 `cost_kind`,
/// §7.1).
///
/// Units are part of the kind: counts, bytes, and time estimates are never
/// added together without an explicit conversion model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostKind {
    /// Number of loop/iteration executions.
    IterationCount,
    /// Number of element comparisons.
    ComparisonCount,
    /// Abstract operation steps of a declared cost model.
    AbstractSteps,
    /// Function call invocations.
    CallCount,
    /// Peak simultaneously live bytes.
    BytesPeak,
    /// Cumulative allocated bytes.
    BytesAllocated,
    /// Estimated elapsed milliseconds. Always an estimate axis product —
    /// never a deterministic bound.
    ElapsedMsEstimate,
    /// Escape hatch for cost kinds added by later work units. Producers must
    /// document the unit in the result's evidence.
    Custom(String),
}

/// Guarantee kind axis (design doc §2.2 `derivation`).
///
/// This is the soundness axis of the result. [`Derivation::Empirical`] and
/// [`Derivation::Estimate`] are unproven by construction: their numeric payload
/// lives in [`crate::BoundValue::estimate`] and they can never be read back as
/// a sound bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Derivation {
    /// The defined cost equals the reported value exactly.
    Exact,
    /// Universally quantified upper bound over the declared domain.
    UpperBound,
    /// Universally quantified lower bound over the declared domain.
    LowerBound,
    /// Both bounds are reported; the true cost lies inside the interval.
    Interval,
    /// Model-based estimate (e.g. elapsed-time calibration). Not a proof.
    Estimate,
    /// Empirical numeric margin, such as the f64 + outward-epsilon rounding
    /// used by the E3 maximization spike. Unproven: never reportable as a
    /// sound upper bound.
    Empirical,
    /// No bound could be derived.
    Unknown,
}

impl Derivation {
    /// Whether the derivation supports any sound (proven or contract-pinned)
    /// numeric claim at all.
    #[must_use]
    pub fn is_sound(self) -> bool {
        matches!(
            self,
            Self::Exact | Self::UpperBound | Self::LowerBound | Self::Interval
        )
    }

    /// Whether the derivation can carry a sound upper endpoint.
    #[must_use]
    pub fn supports_upper(self) -> bool {
        matches!(self, Self::Exact | Self::UpperBound | Self::Interval)
    }

    /// Whether the derivation can carry a sound lower endpoint.
    #[must_use]
    pub fn supports_lower(self) -> bool {
        matches!(self, Self::Exact | Self::LowerBound | Self::Interval)
    }
}

/// Probabilistic domain axis (design doc §2.2 `domain`).
///
/// Independent of [`Derivation`]: an `Expected` result is still a sound bound
/// *within its recorded probability model* — the model itself is carried
/// separately in [`ProbabilityModel`]. Expected cost is never mixed into a
/// deterministic worst-case claim (§2.2, §7.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostDomain {
    /// Maximum over all inputs (and execution conditions) in the domain.
    WorstCase,
    /// Expectation under an explicit probability model.
    Expected,
    /// Bound over an operation sequence (e.g. amortized `Vec::push`).
    Amortized,
    /// Escape hatch for domains added by later work units.
    Custom(String),
}

/// The probability model an `Expected`-domain result is computed under
/// (design doc §2.2 `domain`, §7.4).
///
/// Recorded independently of the domain axis so the model — hasher, key type,
/// randomness source, input distribution — stays machine-readable and
/// versioned. Expected and worst-case costs must never share one result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbabilityModel {
    /// Stable model identifier, e.g. `"hashmap-expected-cost"`.
    pub id: String,
    /// Model revision; bump when the cost contract changes.
    pub version: String,
    /// Model parameters (hasher, key type, hash/comparison cost assumptions,
    /// randomness model, input distribution, ...). Keys are model-defined.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, String>,
}

/// Termination axis (design doc §2.2 `termination`, §7.3).
///
/// Normal-completion cost and whole-program termination are separate claims:
/// a `MayDiverge` program can still carry a sound bound over executions that
/// do terminate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Termination {
    /// Termination proven for the declared domain.
    ProvenTerminating,
    /// Termination holds only under recorded assumptions.
    Conditional,
    /// The program may diverge; bounds cover normal completions only.
    MayDiverge,
    /// Termination could not be established either way.
    Unknown,
}

/// Coverage axis (design doc §2.2 `coverage`, §12.3).
///
/// Whether the result covers the whole analyzed subject or only named
/// scopes. Unanalyzed parts must be listed explicitly — a partial result is
/// never presented as a whole-program bound.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Coverage {
    /// The result covers the entire declared subject.
    Complete,
    /// The result covers `covered` scopes only; `uncovered` scopes are
    /// explicitly unanalyzed.
    Partial {
        /// Scopes the bound applies to.
        covered: Vec<CoverageScope>,
        /// Scopes known to be excluded from the bound.
        uncovered: Vec<CoverageScope>,
    },
}

/// A named scope inside a [`Coverage::Partial`] result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageScope {
    /// Stable scope identifier (e.g. a function or loop-region id).
    pub id: String,
    /// Optional source location of the scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<crate::result::SourceSpan>,
    /// Optional human-readable note (not a substitute for `id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Validation axis (design doc §2.2 `validation`, §2.3).
///
/// Records which checks actually ran. `CheckedRules` means the inference
/// rules were validated — it is not a claim that the whole system is formally
/// verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationLevel {
    /// Inference-rule applications were checked by the rule validator.
    CheckedRules,
    /// A solver validated the numeric/constraint fragment.
    SolverValidated,
    /// The result rests on a trusted (pinned, reviewed) model.
    TrustedModel,
    /// No validation beyond production was performed.
    Unverified,
    /// The subject is outside the supported fragment.
    Unsupported,
}

/// Optimization axis (design doc §2.2 `optimization`, §8.1).
///
/// Describes what the maximizer established about the objective — distinct
/// from [`Derivation`], which describes the soundness of the bound itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptimizationStatus {
    /// The objective maximum over the declared domain is exact.
    ExactObjectiveMax,
    /// A safe upper bound on the objective; gap may remain.
    SafeUpperBound,
    /// A feasible lower bound from a witness assignment.
    FeasibleLowerBound,
    /// The optimization budget was exhausted; the reported bound is the best
    /// safe value found (e.g. live-node maximum in interval B&B).
    Timeout,
    /// Optimization status could not be determined.
    Unknown,
    /// The result is not an optimization product (e.g. direct inference).
    NotApplicable,
}
