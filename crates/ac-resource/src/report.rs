//! Report layer: turns per-function [`FnSummary`]s and final
//! [`AbsState`]s into serializable [`ac_analysis::BoundResult`]s
//! (design doc §10.1, §12.3; issue #200 "BoundResult/AssumptionLedger
//! への写像").
//!
//! Emitted per function:
//!
//! - `AbstractSteps` — total abstract-step cost (`state.steps`).
//! - `IterationCount` — total loop iterations (`state.iters`).
//! - `BytesPeak` — *lower* bound on peak live payload bytes
//!   (`state.peak_bytes_lower`); the upper bound is deferred pending a
//!   pinned capacity model (§7.5) and is listed as unresolved.
//! - `Custom("aggregate_cardinality")` — one result per
//!   [`AllocKind::Nested`] allocation: `sum(len(g[i])) =
//!   member_base + member_delta`, the §6.2.1 quantity that must stay
//!   separate from container length.
//!
//! Numeric endpoints come from [`SExpr::eval_interval`] over the
//! function's `arg{i}` parameter ranges. When the expression is
//! `Unknown` or an endpoint is missing, the result degrades to
//! [`Derivation::Unknown`]/one-sided bounds — never an invented number.
//! HashMap-style expected/worst separation is carried by
//! [`CostDomain::WorstCase`] (expected-cost models are a later work
//! unit, per the issue).

use std::collections::BTreeMap;

use ac_analysis::{
    Assumption, AssumptionPredicate, AssumptionState, AssumptionTier, BoundResult, BoundSubject,
    BoundValue, CostDomain, CostKind, Coverage, CoverageScope, Derivation, Evidence, EvidenceKind,
    NumericValue, OptimizationStatus, Provenance, SymbolicBound, Termination, UnresolvedItem,
    UnresolvedKind, ValidationLevel, VersionedRef,
};
use ac_frontend::{Function, FunctionId, Program};

use crate::analyze::Analyzer;
use crate::domain::AllocKind;
use crate::sexpr::SExpr;
use crate::state::AbsState;

/// Rule provenance stamped on every emitted result.
const RULE_ID: &str = "ac-resource.abstract-interpretation";
const RULE_VERSION: &str = "0.1.0";

/// Runs the full pipeline: analyze every function, then emit results.
///
/// # Errors
///
/// Returns the [`ac_frontend::ValidationError`]s when the program fails
/// structural validation — analysis never runs on an invalid IR.
pub fn analyze_program(
    program: &Program,
) -> Result<Vec<BoundResult>, Vec<ac_frontend::ValidationError>> {
    analyze_program_with_budget(program, crate::budget::AnalysisBudget::default())
}

/// Runs the full pipeline under an explicit [`AnalysisBudget`].
///
/// On budget exhaustion the affected functions degrade to `Unknown`
/// cost bounds with assumptions/coverage gaps — see
/// [`AnalysisBudget`](crate::budget::AnalysisBudget) for the axes.
///
/// # Errors
///
/// Returns the [`ac_frontend::ValidationError`]s when the program fails
/// structural validation — analysis never runs on an invalid IR.
pub fn analyze_program_with_budget(
    program: &Program,
    budget: crate::budget::AnalysisBudget,
) -> Result<Vec<BoundResult>, Vec<ac_frontend::ValidationError>> {
    program.validate()?;
    let mut analyzer = Analyzer::with_budget(program, budget);
    analyzer.analyze_all();
    Ok(emit_results(&analyzer))
}

/// Emits [`BoundResult`]s for every analyzed function.
#[must_use]
pub fn emit_results(analyzer: &Analyzer<'_>) -> Vec<BoundResult> {
    let mut out = Vec::new();
    for (fid, state) in &analyzer.states {
        let fid = *fid;
        let function = &analyzer.program.functions[fid.0 as usize];
        let termination = map_termination(state);
        out.push(cost_result(
            function,
            fid,
            state,
            CostKind::AbstractSteps,
            &state.steps,
            termination,
        ));
        out.push(cost_result(
            function,
            fid,
            state,
            CostKind::IterationCount,
            &state.iters,
            termination,
        ));
        out.push(bytes_peak_result(function, fid, state, termination));
        out.extend(aggregate_cardinality_results(
            function,
            fid,
            state,
            termination,
        ));
    }
    out
}

