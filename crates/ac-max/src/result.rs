//! Result mapping: engine outcomes -> [`ac_analysis::BoundResult`].
//!
//! Guarantee-kind discipline (ADR-0010 D-2, issue #140):
//!
//! - Exact-integer paths produce [`Derivation::Exact`],
//!   [`Derivation::UpperBound`], [`Derivation::LowerBound`], or
//!   [`Derivation::Interval`] — sound claims.
//! - Anything computed through f64 interval arithmetic or outward
//!   1e-9 margins is [`Derivation::Empirical`]: the numeric payload goes
//!   to `value.estimate` and can never pose as a sound bound.
//! - Unbounded/unsupported/empty outcomes are [`Derivation::Unknown`]
//!   with the reason recorded in `unresolved`/`evidence`.
//!
//! Lower bounds are only reported when every constraint was interpreted
//! ([`MaxProblem::unresolved`] empty) — a witness verified against a
//! relaxed constraint set is not a feasible witness of the true problem.

use std::collections::BTreeMap;

use ac_analysis::axes::{
    CostDomain, CostKind, Coverage, Derivation, OptimizationStatus, Termination, ValidationLevel,
};
use ac_analysis::quantity::NumericValue;
use ac_analysis::result::{
    BOUND_RESULT_SCHEMA_VERSION, BoundResult, BoundSubject, BoundValue, Evidence, EvidenceKind,
    Provenance, SymbolicBound, UnresolvedItem, UnresolvedKind, VersionedRef,
};

use crate::layer1;
use crate::problem::MaxProblem;

/// A numeric bound endpoint: exact integer or margined f64.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bound {
    /// Exact integer bound (sound).
    Int(i128),
    /// f64 bound with the outward margin already applied
    /// (empirical, never sound).
    Real(f64),
}

impl Bound {
    /// Ordering key for "tightest bound" selection.
    fn key(self) -> f64 {
        match self {
            Self::Int(v) => v as f64,
            Self::Real(v) => v,
        }
    }

    fn to_numeric(self) -> Option<NumericValue> {
        match self {
            Self::Int(v) => Some(NumericValue::from_i128(v)),
            Self::Real(v) => NumericValue::from_f64(v),
        }
    }
}

/// Terminal status shared by all layers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayerStatus {
    /// Bounds computed (possibly with fallbacks).
    Solved,
    /// Feasible domain is empty.
    Empty,
    /// Input outside the supported fragment.
    Unsupported(String),
    /// Node budget exhausted; returned bound is still safe.
    Timeout,
}

/// What one engine layer produced.
#[derive(Debug)]
pub struct LayerOutcome {
    /// Certified upper bound.
    pub upper: Option<Bound>,
    /// Feasible lower bound from a verified witness.
    pub lower: Option<Bound>,
    /// Witness assignment behind `lower`.
    pub witness: Option<BTreeMap<String, String>>,
    /// Whether the whole outcome is exact-integer.
    pub exact: bool,
    /// Terminal status.
    pub status: LayerStatus,
    /// Method label for evidence.
    pub method: &'static str,
    /// Detail note (fallback, budget, ...).
    pub detail: String,
}

/// The public result of [`maximize`].
#[derive(Debug)]
pub struct MaxOutcome {
    /// The canonical contract result.
    pub result: BoundResult,
    /// Best upper bound found (internal view; `result` is authoritative).
    pub upper: Option<Bound>,
    /// Best verified lower bound found.
    pub lower: Option<Bound>,
    /// Whether the reported bounds are exact integers.
    pub exact: bool,
    /// Feasible witness behind `lower`.
    pub witness: Option<BTreeMap<String, String>>,
    /// Which layer produced the reported bound.
    pub method: String,
    /// Detail notes (fallbacks, budgets, dropped constraints).
    pub detail: String,
}

