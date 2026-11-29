//! Regression and validation suite for the RA1-2 maximization engine
//! (issue #140; design doc §12.1 E3, §12.3).
//!
//! Mandatory contents (issue #140 / spike §4.2):
//!
//! - the two real E3 bugs as counterexamples: `Σx_i <= S` must be
//!   treated as an *inequality* (an equality implementation under- or
//!   over-estimates), and lower bounds must come from *feasible*
//!   assignments only (no inflated witnesses);
//! - f64 + margin paths must surface as [`Derivation::Empirical`],
//!   never as sound bounds (ADR-0010 D-2);
//! - >= 10 synthetic edge cases plus spec-derived pairs checked against
//!   > exhaustive enumeration.

// Test-side casts mirror the engine's i128 <-> f64 boundary.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::items_after_statements
)]

use ac_analysis::axes::Derivation;
use ac_analysis::result::VersionedRef;
use ac_max::cost::{self, Objective};
use ac_max::lower;
use ac_max::problem::{MaxProblem, ProductConstraint, SumGroup, VarBounds};
use ac_max::result::{Bound, MaxOutcome, maximize};
use ac_max::{layer2, layer3};
use ac_spec::expr::Expr;
use ac_spec::spec::{
    Constraint, IndexRange, OutputSpec, ProblemSpec, RelOp, ResourceLimits, SPEC_SCHEMA_VERSION,
    Schema,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn parse_obj(text: &str) -> Objective {
    cost::parse(text).expect("objective parses")
}

fn var(name: &str, lo: i128, hi: i128) -> VarBounds {
    VarBounds {
        name: name.to_owned(),
        lo,
        hi,
    }
}

fn group(count_lo: i128, count_hi: i128, a: i128, b: i128, s: i128, item_var: &str) -> SumGroup {
    SumGroup {
        count_lo,
        count_hi,
        item_lo: a,
        item_hi: b,
        sum_bound: s,
        sum_strict: false,
        item_var: item_var.to_owned(),
    }
}

fn prod(factors: &[(&str, i64)], limit: f64, strict: bool) -> ProductConstraint {
    ProductConstraint {
        factors: factors.iter().map(|(v, e)| (v.to_string(), *e)).collect(),
        limit,
        strict,
    }
}

fn prob(
    objective: &str,
    variables: Vec<VarBounds>,
    items: Option<SumGroup>,
    products: Vec<ProductConstraint>,
) -> MaxProblem {
    MaxProblem {
        variables,
        items,
        products,
        objective: parse_obj(objective),
        unresolved: Vec::new(),
    }
}

/// Numeric value of the reported upper bound (`None` = no bound).
fn upper_of(o: &MaxOutcome) -> Option<f64> {
    o.upper.map(|b| match b {
        Bound::Int(v) => v as f64,
        Bound::Real(v) => v,
    })
}

fn lower_of(o: &MaxOutcome) -> Option<f64> {
    o.lower.map(|b| match b {
        Bound::Int(v) => v as f64,
        Bound::Real(v) => v,
    })
}

/// Every produced result must satisfy the ac-analysis contract.
fn assert_valid(o: &MaxOutcome) {
    assert!(
        o.result.validate().is_ok(),
        "invalid BoundResult: {:?}",
        o.result.validate()
    );
}

/// Assert `upper >= reference` (safe-bound direction) and, when a
/// verified lower exists, `lower <= reference` too (no inflation).
fn assert_safe_bounds(o: &MaxOutcome, reference: f64) {
    assert_valid(o);
    let u = upper_of(o)
        .unwrap_or_else(|| panic!("no upper bound; derivation={:?}", o.result.derivation));
    assert!(
        u >= reference - 1e-6,
        "upper {u} below reference {reference} (unsafe bound)"
    );
    if let Some(l) = lower_of(o) {
        assert!(
            l <= reference + 1e-6,
            "lower {l} above reference {reference} (inflated witness)"
        );
    }
}

// ---------------------------------------------------------------------------
// Exhaustive references
// ---------------------------------------------------------------------------

/// Exact-enough f64 evaluation of the item objective at one item value.
fn item_value(problem: &MaxProblem, var: &str, x: i128) -> f64 {
    let xf = x as f64;
    problem.objective.item_terms.get(var).map_or(0.0, |terms| {
        terms
            .iter()
            .map(|t| t.eval_f64(&|v| if v == var { xf } else { f64::NAN }))
            .sum::<f64>()
    })
}

/// Exhaustive maximum of the *item part* of a Model-A problem.
/// Returns `None` when the space exceeds the evaluation cap.
fn exhaustive_items(problem: &MaxProblem) -> Option<f64> {
    let g = problem.items.as_ref()?;
    let s_eff = if g.sum_strict {
        g.sum_bound - 1
    } else {
        g.sum_bound
    };
    let mut best = f64::NEG_INFINITY;
    let mut evals = 0usize;
    const CAP: usize = 4_000_000;

    fn rec(
        depth: usize,
        t: usize,
        sum: i128,
        tuple: &mut Vec<i128>,
        g: &SumGroup,
        s_eff: i128,
        problem: &MaxProblem,
        best: &mut f64,
        evals: &mut usize,
    ) -> bool {
        if *evals > CAP {
            return false;
        }
        if depth == t {
            *evals += 1;
            let v: f64 = tuple
                .iter()
                .map(|&x| item_value(problem, &g.item_var, x))
                .sum();
            if v > *best {
                *best = v;
            }
            return true;
        }
        for x in g.item_lo..=g.item_hi {
            if sum + x > s_eff {
                continue; // partial sums only grow when item_lo >= 0;
                // for negative item_lo later items could still fit, so
                // do not break — just skip this branch.
            }
            tuple.push(x);
            if !rec(depth + 1, t, sum + x, tuple, g, s_eff, problem, best, evals) {
                tuple.pop();
                return false;
            }
            tuple.pop();
        }
        true
    }

    let t_hi = g.count_hi.max(g.count_lo.max(1));
    for t in g.count_lo.max(1)..=t_hi {
        let mut tuple = Vec::with_capacity(t as usize);
        if !rec(
            0, t as usize, 0, &mut tuple, g, s_eff, problem, &mut best, &mut evals,
        ) {
            return None;
        }
    }
    if evals > CAP {
        return None;
    }
    if best == f64::NEG_INFINITY {
        Some(f64::NEG_INFINITY) // empty domain marker
    } else {
        Some(best)
    }
}

/// Exhaustive maximum over scalar variables with product constraints.
fn exhaustive_scalars(problem: &MaxProblem) -> Option<f64> {
    let n = problem.variables.len();
    if n == 0 || n > 5 {
        return None;
    }
    let total: u128 = problem
        .variables
        .iter()
        .map(|v| (v.hi - v.lo + 1).max(0) as u128)
        .product();
    if total > 3_000_000 {
        return None;
    }
    let mut best = f64::NEG_INFINITY;
    let mut assign: Vec<i128> = problem.variables.iter().map(|v| v.lo).collect();
    let eval_point = |problem: &MaxProblem, assign: &[i128]| -> Option<f64> {
        let get = |name: &str| -> i128 {
            problem
                .variables
                .iter()
                .position(|v| v.name == name)
                .map_or(0, |i| assign[i])
        };
        // Feasibility: exact rational check mirroring the engine's
        // semantics (small values -> f64 is exact anyway).
        for p in &problem.products {
            let mut prod_v = 1.0f64;
            for (v, e) in &p.factors {
                let x = get(v);
                if x == 0 && *e < 0 {
                    return None;
                }
                let ae = e.unsigned_abs();
                let u = i32::try_from(ae).ok()?;
                prod_v *= (x as f64).powi(if *e > 0 { u } else { -u });
            }
            let ok = if p.strict {
                prod_v < p.limit
            } else {
                prod_v <= p.limit
            };
            if !ok {
                return None;
            }
        }
        let get_f = |name: &str| -> f64 { get(name) as f64 };
        Some(
            problem
                .objective
                .terms
                .iter()
                .map(|t| t.eval_f64(&get_f))
                .sum(),
        )
    };

    // odometer enumeration
    loop {
        if let Some(v) = eval_point(problem, &assign) {
            if v > best {
                best = v;
            }
        }
        // increment
        let mut i = 0;
        loop {
            if i == n {
                return if best == f64::NEG_INFINITY {
                    Some(f64::NEG_INFINITY) // empty domain marker
                } else {
                    Some(best)
                };
            }
            let v = &problem.variables[i];
            if assign[i] < v.hi {
                assign[i] += 1;
                break;
            }
            assign[i] = v.lo;
            i += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// Mandatory E3 regression counterexamples (spike §4.2)
// ---------------------------------------------------------------------------

/// Regression: `Σx_i <= S` is an *inequality*, not an equality.
///
/// T ∈ [1,3], x = 7 fixed, `Σx_i` <= 20. Feasible sums are 7 (T=1) and
/// 14 (T=2); T=3 needs 21 > 20. An implementation treating the sum as
/// `= S` finds no feasible T at all (or prunes the true optimum).
/// True maximum: T=2 -> 2 * 49 = 98.
#[test]
fn regression_sum_constraint_is_inequality() {
    let p = prob(
        "sum(N, N^2)",
        vec![],
        Some(group(1, 3, 7, 7, 20, "N")),
        vec![],
    );
    let o = maximize(&p);
    assert_safe_bounds(&o, 98.0);
    assert_eq!(upper_of(&o), Some(98.0));
}

/// Regression: lower bounds must come from feasible assignments only.
///
/// The prototype's heuristic evaluated the all-at-`b` allocation even
/// when `T*b > S`, inflating L above the true maximum (A1: L=1000 vs
/// true 225). Here the inflated candidate would be T=4 items at 6
/// (sum 24 > 8, value 144) while the true max is 40.
#[test]
fn regression_lower_bound_never_inflated() {
    let p = prob(
        "sum(N, N^2)",
        vec![],
        Some(group(1, 4, 1, 6, 8, "N")),
        vec![],
    );
    let o = maximize(&p);
    assert_safe_bounds(&o, 40.0);
    // If a lower bound was produced it must not exceed the truth.
    if let Some(l) = lower_of(&o) {
        assert!(l <= 40.0 + 1e-6, "inflated lower bound {l}");
    }
}

/// The same inflation guard at the layer-3 witness level: every
/// reported witness must satisfy the product constraints exactly.
#[test]
fn layer3_witness_is_feasible() {
    let p = prob(
        "n*m",
        vec![var("n", 1, 30), var("m", 1, 30)],
        None,
        vec![prod(&[("n", 1), ("m", 1)], 100.0, false)],
    );
    let o = layer3::maximize_layer3(&p);
    assert!(o.upper.is_some());
    if let (Some(_), Some(w)) = (&o.lower, &o.witness) {
        // Re-verify the witness against the constraints independently.
        let get = |name: &str| -> i128 { w.get(name).and_then(|s| s.parse().ok()).unwrap_or(0) };
        let n = get("n");
        let m = get("m");
        assert!(n * m <= 100, "witness violates product constraint: {n}*{m}");
        assert!((1..=30).contains(&n) && (1..=30).contains(&m));
    }
}

// ---------------------------------------------------------------------------
// Guarantee-kind discipline (ADR-0010 D-2)
// ---------------------------------------------------------------------------

/// f64 paths (sqrt/log/unclassified atoms) must report Empirical,
/// never a sound derivation.
#[test]
fn transcendental_paths_are_empirical() {
    let p = prob(
        "sum(N, sqrt(N) + log2(N))",
        vec![],
        Some(group(1, 3, 1, 8, 12, "N")),
        vec![],
    );
    let o = maximize(&p);
    assert_valid(&o);
    assert!(
        matches!(
            o.result.derivation,
            Derivation::Empirical | Derivation::Unknown
        ),
        "expected Empirical/Unknown, got {:?}",
        o.result.derivation
    );
    // And the empirical estimate must still be a safe upper bound.
    if let Some(u) = upper_of(&o) {
        let reference = exhaustive_items(&p).expect("small enough");
        assert!(u >= reference - 1e-6);
    }
}

/// Exact-integer paths may claim sound derivations.
#[test]
fn integer_path_is_sound() {
    let p = prob(
        "sum(N, N^2)",
        vec![],
        Some(group(1, 3, 1, 5, 9, "N")),
        vec![],
    );
    let o = maximize(&p);
    assert_valid(&o);
    assert!(
        matches!(
            o.result.derivation,
            Derivation::Exact | Derivation::UpperBound | Derivation::Interval
        ),
        "expected a sound derivation, got {:?}",
        o.result.derivation
    );
}

// ---------------------------------------------------------------------------
// Synthetic edge cases vs exhaustive enumeration (>= 10)
// ---------------------------------------------------------------------------

/// (name, problem, expected reference or None when computed).
fn model_a_cases() -> Vec<(&'static str, MaxProblem)> {
    vec![
        // A1-style small regression example.
        (
            "a1_convex_small",
            prob(
                "sum(N, N^2)",
                vec![],
                Some(group(1, 3, 1, 4, 6, "N")),
                vec![],
            ),
        ),
        // Non-monotone convex (x-8)^2 = x^2 -16x + 64.
        (
            "a8_nonmonotone_convex",
            prob(
                "sum(N, N^2 - 16*N + 64)",
                vec![],
                Some(group(1, 2, 5, 10, 15, "N")),
                vec![],
            ),
        ),
        // Mixed curvature + signs.
        (
            "a5_mixed_sign",
            prob(
                "sum(N, N^2 + sqrt(N) - 3*N)",
                vec![],
                Some(group(1, 3, 1, 6, 10, "N")),
                vec![],
            ),
        ),
        // Pure concave.
        (
            "a9_concave",
            prob(
                "sum(N, sqrt(N) + log2(N))",
                vec![],
                Some(group(1, 3, 1, 8, 12, "N")),
                vec![],
            ),
        ),
        // Negative objective value.
        (
            "a10_negative",
            prob(
                "sum(N, -N^2)",
                vec![],
                Some(group(1, 3, 1, 4, 6, "N")),
                vec![],
            ),
        ),
        // a = 0 boundary.
        (
            "a7_zero_lower",
            prob(
                "sum(N, N^2)",
                vec![],
                Some(group(1, 3, 0, 4, 5, "N")),
                vec![],
            ),
        ),
        // Degenerate a = b.
        (
            "a11_fixed_item",
            prob(
                "sum(N, N^2)",
                vec![],
                Some(group(1, 3, 7, 7, 20, "N")),
                vec![],
            ),
        ),
        // x^3 convex on positive domain.
        (
            "cubic",
            prob(
                "sum(N, N^3)",
                vec![],
                Some(group(1, 2, 1, 4, 6, "N")),
                vec![],
            ),
        ),
        // x*log2(x) convex atom.
        (
            "xlog2x",
            prob(
                "sum(N, N*log2(N))",
                vec![],
                Some(group(1, 2, 1, 8, 10, "N")),
                vec![],
            ),
        ),
        // Unclassified atom x^4 -> conservative path.
        (
            "quartic_unclassified",
            prob(
                "sum(N, N^4)",
                vec![],
                Some(group(1, 2, 1, 3, 5, "N")),
                vec![],
            ),
        ),
        // Empty domain.
        (
            "a6_empty",
            prob(
                "sum(N, N^2)",
                vec![],
                Some(group(5, 10, 30, 40, 100, "N")),
                vec![],
            ),
        ),
        // Strict-ish tight sum.
        (
            "tight_sum",
            prob("sum(N, N)", vec![], Some(group(2, 4, 1, 5, 7, "N")), vec![]),
        ),
    ]
}

#[test]
fn model_a_edge_cases_vs_exhaustive() {
    for (name, p) in model_a_cases() {
        let o = maximize(&p);
        assert_valid(&o);
        if name == "a6_empty" {
            // Empty feasible domain -> Unknown result, no bounds.
            assert!(
                matches!(o.result.derivation, Derivation::Unknown),
                "{name}: expected Unknown for empty domain, got {:?}",
                o.result.derivation
            );
            continue;
        }
        let Some(reference) = exhaustive_items(&p) else {
            panic!("{name}: exhaustive reference too large");
        };
        assert_safe_bounds(&o, reference);
        // For exact-integer cases the upper bound should be tight.
        if matches!(o.result.derivation, Derivation::Exact) {
            let u = upper_of(&o).unwrap();
            assert!(
                (u - reference).abs() < 1e-6,
                "{name}: exact upper {u} != exhaustive {reference}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Scalar fragment: layer2 / layer3 vs exhaustive
// ---------------------------------------------------------------------------

fn scalar_cases() -> Vec<(&'static str, MaxProblem)> {
    vec![
        // B1-like: product constraint + monomial objective.
        (
            "b1_prod_objective",
            prob(
                "n*m",
                vec![var("n", 1, 50), var("m", 1, 50)],
                None,
                vec![prod(&[("n", 1), ("m", 1)], 200.0, false)],
            ),
        ),
        // B2-like: linear sum objective under product constraint.
        (
            "b2_linear_objective",
            prob(
                "n + m",
                vec![var("n", 1, 50), var("m", 1, 50)],
                None,
                vec![prod(&[("n", 1), ("m", 1)], 200.0, false)],
            ),
        ),
        // Three-variable product constraint.
        (
            "b3_three_var",
            prob(
                "a*b",
                vec![var("a", 1, 30), var("b", 1, 30), var("c", 1, 30)],
                None,
                vec![prod(&[("a", 1), ("b", 1), ("c", 1)], 500.0, false)],
            ),
        ),
        // Mixed-sign objective under partial product constraint.
        (
            "b4_mixed",
            prob(
                "n*m - 3*k",
                vec![var("n", 1, 20), var("m", 1, 20), var("k", 1, 20)],
                None,
                vec![prod(&[("n", 1), ("m", 1)], 300.0, false)],
            ),
        ),
        // Negative exponent constraint: n <= h*w  <=>  n*h^-1*w^-1 <= 1.
        (
            "neg_exp_constraint",
            prob(
                "n*log2(n)",
                vec![var("n", 1, 30), var("h", 1, 30), var("w", 1, 30)],
                None,
                vec![prod(&[("n", 1), ("h", -1), ("w", -1)], 1.0, false)],
            ),
        ),
        // Strict product constraint.
        (
            "strict_product",
            prob(
                "x*y",
                vec![var("x", 1, 10), var("y", 1, 10)],
                None,
                vec![prod(&[("x", 1), ("y", 1)], 50.0, true)],
            ),
        ),
        // No constraints at all: box maximum.
        (
            "plain_box",
            prob(
                "x^2 + y",
                vec![var("x", -3, 4), var("y", 1, 5)],
                None,
                vec![],
            ),
        ),
        // Unbounded-looking but boxed transcendental.
        (
            "scalar_sqrt",
            prob(
                "sqrt(x) + log2(y)",
                vec![var("x", 1, 100), var("y", 1, 64)],
                None,
                vec![],
            ),
        ),
    ]
}

#[test]
fn scalar_cases_vs_exhaustive() {
    for (name, p) in scalar_cases() {
        let o = maximize(&p);
        assert_valid(&o);
        let Some(reference) = exhaustive_scalars(&p) else {
            panic!("{name}: exhaustive reference unavailable");
        };
        if reference == f64::NEG_INFINITY {
            assert!(
                matches!(o.result.derivation, Derivation::Unknown),
                "{name}: expected Unknown for empty domain"
            );
            continue;
        }
        assert_safe_bounds(&o, reference);
    }
}

/// Layer 2 applies to the monomial fragment and returns a tight bound.
#[test]
fn layer2_monomial_fragment() {
    let p = prob(
        "n*m",
        vec![var("n", 1, 50), var("m", 1, 50)],
        None,
        vec![prod(&[("n", 1), ("m", 1)], 200.0, false)],
    );
    let Some(o) = layer2::maximize_layer2(&p) else {
        panic!("layer2 declined a monomial problem");
    };
    let u = match o.upper {
        Some(Bound::Real(v)) => v,
        Some(Bound::Int(v)) => v as f64,
        _ => panic!("layer2 produced no upper bound"),
    };
    assert!(
        (200.0 - 1e-6..=200.0 * 1.001 + 1e-6).contains(&u),
        "layer2 upper {u} not tight around 200"
    );
}

/// Layer 2 declines non-monomial objectives.
#[test]
fn layer2_declines_sums() {
    let p = prob("n + m", vec![var("n", 1, 9), var("m", 1, 9)], None, vec![]);
    assert!(layer2::maximize_layer2(&p).is_none());
}

// ---------------------------------------------------------------------------
// Spec-derived pairs (lower::lower + maximize)
// ---------------------------------------------------------------------------

fn spec_with(constraints: Vec<Constraint>) -> ProblemSpec {
    ProblemSpec {
        schema_version: SPEC_SCHEMA_VERSION.to_owned(),
        problem: VersionedRef {
            id: "test".to_owned(),
            version: "0".to_owned(),
            digest: None,
        },
        language: "en".to_owned(),
        symbols: vec![],
        input: Schema::Unknown {
            note: "test".to_owned(),
            evidence: vec![],
            provenance: None,
        },
        constraints,
        output: OutputSpec::default(),
        limits: ResourceLimits::default(),
        unparsed: vec![],
        notes: vec![],
    }
}

fn cmp(lhs: &str, op: RelOp, rhs: &str) -> Constraint {
    Constraint::Compare {
        lhs: Expr::parse(lhs).expect("lhs expr"),
        op,
        rhs: Expr::parse(rhs).expect("rhs expr"),
        provenance: None,
    }
}

/// Spec pair 1: sum-fragment problem lowered from a hand-built spec.
/// `1 <= T <= 3`, `1 <= A_i <= 4`, `sum(i,1,T,A_i) <= 6`, objective
/// `sum(A, A^2)` — same shape as `a1_convex_small`.
#[test]
fn spec_derived_sum_problem() {
    let constraints = vec![
        Constraint::And {
            items: vec![cmp("1", RelOp::Le, "T"), cmp("T", RelOp::Le, "3")],
            provenance: None,
        },
        Constraint::ForAll {
            binders: vec![IndexRange {
                var: "i".to_owned(),
                lo: Expr::parse("1").unwrap(),
                lo_exclusive: false,
                hi: Expr::parse("T").unwrap(),
                hi_exclusive: false,
            }],
            predicate: Box::new(Constraint::And {
                items: vec![cmp("1", RelOp::Le, "A_i"), cmp("A_i", RelOp::Le, "4")],
                provenance: None,
            }),
            provenance: None,
        },
        cmp("sum(i,1,T,A_i)", RelOp::Le, "6"),
    ];
    let spec = spec_with(constraints);
    let objective = parse_obj("sum(A, A^2)");
    let p = lower::lower(&spec, &objective);
    assert!(p.unresolved.is_empty(), "unresolved: {:?}", p.unresolved);
    let o = maximize(&p);
    assert_valid(&o);
    let reference = exhaustive_items(&p).expect("exhaustive");
    assert_safe_bounds(&o, reference);
}

/// Spec pair 2: product-constraint problem lowered from a spec.
/// `1 <= N,M <= 50`, `N*M <= 200`, objective `N*M`.
#[test]
fn spec_derived_product_problem() {
    let constraints = vec![
        Constraint::And {
            items: vec![
                cmp("1", RelOp::Le, "N"),
                cmp("N", RelOp::Le, "50"),
                cmp("1", RelOp::Le, "M"),
                cmp("M", RelOp::Le, "50"),
            ],
            provenance: None,
        },
        cmp("N*M", RelOp::Le, "200"),
    ];
    let spec = spec_with(constraints);
    let objective = parse_obj("N*M");
    let p = lower::lower(&spec, &objective);
    assert!(p.unresolved.is_empty(), "unresolved: {:?}", p.unresolved);
    assert_eq!(p.products.len(), 1, "expected one product constraint");
    let o = maximize(&p);
    assert_valid(&o);
    let reference = exhaustive_scalars(&p).expect("exhaustive");
    assert_safe_bounds(&o, reference);
    assert!((reference - 200.0).abs() < 1e-9);
}

/// Uninterpreted constraints relax the domain: upper bounds stay safe
/// but lower bounds are suppressed.
#[test]
fn unresolved_constraints_suppress_lower() {
    let mut p = prob("x + y", vec![var("x", 1, 5), var("y", 1, 5)], None, vec![]);
    p.unresolved.push("Or constraint dropped".to_owned());
    let o = maximize(&p);
    assert_valid(&o);
    assert!(upper_of(&o).is_some());
    assert!(lower_of(&o).is_none(), "lower bound must be suppressed");
    assert!(matches!(
        o.result.coverage,
        ac_analysis::axes::Coverage::Partial { .. }
    ));
}

/// Timeout path: budget exhaustion must still return a safe upper bound
/// (live-node maximum), flagged as Timeout.
#[test]
fn budget_exhaustion_returns_safe_upper() {
    // Huge box, weakly-coupled objective: B&B cannot finish within the
    // node budget.
    let p = prob(
        "x*y*z",
        vec![var("x", 1, 400), var("y", 1, 400), var("z", 1, 400)],
        None,
        vec![],
    );
    let o = layer3::maximize_layer3(&p);
    if matches!(o.status, ac_max::result::LayerStatus::Timeout) {
        let Some(Bound::Real(u)) = o.upper else {
            panic!("timeout without upper bound");
        };
        // True max is 400^3 = 6.4e7; the safe bound must cover it.
        assert!(u >= 6.4e7 - 1e-3, "unsafe upper after timeout: {u}");
    }
    // If it finished anyway, bounds must still be safe.
    assert_valid(&maximize(&p));
}