/// Maps the local termination classification to the contract axis.
fn map_termination(state: &AbsState) -> Termination {
    // Recompute from flags (FnSummary stores the same mapping).
    if state.may_diverge {
        Termination::MayDiverge
    } else if state.conditional_termination {
        Termination::Conditional
    } else {
        Termination::ProvenTerminating
    }
}

/// Builds the common envelope shared by all results of one function.
fn envelope(
    function: &Function,
    fid: FunctionId,
    state: &AbsState,
    _termination: Termination,
) -> (
    BoundSubject,
    CostDomain,
    Coverage,
    Vec<UnresolvedItem>,
    Vec<Evidence>,
) {
    let subject = BoundSubject {
        scope: format!("function {}", function.name),
        span: None,
        problem: None,
    };
    let coverage = if state.coverage_gaps.is_empty() {
        Coverage::Complete
    } else {
        Coverage::Partial {
            covered: vec![CoverageScope {
                id: format!("function:{}", fid.0),
                span: None,
                note: Some(function.name.clone()),
            }],
            uncovered: state
                .coverage_gaps
                .iter()
                .enumerate()
                .map(|(i, g)| CoverageScope {
                    id: format!("gap:{i}"),
                    span: None,
                    note: Some(g.clone()),
                })
                .collect(),
        }
    };
    let mut unresolved = Vec::new();
    if state.unknown_cost {
        unresolved.push(UnresolvedItem {
            kind: UnresolvedKind::CostComponent,
            description: "some cost could not be modeled (opaque/unanalyzable call or loop)"
                .to_owned(),
        });
    }
    if state.may_diverge {
        unresolved.push(UnresolvedItem {
            kind: UnresolvedKind::Termination,
            description: "some path may not terminate".to_owned(),
        });
    }
    for gap in &state.coverage_gaps {
        unresolved.push(UnresolvedItem {
            kind: UnresolvedKind::Coverage,
            description: gap.clone(),
        });
    }
    let mut evidence = state.evidence.clone();
    evidence.push(Evidence {
        kind: EvidenceKind::RuleApplication,
        summary: format!(
            "abstract interpretation over ac-frontend Program IR; cost expr = {}",
            state.steps.render()
        ),
        span: None,
    });
    (
        subject,
        CostDomain::WorstCase,
        coverage,
        unresolved,
        evidence,
    )
}

/// Shared assumptions: everything the state collected plus the pointer-
/// width environment contract used by byte-size derivation.
fn assumptions(state: &AbsState, include_env: bool) -> Vec<Assumption> {
    let mut out = state.assumptions.clone();
    if include_env {
        let env = Assumption {
            id: "ac-resource:env:pointer-width".to_owned(),
            tier: AssumptionTier::EnvironmentContract,
            predicate: AssumptionPredicate {
                kind: "pointer_width".to_owned(),
                parameters: BTreeMap::from([("width_bits".to_owned(), "64".to_owned())]),
            },
            state: AssumptionState::Unverified,
            depends_on: Vec::new(),
            residuals: vec![
                "byte sizes derived from type layout assume the pinned target".to_owned(),
            ],
        };
        if !out.iter().any(|a| a.id == env.id) {
            out.push(env);
        }
    }
    out
}

fn provenance() -> Provenance {
    Provenance {
        rule: VersionedRef {
            id: RULE_ID.to_owned(),
            version: RULE_VERSION.to_owned(),
            digest: None,
        },
        library_model: None,
        problem: None,
        program: None,
        environment: None,
    }
}

/// Numeric endpoints of `expr` under the state's `arg{i}` ranges.
fn endpoints(state: &AbsState, expr: &SExpr) -> (Option<i128>, Option<i128>) {
    let range = expr.eval_interval(&state.var_ranges);
    (range.lo, range.hi)
}

/// Renders a [`SourceSpan`] as the canonical `"file:sl:sc-el:ec"`
/// key shared with spec-binding `ir_span` payloads (#289 RA2-6b P1).
fn span_key(span: &ac_frontend::span::SourceSpan) -> String {
    format!(
        "{}:{}:{}-{}:{}",
        span.file.0, span.start.line, span.start.column, span.end.line, span.end.column
    )
}

/// Origin spans for the variables of `expr`, restricted to names the
/// state actually minted with an instruction context.
fn variable_spans(state: &AbsState, expr: &SExpr) -> std::collections::BTreeMap<String, String> {
    expr.vars()
        .into_iter()
        .filter_map(|name| {
            state
                .var_origins
                .get(&name)
                .map(|span| (name, span_key(span)))
        })
        .collect()
}

