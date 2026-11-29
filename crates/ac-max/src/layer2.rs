//! Layer 2: exact vertex enumeration in log space (spike `lp2`,
//! design doc §8.1, §12.1).
//!
//! Applicable fragment only: the objective is a **single monomial**
//! `coeff * Π x_j^{e_j}` and every variable is a positive integer
//! (`lo >= 1`). With `y_j = ln x_j` the objective becomes linear and
//! each product constraint `Π x_j^{e_j} <= P` becomes a linear
//! inequality `Σ e_j y_j <= ln P`; box bounds become interval bounds
//! on `y`. The LP optimum over this polytope is attained at a vertex,
//! so enumerating all `n`-subsets of the `2n + m` bounding
//! inequalities and solving the resulting linear systems yields the
//! real optimum — an upper bound on the integer maximum because the
//! integer domain is a subset of the real relaxation.
//!
//! Strict product constraints are relaxed to `<=` (safe for an upper
//! bound). Non-positive-limit constraints make the domain empty *when
//! all involved variables are positive*; otherwise the constraint is
//! outside this layer's fragment and the layer declines (`None`).
//!
//! All arithmetic is f64, so results are [`Bound::Real`] (Empirical),
//! never sound claims (ADR-0010 D-2).

use crate::cost::Factor;
use crate::interval;
use crate::problem::MaxProblem;
use crate::result::{Bound, LayerOutcome, LayerStatus};

/// Maximum LP dimension handled by vertex enumeration.
const MAX_DIM: usize = 6;
/// Maximum number of basic solutions enumerated.
const MAX_VERTICES: usize = 300_000;
/// Feasibility tolerance on constraint residuals (relative-ish).
const FEAS_TOL: f64 = 1e-7;

/// One linear inequality `a·y <= b` in log space.
struct Ineq {
    a: Vec<f64>,
    b: f64,
}

/// Solve `A y = b` by Gaussian elimination with partial pivoting.
/// `a` is `n` rows of `n` coefficients (row-major), `b` the rhs.
/// Returns `None` when the system is (numerically) singular.
fn solve_linear(a: &[Vec<f64>], b: &[f64]) -> Option<Vec<f64>> {
    let n = b.len();
    let mut m: Vec<Vec<f64>> = a.to_vec();
    let mut rhs = b.to_vec();
    for col in 0..n {
        // Partial pivot.
        let mut piv = col;
        for r in col + 1..n {
            if m[r][col].abs() > m[piv][col].abs() {
                piv = r;
            }
        }
        if m[piv][col].abs() < 1e-12 {
            return None;
        }
        m.swap(col, piv);
        rhs.swap(col, piv);
        let d = m[col][col];
        for r in 0..n {
            if r == col {
                continue;
            }
            let f = m[r][col] / d;
            if f == 0.0 {
                continue;
            }
            for c in col..n {
                m[r][c] -= f * m[col][c];
            }
            rhs[r] -= f * rhs[col];
        }
    }
    let mut y = vec![0.0; n];
    for i in 0..n {
        y[i] = rhs[i] / m[i][i];
    }
    Some(y)
}

/// Iterator over `k`-subsets of `0..n` in lexicographic order.
struct Combos {
    n: usize,
    k: usize,
    idx: Vec<usize>,
    done: bool,
}

impl Combos {
    fn new(n: usize, k: usize) -> Self {
        Self {
            n,
            k,
            idx: (0..k).collect(),
            done: k > n,
        }
    }
}

impl Iterator for Combos {
    type Item = Vec<usize>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let out = self.idx.clone();
        // Advance to next combination.
        let mut i = self.k;
        loop {
            if i == 0 {
                self.done = true;
                break;
            }
            i -= 1;
            if self.idx[i] < self.n - self.k + i {
                self.idx[i] += 1;
                for j in i + 1..self.k {
                    self.idx[j] = self.idx[j - 1] + 1;
                }
                break;
            }
        }
        Some(out)
    }
}

