//! Layer 1: algebraic maximization over the sum fragment (spike Model A,
//! design doc §8.1, §12.1).
//!
//! For `T` identical integer items `x_i ∈ [a,b]` with `Σ x_i ≤ S`, each
//! per-item term is decomposed by curvature:
//!
//! - **constant / linear** parts fold into `c0·T` and `l·R`;
//! - **convex** parts are bounded by the water-filling vertex value
//!   `W(R)` — for convex `f` the maximum of `Σ f(x_i)` at fixed sum `R`
//!   is attained at the unique vertex allocation (`q` items at `b`, one
//!   interior item, rest at `a`);
//! - **concave** parts use the exact balanced allocation for fixed `R`
//!   when enumerating, else a certified univariate maximum;
//! - **unclassified** atoms fall back to `T · max_x U(x)` via interval
//!   branch-and-bound.
//!
//! `W(R) + l·R` is convex in `R`, so its maximum over the feasible sum
//! range sits at an endpoint; when the `(T, R)` enumeration budget
//! allows, every integer `R` is evaluated anyway as a guard against
//! f64/edge-case surprises — each candidate is itself a valid bound.
//!
//! Exact path: when every term is an integer-coefficient non-negative
//! power monomial and all magnitudes stay below 2^53, f64 evaluation is
//! exact integer arithmetic and the result is reported as a sound
//! integer bound. Anything else carries the empirical margin.

use std::collections::BTreeMap;

use crate::cost::{Factor, Term};
use crate::interval;
use crate::problem::MaxProblem;
use crate::result::{Bound, LayerOutcome, LayerStatus};

/// Node budget for the `(T, R)` enumeration.
const ENUM_BUDGET: u128 = 2_000_000;
/// Node budget for univariate maximization subproblems.
const UNIVARIATE_BUDGET: usize = 4_000;
/// T-range cap for full enumeration; larger ranges use per-T fallbacks.
const T_ENUM_CAP: i128 = 100_000;

// ---------------------------------------------------------------------------
// Curvature decomposition
// ---------------------------------------------------------------------------

/// Base curvature of an atom before the coefficient sign is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtomKind {
    /// `x`
    Linear,
    /// Convex on the item domain.
    Convex,
    /// Concave on the item domain.
    Concave,
    /// Outside the classified fragment.
    Unclassified,
}

/// Per-item term partition.
#[derive(Default)]
struct Decomp {
    /// Per-item constant contribution.
    c0: f64,
    /// Linear coefficient `l` (total of `c·x` terms).
    l: f64,
    /// Convex-effective terms.
    convex: Vec<Term>,
    /// Concave-effective terms.
    concave: Vec<Term>,
    /// Unclassified terms.
    uncl: Vec<Term>,
}

/// Classify the factor multiset of a univariate term on `[a, b]`.
fn atom_kind(t: &Term, a: i128, b: i128) -> AtomKind {
    let fs = &t.factors;
    if fs.is_empty() {
        return AtomKind::Unclassified; // handled as constant earlier
    }
    if fs.len() == 1 {
        return match &fs[0] {
            Factor::Pow { exp: 1, .. } => AtomKind::Linear,
            Factor::Pow { exp: 2, .. } => AtomKind::Convex,
            Factor::Pow { exp: 3, .. } => {
                if a >= 0 {
                    AtomKind::Convex
                } else if b <= 0 {
                    AtomKind::Concave
                } else {
                    AtomKind::Unclassified
                }
            }
            Factor::Sqrt { .. } | Factor::Log2 { .. } => AtomKind::Concave, // domain-checked below
            Factor::Pow { .. } => AtomKind::Unclassified,
        };
    }
    if fs.len() == 2 {
        let is_xlog2 = fs.iter().any(|f| matches!(f, Factor::Log2 { .. }))
            && fs.iter().any(|f| matches!(f, Factor::Pow { exp: 1, .. }));
        if is_xlog2 {
            return AtomKind::Convex; // x·log2(x) convex for x > 0
        }
    }
    AtomKind::Unclassified
}