/// Derivation + `BoundValue` for a symbolic cost expression.
fn value_for(state: &AbsState, expr: &SExpr) -> (Derivation, BoundValue) {
    let symbolic = if expr.is_unknown() {
        None
    } else {
        Some(SymbolicBound {
            expression: expr.render(),
            asymptotic_upper: None,
            asymptotic_tight: None,
            asymptotic_domain: None,
            variables: expr.vars().into_iter().collect(),
            variable_spans: variable_spans(state, expr),
        })
    };
    let (lo, hi) = endpoints(state, expr);
    let mut value = BoundValue {
        symbolic,
        ..BoundValue::default()
    };
    let derivation = match (lo, hi) {
        (Some(l), Some(h)) => {
            value.lower = Some(NumericValue::from_i128(l));
            value.upper = Some(NumericValue::from_i128(h));
            Derivation::Interval
        }
        (None, Some(h)) => {
            value.upper = Some(NumericValue::from_i128(h));
            Derivation::UpperBound
        }
        (Some(l), None) => {
            value.lower = Some(NumericValue::from_i128(l));
            Derivation::LowerBound
        }
        (None, None) => Derivation::Unknown,
    };
    (derivation, value)
}

/// Drops the numeric *upper* endpoint when the modeled expression
/// cannot support it: unmodeled cost components (`unknown_cost`) or
/// possible non-termination (`may_diverge`) mean hidden work can
/// exceed every finite claim (issue #256, AC-19/D-2). The modeled
/// lower endpoint stays — modeled charges are non-negative and
/// unmodeled work only adds to the true cost, so `expr.lo` remains a
/// sound floor under the recorded assumptions. `Unknown` derivation
/// forbids numeric claims entirely, so a missing lower endpoint
/// degrades the result to `Unknown` rather than `LowerBound`.
fn degrade_unbounded_upper(
    state: &AbsState,
    derivation: &mut Derivation,
    value: &mut BoundValue,
    unresolved: &mut Vec<UnresolvedItem>,
) {
    if !(state.unknown_cost || state.may_diverge) || value.upper.is_none() {
        return;
    }
    unresolved.push(UnresolvedItem {
        kind: UnresolvedKind::Other,
        description: "upper bound dropped: unmodeled cost components or possible non-termination may exceed the modeled expression".to_owned(),
    });
    value.upper = None;
    *derivation = if value.lower.is_some() {
        Derivation::LowerBound
    } else {
        Derivation::Unknown
    };
}

/// A cost result (`AbstractSteps` / `IterationCount`) for one function.
fn cost_result(
    function: &Function,
    fid: FunctionId,
    state: &AbsState,
    kind: CostKind,
    expr: &SExpr,
    termination: Termination,
) -> BoundResult {
    let (subject, domain, coverage, mut unresolved, evidence) =
        envelope(function, fid, state, termination);
    let (mut derivation, mut value) = value_for(state, expr);
    if state.cost_lower_suspect {
        // Conditional exits / possible divergence mean the modeled
        // (summed may-)cost can exceed the minimum-path cost: upper
        // bounds stay sound, lower bounds do not.
        unresolved.push(UnresolvedItem {
            kind: UnresolvedKind::Other,
            description: "lower bound dropped: conditional control flow may skip modeled work"
                .to_owned(),
        });
        value.lower = None;
        derivation = if value.upper.is_some() {
            Derivation::UpperBound
        } else {
            Derivation::Unknown
        };
    }
    degrade_unbounded_upper(state, &mut derivation, &mut value, &mut unresolved);
    BoundResult {
        schema_version: ac_analysis::BOUND_RESULT_SCHEMA_VERSION.to_owned(),
        subject,
        cost_kind: kind,
        value,
        derivation,
        domain,
        probability_model: None,
        termination,
        coverage,
        validation: ValidationLevel::Unverified,
        optimization: OptimizationStatus::NotApplicable,
        provenance: provenance(),
        assumptions: assumptions(state, false),
        evidence,
        unresolved,
    }
}