/// Layer-2 maximization. Returns `None` when the problem is outside
/// the monomial-objective / positive-integer fragment; returns
/// `Some(outcome)` otherwise (including `Empty` and `Unsupported`).
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn maximize_layer2(problem: &MaxProblem) -> Option<LayerOutcome> {
    if !problem.objective.item_terms.is_empty() || problem.objective.terms.len() != 1 {
        return None;
    }
    let term = &problem.objective.terms[0];
    if !term.coeff.is_finite() || term.coeff == 0.0 {
        return None;
    }
    // Objective must be a pure monomial over positive bounded integers.
    let mut obj_exps: Vec<(String, f64)> = Vec::new();
    for f in &term.factors {
        let Factor::Pow { var, exp } = f else {
            return None;
        };
        obj_exps.push((var.clone(), *exp as f64));
    }
    if obj_exps.is_empty() {
        // Constant objective — layer 3 handles it; stay out.
        return None;
    }

    // Variable set: objective vars plus every product-constraint var.
    let mut names: Vec<String> = obj_exps.iter().map(|(v, _)| v.clone()).collect();
    for p in &problem.products {
        for v in p.factors.keys() {
            if !names.iter().any(|n| n == v) {
                names.push(v.clone());
            }
        }
    }
    names.sort();
    names.dedup();

    let n = names.len();
    if n == 0 || n > MAX_DIM {
        return None;
    }

    // Bounds: every variable needs a finite positive integer box.
    let mut lo = Vec::with_capacity(n);
    let mut hi = Vec::with_capacity(n);
    for name in &names {
        let b = problem.bounds_of(name)?;
        if b.lo < 1 || b.hi > i64::MAX as i128 || b.hi < b.lo {
            return None;
        }
        lo.push((b.lo as f64).ln());
        hi.push((b.hi as f64).ln());
    }

    // Linear inequalities in y-space.
    let mut ineqs: Vec<Ineq> = Vec::with_capacity(2 * n);
    for j in 0..n {
        let mut a = vec![0.0; n];
        a[j] = 1.0;
        ineqs.push(Ineq {
            a: a.clone(),
            b: hi[j],
        });
        a[j] = -1.0;
        ineqs.push(Ineq { a, b: -lo[j] });
    }
    let mut dropped = 0usize;
    for p in &problem.products {
        // Only constraints whose variables are all in the model and
        // positive are usable; others enlarge the domain (safe) but are
        // counted as dropped.
        if !(p.limit.is_finite() && p.limit > 0.0) {
            if p.limit.is_finite() && p.limit <= 0.0 {
                // Positive variables => product > 0 > =< limit:
                // infeasible only if every factor exponent... the
                // product of positive powers is always > 0, so a
                // non-positive limit makes the domain empty.
                return Some(LayerOutcome {
                    upper: None,
                    lower: None,
                    witness: None,
                    exact: false,
                    status: LayerStatus::Empty,
                    method: "layer2",
                    detail: "non-positive product limit over positive variables".to_owned(),
                });
            }
            dropped += 1;
            continue;
        }
        let mut a = vec![0.0; n];
        let mut ok = true;
        for (v, e) in &p.factors {
            let Some(j) = names.iter().position(|nm| nm == v) else {
                ok = false;
                break;
            };
            a[j] += *e as f64;
        }
        if !ok {
            dropped += 1;
            continue;
        }
        ineqs.push(Ineq { a, b: p.limit.ln() });
    }

    let k = ineqs.len();
    let combos = kusize_comb(k, n);
    if combos > MAX_VERTICES {
        return None;
    }

    // Objective direction in y-space: d_j = sign(coeff) * e_j, where
    // e_j is the objective exponent of variable j (0 when absent).
    let s = if term.coeff > 0.0 { 1.0 } else { -1.0 };
    let mut d = vec![0.0; n];
    for (v, e) in &obj_exps {
        if let Some(j) = names.iter().position(|nm| nm == v) {
            d[j] += s * e;
        }
    }

    let feasible = |y: &[f64]| -> bool {
        ineqs.iter().all(|in_| {
            let lhs: f64 = in_.a.iter().zip(y.iter()).map(|(a, y)| a * y).sum();
            lhs <= in_.b + FEAS_TOL * (1.0 + in_.b.abs())
        })
    };

    let mut best: Option<f64> = None;
    let mut enumerated = 0usize;
    for combo in Combos::new(k, n) {
        enumerated += 1;
        if enumerated > MAX_VERTICES {
            return None;
        }
        let a: Vec<Vec<f64>> = combo.iter().map(|&i| ineqs[i].a.clone()).collect();
        let b: Vec<f64> = combo.iter().map(|&i| ineqs[i].b).collect();
        let Some(y) = solve_linear(&a, &b) else {
            continue;
        };
        if !feasible(&y) {
            continue;
        }
        let val: f64 = d.iter().zip(y.iter()).map(|(d, y)| d * y).sum();
        if best.is_none_or(|b| val > b) {
            best = Some(val);
        }
    }

    let Some(opt) = best else {
        // No feasible vertex: the real relaxation is empty, hence the
        // integer domain is empty too.
        return Some(LayerOutcome {
            upper: None,
            lower: None,
            witness: None,
            exact: false,
            status: LayerStatus::Empty,
            method: "layer2",
            detail: "LP relaxation infeasible".to_owned(),
        });
    };

    // obj_max = coeff * exp(sign(coeff) * opt); see module docs.
    let u = term.coeff * (s * opt).exp();
    if !u.is_finite() {
        return None;
    }
    Some(LayerOutcome {
        upper: Some(Bound::Real(interval::upper_margin(u))),
        lower: None,
        witness: None,
        exact: false,
        status: LayerStatus::Solved,
        method: "layer2",
        detail: format!(
            "log-space vertex enumeration ({} vertices, {} constraints{})",
            enumerated,
            k,
            if dropped > 0 {
                format!(", {dropped} dropped")
            } else {
                String::new()
            }
        ),
    })
}

/// `C(k, n)` with saturation.
fn kusize_comb(k: usize, n: usize) -> usize {
    if n > k {
        return 0;
    }
    let mut r: u128 = 1;
    for i in 0..n {
        r = r.saturating_mul((k - i) as u128) / (i as u128 + 1);
        if r > MAX_VERTICES as u128 {
            return usize::MAX;
        }
    }
    r as usize
}
