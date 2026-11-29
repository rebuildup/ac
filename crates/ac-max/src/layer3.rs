//! Layer 3: certified interval branch-and-bound over integer boxes
//! (spike Model B, design doc §8.1, §12.1).
//!
//! The search space is the integer box product of [`MaxProblem::variables`]
//! intersected with the monomial product constraints. Each node keeps a
//! per-variable integer range; the node upper bound is the interval
//! evaluation of the objective over those ranges, tightened by
//! log-space constraint propagation for product constraints whose
//! variables are all positive.
//!
//! Safety argument (the `Σx_i` <= S regression of spike §4.2 applies here
//! too): a node is discarded only when constraint propagation *proves*
//! infeasibility, and a branch is pruned only when its upper bound cannot
//! beat the incumbent lower bound. The reported upper bound is always the
//! maximum over the live frontier plus the incumbent — budget exhaustion
//! therefore degrades precision, never safety.
//!
//! Everything here is f64 interval arithmetic with outward margins, so
//! results are [`Bound::Real`] (Empirical), never sound claims
//! (ADR-0010 D-2).

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use crate::interval;
use crate::problem::{MaxProblem, ProductConstraint};
use crate::result::{Bound, LayerOutcome, LayerStatus};

/// Node-expansion budget for the B&B. Matches the spike's Model B scale
/// (tens of milliseconds on small boxes).
const NODE_BUDGET: usize = 100_000;
/// Incumbent candidate points are only generated for narrow searches.
const CORNER_CAP_VARS: usize = 8;

// ---------------------------------------------------------------------------
// Search-space construction
// ---------------------------------------------------------------------------

/// One variable column of the search space.
struct Column {
    name: String,
    lo: i128,
    hi: i128,
}

/// A product constraint preprocessed for log-space propagation.
///
/// `Σ terms[j].1 * ln(x_{terms[j].0}) <= ln_limit` over positive `x`.
struct LogConstraint {
    /// `(column index, exponent as f64)`.
    terms: Vec<(usize, f64)>,
    /// `ln(limit)`; the strict flag is relaxed (safe for upper bounds).
    ln_limit: f64,
}

/// Build the search columns and log constraints for `problem`.
///
/// `env` supplies fallback bounds (as f64) for variables referenced by
/// the objective or product constraints but missing from
/// [`MaxProblem::variables`]. Returns `None` when the domain cannot be
/// represented as integer boxes; an empty column list marks an empty
/// domain (a variable box with `lo > hi`).
fn build_columns(
    problem: &MaxProblem,
    env: &dyn Fn(&str) -> (f64, f64),
) -> Option<(Vec<Column>, Vec<LogConstraint>)> {
    let mut names: Vec<String> = problem.variables.iter().map(|v| v.name.clone()).collect();
    for t in &problem.objective.terms {
        for v in t.vars() {
            if !names.iter().any(|n| n == v) {
                names.push(v.to_owned());
            }
        }
    }
    for p in &problem.products {
        for v in p.factors.keys() {
            if !names.iter().any(|n| n == v) {
                names.push(v.clone());
            }
        }
    }

    let mut columns = Vec::with_capacity(names.len());
    for name in names {
        let (lo, hi) = if let Some(b) = problem.bounds_of(&name) {
            (b.lo, b.hi)
        } else {
            let (l, h) = env(&name);
            if !l.is_finite() || !h.is_finite() || l > h {
                return None;
            }
            // f64 bounds are real-valued; the integer box inside is
            // [ceil(l), floor(h)].
            (l.ceil() as i128, h.floor() as i128)
        };
        if lo > hi {
            return Some((Vec::new(), Vec::new())); // empty domain marker
        }
        columns.push(Column { name, lo, hi });
    }

    let index_of = |name: &str| columns.iter().position(|c| c.name == name);

    // Product constraints usable in log space (finite positive limit,
    // every involved column positive at the root) propagate; the rest
    // are still enforced at leaves.
    let mut log_cs = Vec::new();
    for p in &problem.products {
        if !(p.limit.is_finite() && p.limit > 0.0) {
            continue;
        }
        let mut terms = Vec::with_capacity(p.factors.len());
        let mut usable = true;
        for (v, e) in &p.factors {
            let Some(i) = index_of(v) else {
                usable = false;
                break;
            };
            if columns[i].lo < 1 {
                usable = false;
                break;
            }
            terms.push((i, *e as f64));
        }
        if usable {
            log_cs.push(LogConstraint {
                terms,
                ln_limit: p.limit.ln(),
            });
        }
    }
    Some((columns, log_cs))
}