/// `BytesPeak`: lower bound on peak live payload bytes.
fn bytes_peak_result(
    function: &Function,
    fid: FunctionId,
    state: &AbsState,
    termination: Termination,
) -> BoundResult {
    let (subject, domain, coverage, mut unresolved, evidence) =
        envelope(function, fid, state, termination);
    unresolved.push(UnresolvedItem {
        kind: UnresolvedKind::CostComponent,
        description: "bytes-peak upper bound requires a pinned capacity/allocation model (§7.5); only a payload lower bound is emitted".to_owned(),
    });
    BoundResult {
        schema_version: ac_analysis::BOUND_RESULT_SCHEMA_VERSION.to_owned(),
        subject,
        cost_kind: CostKind::BytesPeak,
        value: BoundValue {
            lower: Some(NumericValue::from_i128(state.peak_bytes_lower)),
            ..BoundValue::default()
        },
        derivation: Derivation::LowerBound,
        domain,
        probability_model: None,
        termination,
        coverage,
        validation: ValidationLevel::Unverified,
        optimization: OptimizationStatus::NotApplicable,
        provenance: provenance(),
        assumptions: assumptions(state, true),
        evidence,
        unresolved,
    }
}

/// `Custom("aggregate_cardinality")` per nested container: the §6.2.1
/// `sum(len(g[i])) = member_base + member_delta` quantity, kept separate
/// from container length.
fn aggregate_cardinality_results(
    function: &Function,
    fid: FunctionId,
    state: &AbsState,
    termination: Termination,
) -> Vec<BoundResult> {
    let mut out = Vec::new();
    for (id, info) in &state.allocs {
        if !matches!(info.kind, AllocKind::Nested { .. }) {
            continue;
        }
        let sum_expr = SExpr::Add(
            Box::new(info.member_base.clone()),
            Box::new(info.member_delta_expr.clone()),
        )
        .simplify();
        // Range: member_base_range + member_delta, clamped ≥ 0.
        let sum_range = info
            .member_base_range
            .add(&info.member_delta)
            .meet(&crate::range::ScalarRange::between(Some(0), None));
        let (mut subject, domain, coverage, mut unresolved, mut evidence) =
            envelope(function, fid, state, termination);
        subject.scope = format!("{}::alloc#{}", function.name, id.0);
        unresolved.push(UnresolvedItem {
            kind: UnresolvedKind::CostComponent,
            description: format!(
                "aggregate cardinality of alloc#{}; member element size {:?}",
                id.0, info.elem_size
            ),
        });
        evidence.push(Evidence {
            kind: EvidenceKind::RuleApplication,
            summary: format!(
                "sum(len(member)) = member_base + member_delta = {} (range [{:?}, {:?}])",
                sum_expr.render(),
                sum_range.lo,
                sum_range.hi
            ),
            span: None,
        });
        // Prefer the symbolic expr's own interval; fall back to the
        // tracked member ranges when the expr is Unknown.
        let (lo, hi) = if sum_expr.is_unknown() {
            (sum_range.lo, sum_range.hi)
        } else {
            endpoints(state, &sum_expr)
        };
        let (mut derivation, mut value) = match (lo, hi) {
            (Some(l), Some(h)) => (
                Derivation::Interval,
                BoundValue {
                    lower: Some(NumericValue::from_i128(l)),
                    upper: Some(NumericValue::from_i128(h)),
                    ..BoundValue::default()
                },
            ),
            (None, Some(h)) => (
                Derivation::UpperBound,
                BoundValue {
                    upper: Some(NumericValue::from_i128(h)),
                    ..BoundValue::default()
                },
            ),
            (Some(l), None) => (
                Derivation::LowerBound,
                BoundValue {
                    lower: Some(NumericValue::from_i128(l)),
                    ..BoundValue::default()
                },
            ),
            (None, None) => (Derivation::Unknown, BoundValue::default()),
        };
        value.symbolic = if sum_expr.is_unknown() {
            None
        } else {
            Some(SymbolicBound {
                expression: sum_expr.render(),
                asymptotic_upper: None,
                asymptotic_tight: None,
                asymptotic_domain: None,
                variables: sum_expr.vars().into_iter().collect(),
                variable_spans: variable_spans(state, &sum_expr),
            })
        };
        degrade_unbounded_upper(state, &mut derivation, &mut value, &mut unresolved);
        out.push(BoundResult {
            schema_version: ac_analysis::BOUND_RESULT_SCHEMA_VERSION.to_owned(),
            subject,
            cost_kind: CostKind::Custom("aggregate_cardinality".to_owned()),
            value,
            derivation,
            domain,
            probability_model: None,
            termination,
            coverage,
            validation: ValidationLevel::Unverified,
            optimization: OptimizationStatus::NotApplicable,
            provenance: provenance(),
            assumptions: assumptions(state, false),
            evidence,
            unresolved,
        });
    }
    out
}