/// Maximize `problem.objective` over the interpreted constraint domain.
///
/// Always returns a [`MaxOutcome`]; failures are [`Derivation::Unknown`]
/// results, never panics or silent relaxations.
#[allow(clippy::too_many_lines)]
pub fn maximize(problem: &MaxProblem) -> MaxOutcome {
    let mut evidence: Vec<Evidence> = Vec::new();
    let mut unresolved: Vec<UnresolvedItem> = problem
        .unresolved
        .iter()
        .map(|d| UnresolvedItem {
            kind: UnresolvedKind::Constraint,
            description: d.clone(),
        })
        .collect();

    // Objective discipline: scalar terms must not read item variables and
    // item bodies must be univariate in their sum() key.
    let item_keys: Vec<&str> = problem
        .objective
        .item_terms
        .keys()
        .map(String::as_str)
        .collect();
    if let Err(why) = problem.objective.validate(&item_keys) {
        return unknown_outcome(problem, &format!("invalid objective: {why}"), evidence);
    }

    // Item objectives require a sum group; otherwise they are unbounded.
    if !problem.objective.item_terms.is_empty() && problem.items.is_none() {
        return unknown_outcome(
            problem,
            "item objective has no supported sum group",
            evidence,
        );
    }

    // Run applicable layers.
    let mut outcomes: Vec<LayerOutcome> = Vec::new();
    if problem.objective.item_terms.is_empty() {
        outcomes.push(crate::layer3::maximize_layer3(problem));
        if let Some(o) = crate::layer2::maximize_layer2(problem) {
            outcomes.push(o);
        }
        // Trivial per-term bound: always safe, cheap insurance.
        if let Some(t) = trivial_upper(problem) {
            outcomes.push(t);
        }
    } else {
        outcomes.push(layer1::maximize_layer1(problem));
    }

    for o in &outcomes {
        evidence.push(Evidence {
            kind: EvidenceKind::RuleApplication,
            summary: format!(
                "{}: status={:?} upper={:?} lower={:?}{}",
                o.method,
                o.status,
                o.upper.map(Bound::key),
                o.lower.map(Bound::key),
                if o.detail.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", o.detail)
                }
            ),
            span: None,
        });
    }

    // Select the tightest upper bound.
    let mut best_upper: Option<(Bound, &LayerOutcome)> = None;
    let mut saw_empty = true;
    let mut saw_unsupported: Option<String> = None;
    for o in &outcomes {
        match (&o.upper, &o.status) {
            (Some(u), _) => {
                saw_empty = false;
                if best_upper.is_none_or(|(bu, _)| u.key() < bu.key()) {
                    best_upper = Some((*u, o));
                }
            }
            (None, LayerStatus::Empty) => {}
            (None, LayerStatus::Unsupported(why)) => {
                saw_empty = false;
                saw_unsupported.get_or_insert_with(|| why.clone());
            }
            (None, LayerStatus::Timeout | LayerStatus::Solved) => saw_empty = false,
        }
    }

    // Best verified lower bound (suppressed under relaxed constraints).
    let mut best_lower: Option<(Bound, &LayerOutcome)> = None;
    if problem.has_unverified_constraints() {
        unresolved.push(UnresolvedItem {
            kind: UnresolvedKind::Constraint,
            description: "lower bounds suppressed: uninterpreted constraints remain".to_owned(),
        });
    } else {
        for o in &outcomes {
            if let (Some(l), Some(w)) = (&o.lower, &o.witness) {
                if best_lower.is_none_or(|(bl, _)| l.key() > bl.key()) {
                    best_lower = Some((*l, o));
                }
                let _ = w;
            }
        }
    }

    let Some((upper, upper_outcome)) = best_upper else {
        let why = if saw_empty {
            "empty feasible domain"
        } else {
            saw_unsupported.as_deref().unwrap_or("no bound produced")
        };
        return unknown_outcome(problem, why, evidence);
    };

    let lower = best_lower.map(|(l, _)| l);
    let witness = best_lower.and_then(|(_, o)| o.witness.clone());

    // Derivation / optimization mapping.
    let (derivation, optimization, exact) = match upper {
        Bound::Int(u) => {
            let l_int = matches!(lower, Some(Bound::Int(l)) if l == u);
            let has_lower = matches!(lower, Some(Bound::Int(_)));
            let deriv = if l_int {
                Derivation::Exact
            } else if has_lower {
                Derivation::Interval
            } else {
                Derivation::UpperBound
            };
            let opt = if l_int {
                OptimizationStatus::ExactObjectiveMax
            } else if matches!(upper_outcome.status, LayerStatus::Timeout) {
                OptimizationStatus::Timeout
            } else {
                OptimizationStatus::SafeUpperBound
            };
            (deriv, opt, true)
        }
        Bound::Real(_) => {
            let opt = if matches!(upper_outcome.status, LayerStatus::Timeout) {
                OptimizationStatus::Timeout
            } else {
                OptimizationStatus::SafeUpperBound
            };
            (Derivation::Empirical, opt, false)
        }
    };

    // For Empirical results the contract forbids lower/upper fields: the
    // upper bound moves to `estimate`; the verified lower survives only as
    // the objective witness.
    let mut value = BoundValue {
        symbolic: Some(SymbolicBound {
            expression: problem.objective.render(),
            asymptotic_upper: None,
            asymptotic_tight: None,
            asymptotic_domain: None,
            variables: problem.objective.variables(),
            variable_spans: std::collections::BTreeMap::new(),
        }),
        objective_witness: witness.clone(),
        ..BoundValue::default()
    };
    match derivation {
        Derivation::Exact => {
            value.value = upper.to_numeric();
        }
        Derivation::UpperBound | Derivation::Interval => {
            value.upper = upper.to_numeric();
            if let Some(l) = lower {
                value.lower = l.to_numeric();
            }
        }
        Derivation::LowerBound | Derivation::Unknown => unreachable!(),
        Derivation::Empirical | Derivation::Estimate => {
            value.estimate = upper.to_numeric();
        }
    }

    let coverage = if unresolved.is_empty() {
        Coverage::Complete
    } else {
        Coverage::Partial {
            covered: vec![ac_analysis::axes::CoverageScope {
                id: "objective".to_owned(),
                span: None,
                note: Some("maximized objective over interpreted constraints".to_owned()),
            }],
            uncovered: unresolved
                .iter()
                .map(|u| ac_analysis::axes::CoverageScope {
                    id: format!("unresolved-{}", u.description.len()),
                    span: None,
                    note: Some(u.description.clone()),
                })
                .collect(),
        }
    };

    let mut detail_parts: Vec<String> = Vec::new();
    for o in &outcomes {
        if !o.detail.is_empty() {
            detail_parts.push(format!("{}: {}", o.method, o.detail));
        }
    }

    let result = BoundResult {
        schema_version: BOUND_RESULT_SCHEMA_VERSION.to_owned(),
        subject: BoundSubject {
            scope: "objective maximum".to_owned(),
            span: None,
            problem: None,
        },
        cost_kind: CostKind::Custom("maximized_objective".to_owned()),
        value,
        derivation,
        domain: CostDomain::WorstCase,
        probability_model: None,
        termination: Termination::ProvenTerminating,
        coverage,
        validation: ValidationLevel::CheckedRules,
        optimization,
        provenance: Provenance {
            rule: VersionedRef {
                id: "ac-max".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                digest: None,
            },
            library_model: None,
            problem: None,
            program: None,
            environment: None,
        },
        assumptions: Vec::new(),
        evidence,
        unresolved,
    };

    // Contract self-check: a producer must never emit an invalid result.
    debug_assert!(result.validate().is_ok(), "invalid BoundResult produced");

    MaxOutcome {
        result,
        upper: Some(upper),
        lower,
        exact,
        witness,
        method: upper_outcome.method.to_owned(),
        detail: detail_parts.join("; "),
    }
}