// ---------------------------------------------------------------------------
// Constraint propagation (log space, positive variables only)
// ---------------------------------------------------------------------------

/// Tolerance for log-space feasibility comparisons. Only used to
/// *detect* infeasibility — a borderline node is kept, the safe
/// direction.
const LOG_TOL: f64 = 1e-9;

/// `ln` of the column bound selected by `use_hi`.
fn ln_at(ranges: &[(i128, i128)], i: usize, use_hi: bool) -> f64 {
    let (l, h) = ranges[i];
    ((if use_hi { h } else { l }) as f64).ln()
}

/// `floor(exp(y))` with an outward margin: the result is >= any integer
/// `x` satisfying `ln x <= y`, even under f64 error.
fn exp_floor_hi(y: f64) -> i128 {
    let v = y.exp();
    if !v.is_finite() {
        return i128::MAX;
    }
    (v * (1.0 + 1e-9) + 1e-9).floor() as i128
}

/// `ceil(exp(y))` with an outward (downward) margin.
fn exp_ceil_lo(y: f64) -> i128 {
    let v = y.exp();
    if !v.is_finite() {
        return i128::MIN;
    }
    (v * (1.0 - 1e-9) - 1e-9).ceil() as i128
}

/// Propagate product constraints over `ranges` (column-aligned).
/// Returns `false` when infeasibility is proven; `true` otherwise.
///
/// For `Σ e_j y_j <= ln P` with `y_j = ln x_j`, the per-variable
/// necessary condition is `e_v y_v <= ln P - rest_min` where
/// `rest_min` is the *minimum* of `Σ_{j≠v} e_j y_j` over the current
/// boxes — using the minimum keeps the implied bound valid for every
/// feasible point. Outward margins keep the relaxed real feasible set
/// inside the tightened boxes, so no feasible integer point is cut.
fn propagate(ranges: &mut [(i128, i128)], log_cs: &[LogConstraint]) -> bool {
    for _ in 0..8 {
        let mut changed = false;
        for lc in log_cs {
            // Skip constraints touching a non-positive column: log is
            // undefined there, so no propagation (still leaf-checked).
            if lc.terms.iter().any(|&(i, _)| ranges[i].0 < 1) {
                continue;
            }
            // Infeasibility probe: min possible LHS > ln limit.
            // min of e*y over [ln lo, ln hi] uses hi when e < 0.
            let mut min_lhs = 0.0;
            for &(i, e) in &lc.terms {
                min_lhs += e * ln_at(ranges, i, e < 0.0);
            }
            if min_lhs > lc.ln_limit + LOG_TOL * (1.0 + lc.ln_limit.abs()) {
                return false;
            }
            for (k, &(vi, ev)) in lc.terms.iter().enumerate() {
                // rest_min = min of sum_{j != v} e_j y_j.
                let mut rest_min = 0.0;
                for (j, &(wi, ew)) in lc.terms.iter().enumerate() {
                    if j != k {
                        rest_min += ew * ln_at(ranges, wi, ew < 0.0);
                    }
                }
                let bound = (lc.ln_limit - rest_min) / ev;
                let (l, h) = ranges[vi];
                if ev > 0.0 {
                    let nh = exp_floor_hi(bound).min(h);
                    if nh < h {
                        ranges[vi].1 = nh;
                        changed = true;
                    }
                } else {
                    let nl = exp_ceil_lo(bound).max(l);
                    if nl > l {
                        ranges[vi].0 = nl;
                        changed = true;
                    }
                }
            }
            if ranges.iter().any(|&(l, h)| l > h) {
                return false;
            }
        }
        if !changed {
            return true;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Leaf feasibility (exact-ish)
// ---------------------------------------------------------------------------

/// Feasibility of a full integer assignment against every product
/// constraint.
fn assignment_feasible(problem: &MaxProblem, get: &dyn Fn(&str) -> i128) -> bool {
    problem.products.iter().all(|p| constraint_holds(p, get))
}

/// `Π x^e <= limit` (or `<` when strict) for one constraint.
///
/// Prefers exact `i128` rational arithmetic (`num/den` vs an integral
/// limit). Falls back to a conservative f64 comparison that rejects
/// boundary cases rather than risk admitting an infeasible witness —
/// the "lower-bound inflation" failure mode of spike §4.2.
fn constraint_holds(p: &ProductConstraint, get: &dyn Fn(&str) -> i128) -> bool {
    let mut num = 1i128;
    let mut den = 1i128;
    let mut exact = true;
    for (v, e) in &p.factors {
        let x = get(v);
        if x == 0 && *e < 0 {
            return false; // 0^negative is undefined -> infeasible
        }
        let ae = e.unsigned_abs();
        let xp = u32::try_from(ae).ok().and_then(|u| x.checked_pow(u));
        let Some(xp) = xp else {
            exact = false;
            break;
        };
        let slot = if *e > 0 { &mut num } else { &mut den };
        if let Some(v) = slot.checked_mul(xp) {
            *slot = v;
        } else {
            exact = false;
            break;
        }
    }
    if exact {
        // den != 0: x == 0 with e < 0 returned early, and x^|e| == 0 only
        // for x == 0.
        debug_assert!(den != 0);
        if p.limit.fract() == 0.0 && p.limit.abs() < 9_007_199_254_740_992.0 {
            let k = p.limit as i128;
            if let Some(rhs) = k.checked_mul(den) {
                // num/den <= k  <=>  num <= k*den (den > 0), flipped
                // when den < 0. Strict comparisons stay strict.
                return if den > 0 {
                    if p.strict { num < rhs } else { num <= rhs }
                } else if p.strict {
                    num > rhs
                } else {
                    num >= rhs
                };
            }
        }
        // Non-integral or overflowing limit: conservative f64 compare.
        return f64_holds(num as f64 / den as f64, p);
    }
    // i128 overflow fallback: direct f64 product, conservative margin.
    let mut prod = 1.0f64;
    for (v, e) in &p.factors {
        let x = get(v);
        if x == 0 && *e < 0 {
            return false;
        }
        let ae = e.unsigned_abs();
        let Ok(u) = i32::try_from(ae) else {
            return false; // unverifiable exponent: reject the witness
        };
        prod *= (x as f64).powi(if *e > 0 { u } else { -u });
        if !prod.is_finite() {
            // +inf/NaN can never be verified feasible; -inf is below
            // every finite limit but we cannot bound the true value,
            // so reject as well.
            return false;
        }
    }
    f64_holds(prod, p)
}

/// Conservative f64 feasibility: requires the product to clear the
/// limit by a margin far above f64 evaluation error.
fn f64_holds(prod: f64, p: &ProductConstraint) -> bool {
    let margin = (prod.abs() + p.limit.abs() + 1.0) * 1e-9;
    if p.strict {
        prod < p.limit - margin
    } else {
        prod <= p.limit - margin
    }
}

// ---------------------------------------------------------------------------
// Branch and bound
// ---------------------------------------------------------------------------

/// Interval upper bound of the objective over `ranges`.
fn node_upper(problem: &MaxProblem, columns: &[Column], ranges: &[(i128, i128)]) -> f64 {
    let env = |name: &str| -> (f64, f64) {
        columns
            .iter()
            .zip(ranges.iter())
            .find(|(c, _)| c.name == name)
            .map_or((f64::NEG_INFINITY, f64::INFINITY), |(_, &(l, h))| {
                (l as f64, h as f64)
            })
    };
    interval::terms_interval(&problem.objective.terms, &env).hi
}

#[derive(Clone)]
struct Bn {
    ranges: Vec<(i128, i128)>,
    upper: f64,
}

impl PartialEq for Bn {
    fn eq(&self, o: &Self) -> bool {
        self.upper == o.upper
    }
}
impl Eq for Bn {}
impl PartialOrd for Bn {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Bn {
    fn cmp(&self, o: &Self) -> Ordering {
        self.upper.partial_cmp(&o.upper).unwrap_or(Ordering::Equal)
    }
}

struct SearchResult {
    /// Best feasible objective value found (f64, raw).
    best: f64,
    /// Assignment behind `best`, `(name, value)` pairs.
    witness: Option<Vec<(String, i128)>>,
    /// Live-frontier maximum upper bound at termination — always a safe
    /// upper bound on the true maximum.
    live_upper: f64,
    /// Whether the node budget was exhausted.
    exhausted: bool,
    /// Number of node expansions used.
    expanded: usize,
}

/// Evaluate a singleton assignment; updates the incumbent when feasible.
fn try_point(
    problem: &MaxProblem,
    columns: &[Column],
    point: &[(i128, i128)],
    best: &mut f64,
    witness: &mut Option<Vec<(String, i128)>>,
) {
    let assign: Vec<(String, i128)> = columns
        .iter()
        .zip(point.iter())
        .map(|(c, &(l, _))| (c.name.clone(), l))
        .collect();
    let get = |name: &str| -> i128 {
        assign
            .iter()
            .find(|(n, _)| n == name)
            .map_or(0, |(_, v)| *v)
    };
    if !assignment_feasible(problem, &get) {
        return;
    }
    let get_f = |name: &str| -> f64 { get(name) as f64 };
    let v: f64 = problem
        .objective
        .terms
        .iter()
        .map(|t| t.eval_f64(&get_f))
        .sum();
    if v > *best {
        *best = v;
        *witness = Some(assign);
    }
}

/// Branch-and-bound over the integer box product.
///
/// `budget` bounds node expansions. The returned `live_upper` is always
/// a safe upper bound: the maximum of the incumbent and every
/// unexplored node's interval bound.
fn search(
    problem: &MaxProblem,
    columns: &[Column],
    log_cs: &[LogConstraint],
    budget: usize,
) -> SearchResult {
    let n = columns.len();
    let root: Vec<(i128, i128)> = columns.iter().map(|c| (c.lo, c.hi)).collect();
    let mut ranges = root;
    if !propagate(&mut ranges, log_cs) {
        return SearchResult {
            best: f64::NEG_INFINITY,
            witness: None,
            live_upper: f64::NEG_INFINITY,
            exhausted: false,
            expanded: 0,
        };
    }

    let mut heap = BinaryHeap::new();
    heap.push(Bn {
        upper: interval::upper_margin(node_upper(problem, columns, &ranges)),
        ranges,
    });

    let mut best = f64::NEG_INFINITY;
    let mut witness: Option<Vec<(String, i128)>> = None;
    let mut expanded = 0usize;
    let mut exhausted = false;

    while let Some(node) = heap.pop() {
        if node.upper <= best {
            continue; // cannot improve; coverage bounded by `best`
        }

        // Incumbent heuristic: deterministic candidate points inside
        // the node (center, corners, per-variable extremes).
        if n <= CORNER_CAP_VARS {
            let mid: Vec<i128> = node.ranges.iter().map(|&(l, h)| l + (h - l) / 2).collect();
            let mut points: Vec<Vec<i128>> = vec![
                mid.clone(),
                node.ranges.iter().map(|&(l, _)| l).collect(),
                node.ranges.iter().map(|&(_, h)| h).collect(),
            ];
            for i in 0..n {
                for &v in &[node.ranges[i].0, node.ranges[i].1] {
                    let mut p = mid.clone();
                    p[i] = v;
                    points.push(p);
                }
            }
            for p in points {
                let pt: Vec<(i128, i128)> = p.iter().map(|&x| (x, x)).collect();
                let mut r = pt.clone();
                if propagate(&mut r, log_cs) {
                    try_point(problem, columns, &r, &mut best, &mut witness);
                }
            }
        }

        if node.ranges.iter().all(|&(l, h)| l == h) {
            if n > CORNER_CAP_VARS {
                try_point(problem, columns, &node.ranges, &mut best, &mut witness);
            }
            continue;
        }
        if expanded >= budget {
            heap.push(node);
            exhausted = true;
            break;
        }
        expanded += 1;

        // Split the widest column.
        let (vi, _) = node
            .ranges
            .iter()
            .enumerate()
            .max_by_key(|&(_, &(l, h))| h - l)
            .expect("non-leaf node has a non-singleton column");
        let (l, h) = node.ranges[vi];
        let mid = l + (h - l) / 2;
        for (nl, nh) in [(l, mid), (mid + 1, h)] {
            let mut r = node.ranges.clone();
            r[vi] = (nl, nh);
            if !propagate(&mut r, log_cs) {
                continue;
            }
            heap.push(Bn {
                upper: interval::upper_margin(node_upper(problem, columns, &r)),
                ranges: r,
            });
        }
    }

    let live_upper = heap.iter().map(|n| n.upper).fold(best, f64::max);
    SearchResult {
        best,
        witness,
        live_upper,
        exhausted,
        expanded,
    }
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Layer-3 maximization over the scalar box + product-constraint
/// fragment. Always returns an outcome (never `Option`): unsupported or
/// empty domains are reported through [`LayerStatus`].
#[must_use]
pub fn maximize_layer3(problem: &MaxProblem) -> LayerOutcome {
    let unsupported = |why: &str| LayerOutcome {
        upper: None,
        lower: None,
        witness: None,
        exact: false,
        status: LayerStatus::Unsupported(why.to_owned()),
        method: "layer3",
        detail: String::new(),
    };

    if !problem.objective.item_terms.is_empty() {
        return unsupported("item objectives are handled by layer1");
    }

    let env = |_: &str| (f64::NEG_INFINITY, f64::INFINITY);
    let Some((columns, log_cs)) = build_columns(problem, &env) else {
        return unsupported("variables lack finite integer bounds");
    };

    if columns.is_empty() {
        // Empty marker: a variable box had lo > hi.
        if problem.variables.iter().any(|b| b.lo > b.hi) {
            return LayerOutcome {
                upper: None,
                lower: None,
                witness: None,
                exact: false,
                status: LayerStatus::Empty,
                method: "layer3",
                detail: "empty variable box".to_owned(),
            };
        }
        // Constant objective over an empty variable set.
        let v: f64 = problem
            .objective
            .terms
            .iter()
            .map(|t| t.eval_f64(&|_| 0.0))
            .sum();
        let upper = if v.fract() == 0.0 && v.abs() < 9.0e15 {
            Bound::Int(v as i128)
        } else {
            Bound::Real(interval::upper_margin(v))
        };
        let lower = if v.fract() == 0.0 && v.abs() < 9.0e15 {
            Bound::Int(v as i128)
        } else {
            Bound::Real(interval::lower_margin(v))
        };
        return LayerOutcome {
            upper: Some(upper),
            lower: Some(lower),
            witness: Some(std::collections::BTreeMap::new()),
            exact: matches!(upper, Bound::Int(_)),
            status: LayerStatus::Solved,
            method: "layer3",
            detail: "constant objective".to_owned(),
        };
    }

    let res = search(problem, &columns, &log_cs, NODE_BUDGET);
    if !res.live_upper.is_finite() {
        return unsupported("objective bound is not finite");
    }

    let upper = Bound::Real(res.live_upper);
    let lower = if res.best.is_finite() {
        Some(Bound::Real(interval::lower_margin(res.best)))
    } else {
        None
    };
    let witness = res.witness.map(|assign| {
        assign
            .into_iter()
            .map(|(n, v)| (n, v.to_string()))
            .collect()
    });
    LayerOutcome {
        upper: Some(upper),
        lower,
        witness,
        exact: false,
        status: if res.exhausted {
            LayerStatus::Timeout
        } else {
            LayerStatus::Solved
        },
        method: "layer3",
        detail: format!("nodes={}", res.expanded) + if res.exhausted { " (budget)" } else { "" },
    }
}

/// Best feasible scalar assignment found within a bounded search —
/// used by layer 1 to construct lower-bound witnesses. Returns
/// `(assignment, objective_value)`; the assignment satisfies every
/// product constraint and every variable box.
#[must_use]
pub fn scalar_witness(
    problem: &MaxProblem,
    env: &dyn Fn(&str) -> (f64, f64),
) -> Option<(Vec<(String, i128)>, f64)> {
    let (columns, log_cs) = build_columns(problem, env)?;
    if columns.is_empty() {
        return None;
    }
    let res = search(problem, &columns, &log_cs, NODE_BUDGET / 4);
    res.witness.map(|w| (w, res.best))
}