/// Validate atom domains over `[a, b]`; `Err` means the objective is
/// undefined on part of the item domain.
fn check_item_domains(terms: &[Term], a: i128, b: i128) -> Result<(), String> {
    for t in terms {
        for f in &t.factors {
            match f {
                Factor::Sqrt { .. } if a < 0 => {
                    return Err("sqrt() over negative item values".to_owned());
                }
                Factor::Log2 { .. } if a < 1 => {
                    return Err("log2() over non-positive item values".to_owned());
                }
                Factor::Pow { exp, .. } if *exp < 0 && a <= 0 && b >= 0 => {
                    return Err("negative power over an item domain containing 0".to_owned());
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Decompose item terms into curvature classes on `[a, b]`.
fn decompose(terms: &[Term], a: i128, b: i128) -> Decomp {
    let mut d = Decomp::default();
    for t in terms {
        if t.factors.is_empty() {
            d.c0 += t.coeff;
            continue;
        }
        if t.coeff == 0.0 {
            continue;
        }
        let kind = atom_kind(t, a, b);
        if kind == AtomKind::Linear {
            d.l += t.coeff;
            continue;
        }
        let pos = t.coeff > 0.0;
        let effective = match kind {
            AtomKind::Convex => pos,
            AtomKind::Concave => !pos,
            _ => {
                d.uncl.push(t.clone());
                continue;
            }
        };
        // effective == true -> convex part; false -> concave part.
        // (Linear already handled; Unclassified pushed above.)
        let target = if effective {
            &mut d.convex
        } else {
            &mut d.concave
        };
        // Linear atoms never reach here; Convex-kind with negative coeff
        // becomes concave and vice versa.
        target.push(t.clone());
    }
    d
}

// ---------------------------------------------------------------------------
// Exact-path eligibility
// ---------------------------------------------------------------------------

/// Whether every term stays inside exact integer arithmetic.
fn all_exact(terms: &[Term]) -> bool {
    terms
        .iter()
        .all(|t| t.coeff_i128().is_some() && t.is_exact_fragment())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn floor_div(a: i128, b: i128) -> i128 {
    debug_assert!(b != 0);
    let q = a / b;
    let r = a % b;
    // Floor for either sign of b: the truncated quotient is one too high
    // exactly when the remainder pushes the true quotient below it.
    if r != 0 && (r < 0) == (b > 0) {
        q - 1
    } else {
        q
    }
}

fn ceil_div(a: i128, b: i128) -> i128 {
    -floor_div(-a, b)
}

/// Evaluate a term list at integer `x` (f64; exact when inputs are
/// safe-range integers — verified by the magnitude check).
fn eval_at(terms: &[Term], var: &str, x: i128) -> f64 {
    let xf = x as f64;
    terms
        .iter()
        .map(|t| t.eval_f64(&|v| if v == var { xf } else { f64::NAN }))
        .sum()
}

/// Water-filling value `W(r)`: max of `Σ f(x_i)` over `T` items in
/// `[a,b]` with `Σ x_i = r`, for convex `f` (sum of `terms`).
fn water_filling(terms: &[Term], var: &str, t: i128, r: i128, a: i128, b: i128) -> f64 {
    let d = b - a;
    if d == 0 {
        return t as f64 * eval_at(terms, var, a);
    }
    let excess = r - t * a;
    debug_assert!(excess >= 0 && excess <= t * d);
    let q = excess / d;
    let rem = excess % d;
    let fa = eval_at(terms, var, a);
    let fb = eval_at(terms, var, b);
    let mut w = q as f64 * fb + (t - q) as f64 * fa;
    if rem > 0 {
        w += eval_at(terms, var, a + rem) - fa;
    }
    w
}

/// Balanced-allocation value for concave `g`: max of `Σ g(x_i)` at fixed
/// sum `r` is attained by items differing by at most one.
fn balanced(terms: &[Term], var: &str, t: i128, r: i128) -> f64 {
    let m = r.div_euclid(t);
    let s = r.rem_euclid(t);
    // s items at m+1, T-s items at m.
    s as f64 * eval_at(terms, var, m + 1) + (t - s) as f64 * eval_at(terms, var, m)
}

/// Tighten `[a,b]` using the sum bound: `x_i <= S - (T-1)·a` and
/// `x_i >= S - (T-1)·b` for the worst-case count.
fn tighten_items(a: i128, b: i128, s: i128, count_lo: i128, count_hi: i128) -> (i128, i128) {
    let mut lo = a;
    let mut hi = b;
    // x_i <= S - (T-1)·a_other where others >= a: loosest at smallest T
    // when a > 0, at largest T when a < 0.
    let t_for_hi = if a > 0 { count_lo } else { count_hi };
    if let Some(v) = s.checked_sub((t_for_hi - 1).saturating_mul(a)) {
        hi = hi.min(v);
    }
    // x_i >= S - (T-1)·b: loosest symmetric.
    let t_for_lo = if b > 0 { count_hi } else { count_lo };
    if let Some(v) = s.checked_sub((t_for_lo - 1).saturating_mul(b)) {
        lo = lo.max(v);
    }
    (lo, hi)
}

// ---------------------------------------------------------------------------
// Main entry
// ---------------------------------------------------------------------------

/// Layer-1 maximization over the sum fragment plus independent scalar
/// term bounds.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn maximize_layer1(problem: &MaxProblem) -> LayerOutcome {
    let unsupported = |why: &str| LayerOutcome {
        upper: None,
        lower: None,
        witness: None,
        exact: false,
        status: LayerStatus::Unsupported(why.to_owned()),
        method: "layer1",
        detail: String::new(),
    };

    let Some(group) = &problem.items else {
        return unsupported("no sum group");
    };

    // Objective item families: only the group's variable is supported.
    for key in problem.objective.item_terms.keys() {
        if key != &group.item_var {
            return unsupported(&format!("item family {key:?} has no sum group"));
        }
    }
    let item_terms = problem
        .objective
        .item_terms
        .get(&group.item_var)
        .cloned()
        .unwrap_or_default();

    let (mut a, mut b) = (group.item_lo, group.item_hi);
    if a > b {
        return LayerOutcome {
            upper: None,
            lower: None,
            witness: None,
            exact: false,
            status: LayerStatus::Empty,
            method: "layer1",
            detail: "empty item box".to_owned(),
        };
    }
    let s_eff = if group.sum_strict {
        match group.sum_bound.checked_sub(1) {
            Some(v) => v,
            None => return unsupported("sum bound overflow"),
        }
    } else {
        group.sum_bound
    };

    if let Err(why) = check_item_domains(&item_terms, a, b) {
        return unsupported(&why);
    }

    // Scalar terms: every referenced variable must be bounded.
    let scalar_vars: Vec<String> = {
        let mut v: Vec<String> = problem
            .objective
            .terms
            .iter()
            .flat_map(|t| t.vars().map(str::to_owned))
            .collect();
        v.sort();
        v.dedup();
        v
    };
    for v in &scalar_vars {
        if problem.bounds_of(v).is_none() {
            return unsupported(&format!("scalar variable {v:?} is unbounded"));
        }
    }
    // Scalar domain check for transcendental factors.
    for t in &problem.objective.terms {
        for f in &t.factors {
            let ok = match f {
                Factor::Sqrt { .. } => problem.bounds_of(f.var()).is_some_and(|b| b.lo >= 0),
                Factor::Log2 { .. } => problem.bounds_of(f.var()).is_some_and(|b| b.lo >= 1),
                Factor::Pow { exp, .. } if *exp < 0 => problem
                    .bounds_of(f.var())
                    .is_some_and(|b| b.lo > 0 || b.hi < 0),
                Factor::Pow { .. } => true,
            };
            if !ok {
                return unsupported(&format!(
                    "factor {:?} domain violated by bounds of {:?}",
                    f.key(),
                    f.var()
                ));
            }
        }
    }

    // Tighten item bounds via the sum constraint.
    (a, b) = tighten_items(
        a,
        b,
        s_eff,
        group.count_lo.max(1),
        group.count_hi.max(group.count_lo.max(1)),
    );
    if a > b {
        return LayerOutcome {
            upper: None,
            lower: None,
            witness: None,
            exact: false,
            status: LayerStatus::Empty,
            method: "layer1",
            detail: "tightened item box is empty".to_owned(),
        };
    }

    // Decompose per-item objective.
    let decomp = decompose(&item_terms, a, b);

    // Exact-path eligibility: integer-coefficient non-negative power
    // terms only, no unclassified atoms, magnitudes below 2^53.
    let item_exact = all_exact(&item_terms)
        && decomp.uncl.is_empty()
        && decomp.convex.iter().chain(&decomp.concave).all(|t| {
            t.factors
                .iter()
                .all(|f| matches!(f, Factor::Pow { exp, .. } if *exp >= 0 && *exp <= 3))
        });
    let scalar_exact = all_exact(&problem.objective.terms);

    // Feasible T range on the tightened domain.
    let (t_lo, t_hi) = feasible_t_range(a, b, s_eff, group.count_lo, group.count_hi);
    if t_lo > t_hi {
        return LayerOutcome {
            upper: None,
            lower: None,
            witness: None,
            exact: false,
            status: LayerStatus::Empty,
            method: "layer1",
            detail: "no feasible item count".to_owned(),
        };
    }

    // ---- Scalar part (independent relaxation) ----
    let scalar_env = |name: &str| -> (f64, f64) {
        problem
            .bounds_of(name)
            .map_or((f64::NEG_INFINITY, f64::INFINITY), |b| {
                (b.lo as f64, b.hi as f64)
            })
    };
    let scalar_upper_f = interval::terms_interval(&problem.objective.terms, &scalar_env).hi;
    if !scalar_upper_f.is_finite() {
        return unsupported("scalar objective unbounded over variable boxes");
    }
    let scalar_upper = if scalar_exact {
        // Interval endpoints are integers here; verified integral below.
        scalar_upper_f
    } else {
        scalar_upper_f
    };

    // ---- Item part ----
    let var = group.item_var.as_str();
    let t_count = t_hi - t_lo + 1;
    let mut detail = String::new();
    let mut timed_out = false;

    // Lazily-computed fallback bounds.
    let mut uncl_max: Option<f64> = None;
    let mut concave_max: Option<f64> = None;
    let mut convex_max: Option<f64> = None;
    let mut all_max: Option<f64> = None;

    let get_uncl_max = |cache: &mut Option<f64>| -> f64 {
        *cache.get_or_insert_with(|| {
            interval::univariate_max(&decomp.uncl, var, a, b, UNIVARIATE_BUDGET)
        })
    };
    let get_concave_max = |cache: &mut Option<f64>| -> f64 {
        *cache.get_or_insert_with(|| {
            interval::univariate_max_real(
                &decomp.concave,
                var,
                a as f64,
                b as f64,
                UNIVARIATE_BUDGET,
            )
        })
    };
    let get_convex_max = |cache: &mut Option<f64>| -> f64 {
        *cache.get_or_insert_with(|| {
            interval::univariate_max_real(
                &decomp.convex,
                var,
                a as f64,
                b as f64,
                UNIVARIATE_BUDGET,
            )
        })
    };
    let get_all_max = |cache: &mut Option<f64>| -> f64 {
        *cache.get_or_insert_with(|| {
            interval::univariate_max_real(&item_terms, var, a as f64, b as f64, UNIVARIATE_BUDGET)
        })
    };

    let mut u_items = f64::NEG_INFINITY;

    // Global fallback when even the T loop is too large.
    if t_count > T_ENUM_CAP {
        let m = get_all_max(&mut all_max);
        if !m.is_finite() {
            return unsupported("item objective unbounded over item box");
        }
        u_items = t_hi as f64 * m;
        detail.push_str("T-range fallback (per-item max)");
    } else {
        let m_uncl = if decomp.uncl.is_empty() {
            0.0
        } else {
            get_uncl_max(&mut uncl_max)
        };
        let m_concave = if decomp.concave.is_empty() {
            0.0
        } else {
            get_concave_max(&mut concave_max)
        };
        let m_convex = if decomp.convex.is_empty() {
            0.0
        } else {
            get_convex_max(&mut convex_max)
        };

        let mut evals: u128 = 0;
        'outer: for t in t_lo..=t_hi {
            let r_lo = t * a;
            let r_hi = s_eff.min(t * b);
            if r_lo > r_hi {
                continue;
            }
            let r_span = (r_hi - r_lo + 1) as u128;
            let full_enum = evals + r_span <= ENUM_BUDGET;
            if !full_enum {
                // Endpoint + convexity-safe fallback for this T.
                let mut best = f64::NEG_INFINITY;
                for &r in &[r_lo, r_hi] {
                    let v = water_filling(&decomp.convex, var, t, r, a, b)
                        + decomp.l * r as f64
                        + decomp.c0 * t as f64
                        + t as f64 * m_concave
                        + t as f64 * m_uncl;
                    best = best.max(v);
                }
                // Independent safe fallback: convex part <= T*max f_c.
                let lin_max = if decomp.l >= 0.0 {
                    decomp.l * r_hi as f64
                } else {
                    decomp.l * r_lo as f64
                };
                let safe = t as f64 * m_convex
                    + lin_max
                    + decomp.c0 * t as f64
                    + t as f64 * m_concave
                    + t as f64 * m_uncl;
                u_items = u_items.max(best.min(safe));
                evals += 2;
                continue;
            }
            for r in r_lo..=r_hi {
                let concave_part = if decomp.concave.is_empty() {
                    0.0
                } else {
                    balanced(&decomp.concave, var, t, r)
                };
                let v = water_filling(&decomp.convex, var, t, r, a, b)
                    + decomp.l * r as f64
                    + decomp.c0 * t as f64
                    + concave_part
                    + t as f64 * m_uncl;
                u_items = u_items.max(v);
                evals += 1;
                if evals > ENUM_BUDGET {
                    timed_out = true;
                    break 'outer;
                }
            }
        }
        if timed_out {
            detail.push_str("R-enumeration budget exhausted; remaining T used endpoint bounds");
        }
    }

    if !u_items.is_finite() {
        return unsupported("item objective unbounded");
    }

    let upper_f = u_items + scalar_upper;

    // ---- Exact-path check ----
    // f64 ops on safe-range integers are exact; verify integrality and
    // magnitude before claiming a sound integer bound.
    let magnitude_ok = {
        // Conservative magnitude probe: per-item |f| max * count + scalar.
        let m_item =
            interval::univariate_max_real(&item_terms, var, a as f64, b as f64, UNIVARIATE_BUDGET)
                .abs()
                + interval::univariate_max_real(
                    &item_terms
                        .iter()
                        .map(|t| Term {
                            coeff: -t.coeff,
                            factors: t.factors.clone(),
                        })
                        .collect::<Vec<_>>(),
                    var,
                    a as f64,
                    b as f64,
                    UNIVARIATE_BUDGET,
                )
                .abs();
        let m_scalar: f64 = problem
            .objective
            .terms
            .iter()
            .map(|t| interval::term_abs_bound(t, &scalar_env))
            .sum();
        let total = t_hi as f64 * m_item.max(0.0) + m_scalar + decomp.l.abs() * s_eff.abs() as f64;
        total < 9.0e15
    };
    let exact = item_exact && scalar_exact && magnitude_ok && decomp.uncl.is_empty();

    let upper = if exact {
        if upper_f.fract() == 0.0 && upper_f.abs() < 9.0e15 {
            Some(Bound::Int(upper_f as i128))
        } else {
            // Should not happen; downgrade honestly.
            Some(Bound::Real(interval::upper_margin(upper_f)))
        }
    } else {
        Some(Bound::Real(interval::upper_margin(upper_f)))
    };

    // ---- Lower bound: feasible witness search ----
    let (lower, witness) = lower_bound_layer1(
        problem,
        group,
        a,
        b,
        s_eff,
        t_lo,
        t_hi,
        &item_terms,
        var,
        &decomp,
        scalar_upper_f,
        &scalar_env,
    );

    let status = if timed_out {
        LayerStatus::Timeout
    } else {
        LayerStatus::Solved
    };

    LayerOutcome {
        upper,
        lower,
        witness,
        exact,
        status,
        method: "layer1",
        detail,
    }
}

/// Feasible item counts `T` with `T·a <= S_eff` on `[a,b]`.
fn feasible_t_range(a: i128, b: i128, s: i128, c_lo: i128, c_hi: i128) -> (i128, i128) {
    let _ = b;
    let mut lo = c_lo.max(1);
    let mut hi = c_hi.max(lo);
    match a.cmp(&0) {
        std::cmp::Ordering::Greater => {
            // T·a <= S  <=>  T <= floor(S/a)
            hi = hi.min(floor_div(s, a));
        }
        std::cmp::Ordering::Equal => {
            if s < 0 {
                return (1, 0); // infeasible
            }
        }
        std::cmp::Ordering::Less => {
            // T·a <= S  <=>  T >= ceil(S/a)
            lo = lo.max(ceil_div(s, a));
        }
    }
    // Verify boundary feasibility: min sum T·a <= S.
    while lo <= hi && lo.saturating_mul(a) > s {
        lo += 1;
    }
    while hi >= lo && hi.saturating_mul(a) > s {
        hi -= 1;
    }
    (lo, hi)
}

/// Construct feasible lower-bound candidates.
#[allow(clippy::too_many_arguments)]
fn lower_bound_layer1(
    problem: &MaxProblem,
    group: &crate::problem::SumGroup,
    a: i128,
    b: i128,
    s_eff: i128,
    t_lo: i128,
    t_hi: i128,
    item_terms: &[Term],
    var: &str,
    decomp: &Decomp,
    _scalar_upper_f: f64,
    scalar_env: &dyn Fn(&str) -> (f64, f64),
) -> (
    Option<crate::result::Bound>,
    Option<BTreeMap<String, String>>,
) {
    let _ = group;
    // Scalar feasible point: needed only when scalar terms/products exist.
    let scalar_needed = !problem.objective.terms.is_empty() || !problem.products.is_empty();
    let scalar_point = if scalar_needed {
        crate::layer3::scalar_witness(problem, &scalar_env)
    } else {
        // No scalar content: value is the constant part only.
        let c: f64 = problem
            .objective
            .terms
            .iter()
            .filter(|t| t.factors.is_empty())
            .map(|t| t.coeff)
            .sum();
        Some((vec![], c))
    };
    let Some((scalar_assign, scalar_val)) = scalar_point else {
        return (None, None);
    };

    // Sample T values: all when small, otherwise a spread.
    let t_count = t_hi - t_lo + 1;
    let mut ts: Vec<i128> = Vec::new();
    if t_count <= 2_000 {
        ts.extend(t_lo..=t_hi);
    } else {
        let n = 400i128;
        for i in 0..=n {
            ts.push(t_lo + (t_hi - t_lo) * i / n);
        }
        ts.push(t_lo);
        ts.push(t_hi);
        ts.sort_unstable();
        ts.dedup();
    }

    let full_f = |x: i128| -> f64 { eval_at(item_terms, var, x) };

    let mut best = f64::NEG_INFINITY;
    let mut best_desc: Option<(i128, i128, String)> = None;

    for &t in &ts {
        let r_lo = t * a;
        let r_hi = s_eff.min(t * b);
        if r_lo > r_hi {
            continue;
        }
        // Candidate sums: endpoints + the r maximizing convex+linear part.
        let mut rs = vec![r_lo, r_hi];
        // argmax of W(t,r)+l·r over endpoints (convex -> endpoint max).
        let wl = water_filling(&decomp.convex, var, t, r_lo, a, b) + decomp.l * r_lo as f64;
        let wh = water_filling(&decomp.convex, var, t, r_hi, a, b) + decomp.l * r_hi as f64;
        let _ = (wl, wh);
        rs.push((r_lo + r_hi) / 2);
        for &r in &rs {
            // Water-filling allocation (convex-optimal vertex).
            let d = b - a;
            if d == 0 {
                let v = t as f64 * full_f(a) + scalar_val;
                if v > best {
                    best = v;
                    best_desc = Some((t, r, format!("{t} items all at {a}")));
                }
                continue;
            }
            let excess = r - t * a;
            let q = excess / d;
            let rem = excess % d;
            let interior = i128::from(rem > 0);
            let at_a = t - q - interior;
            let v = q as f64 * full_f(b)
                + if rem > 0 { full_f(a + rem) } else { 0.0 }
                + at_a as f64 * full_f(a)
                + scalar_val;
            if v > best {
                best = v;
                best_desc = Some((t, r, format!("q={q}@b={b}, rem={rem}@mid, {at_a}@a={a}")));
            }
            // Balanced allocation (concave-friendly).
            let m = r.div_euclid(t);
            let s = r.rem_euclid(t);
            if m >= a && m < b {
                let v = s as f64 * full_f(m + 1) + (t - s) as f64 * full_f(m) + scalar_val;
                if v > best {
                    best = v;
                    best_desc = Some((t, r, format!("balanced m={m}, s={s}")));
                }
            }
        }
    }

    if best == f64::NEG_INFINITY {
        return (None, None);
    }

    // Exact-path check for the lower bound too.
    let item_exact = all_exact(item_terms);
    let scalar_exact = all_exact(&problem.objective.terms);
    let lower = if item_exact && scalar_exact && best.fract() == 0.0 && best.abs() < 9.0e15 {
        Some(Bound::Int(best as i128))
    } else {
        Some(Bound::Real(interval::lower_margin(best)))
    };

    let mut witness = BTreeMap::new();
    if let Some((t, r, alloc)) = best_desc {
        witness.insert("T".to_owned(), t.to_string());
        witness.insert("R".to_owned(), r.to_string());
        witness.insert("allocation".to_owned(), alloc);
    }
    for (name, val) in &scalar_assign {
        witness.insert(name.clone(), val.to_string());
    }
    (lower, Some(witness))
}