/// Unknown-result outcome for unsupported/empty/unbounded inputs.
fn unknown_outcome(problem: &MaxProblem, why: &str, mut evidence: Vec<Evidence>) -> MaxOutcome {
    evidence.push(Evidence {
        kind: EvidenceKind::RuleApplication,
        summary: format!("maximization failed: {why}"),
        span: None,
    });
    let mut unresolved: Vec<UnresolvedItem> = problem
        .unresolved
        .iter()
        .map(|d| UnresolvedItem {
            kind: UnresolvedKind::Constraint,
            description: d.clone(),
        })
        .collect();
    unresolved.push(UnresolvedItem {
        kind: UnresolvedKind::Other,
        description: why.to_owned(),
    });
    let result = BoundResult {
        schema_version: BOUND_RESULT_SCHEMA_VERSION.to_owned(),
        subject: BoundSubject {
            scope: "objective maximum".to_owned(),
            span: None,
            problem: None,
        },
        cost_kind: CostKind::Custom("maximized_objective".to_owned()),
        value: BoundValue {
            symbolic: Some(SymbolicBound {
                expression: problem.objective.render(),
                asymptotic_upper: None,
                asymptotic_tight: None,
                asymptotic_domain: None,
                variables: problem.objective.variables(),
                variable_spans: std::collections::BTreeMap::new(),
            }),
            ..BoundValue::default()
        },
        derivation: Derivation::Unknown,
        domain: CostDomain::WorstCase,
        probability_model: None,
        termination: Termination::ProvenTerminating,
        coverage: Coverage::Partial {
            covered: Vec::new(),
            uncovered: unresolved
                .iter()
                .map(|u| ac_analysis::axes::CoverageScope {
                    id: u.description.chars().take(24).collect(),
                    span: None,
                    note: Some(u.description.clone()),
                })
                .collect(),
        },
        validation: ValidationLevel::Unsupported,
        optimization: OptimizationStatus::Unknown,
        provenance: Provenance {
            rule: VersionedRef {
                id: "ac-max".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                digest: None,
            },
            library_model: None,
            problem: None,
            program: None,
            environment: None,
        },
        assumptions: Vec::new(),
        evidence,
        unresolved,
    };
    MaxOutcome {
        result,
        upper: None,
        lower: None,
        exact: false,
        witness: None,
        method: "none".to_owned(),
        detail: why.to_owned(),
    }
}

/// Trivial safe upper bound: each term's interval maximum summed,
/// ignoring all coupling constraints. Items use `count_hi · max f`.
fn trivial_upper(problem: &MaxProblem) -> Option<LayerOutcome> {
    use crate::interval;
    let env = |name: &str| -> (f64, f64) {
        problem
            .bounds_of(name)
            .map_or((f64::NEG_INFINITY, f64::INFINITY), |b| {
                (b.lo as f64, b.hi as f64)
            })
    };
    let mut u = interval::terms_interval(&problem.objective.terms, &env).hi;
    for (var, terms) in &problem.objective.item_terms {
        let Some(g) = &problem.items else {
            return None; // unbounded item family
        };
        if g.item_var != *var {
            return None;
        }
        let m =
            interval::univariate_max_real(terms, var, g.item_lo as f64, g.item_hi as f64, 2_000);
        if !m.is_finite() {
            return None;
        }
        u += g.count_hi as f64 * m;
    }
    if !u.is_finite() {
        return None;
    }
    Some(LayerOutcome {
        upper: Some(Bound::Real(interval::upper_margin(u))),
        lower: None,
        witness: None,
        exact: false,
        status: LayerStatus::Solved,
        method: "trivial",
        detail: "per-term interval bound (no coupling)".to_owned(),
    })
}
