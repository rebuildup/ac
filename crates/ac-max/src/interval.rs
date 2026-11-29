//! f64 interval arithmetic over the cost-expression fragment.
//!
//! Used for conservative term bounds (layer 1 fallbacks, layer 3 node
//! bounds, univariate maximization for unclassified atoms). All results
//! carry the [`EMPIRICAL_MARGIN`](crate::cost::EMPIRICAL_MARGIN) outward
//! margin — they are never claimed sound (ADR-0010 D-2).

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use crate::cost::{EMPIRICAL_MARGIN, Factor, Term};

/// A closed f64 interval; `lo <= hi`, may be infinite.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IVal {
    /// Lower endpoint.
    pub lo: f64,
    /// Upper endpoint.
    pub hi: f64,
}

impl IVal {
    /// Point interval.
    #[must_use]
    pub fn point(v: f64) -> Self {
        Self { lo: v, hi: v }
    }

    /// Interval multiplication.
    #[must_use]
    pub fn mul(self, o: IVal) -> IVal {
        let ps = [
            self.lo * o.lo,
            self.lo * o.hi,
            self.hi * o.lo,
            self.hi * o.hi,
        ];
        let lo = ps.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = ps.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        IVal { lo, hi }
    }

    /// Interval addition.
    #[must_use]
    pub fn add(self, o: IVal) -> IVal {
        IVal {
            lo: self.lo + o.lo,
            hi: self.hi + o.hi,
        }
    }
}

/// Interval of `x^exp` for `x in [l, r]` (f64 endpoints).
///
/// Returns an infinite upper bound when the factor is undefined on part
/// of the interval (negative base for fractional needs, `0^negative`,
/// `log2`/`sqrt` domain violations) — callers treat that as "cannot
/// bound", which propagates conservatively.
#[must_use]
pub fn pow_interval(l: f64, r: f64, exp: i64) -> IVal {
    // Beyond this the value overflows f64 anyway; report unbounded
    // rather than risk a wrapped exponent.
    if exp.unsigned_abs() > 60 {
        return IVal {
            lo: f64::NEG_INFINITY,
            hi: f64::INFINITY,
        };
    }
    if exp >= 0 {
        let e = exp as u32;
        let even = exp % 2 == 0;
        let (a, b) = (l.powi(e as i32), r.powi(e as i32));
        let lo = if even && l <= 0.0 && r >= 0.0 {
            0.0
        } else {
            a.min(b)
        };
        IVal { lo, hi: a.max(b) }
    } else {
        // x^exp, exp < 0: monotone on each side of 0; requires 0 not in
        // [l, r].
        if l <= 0.0 && r >= 0.0 {
            return IVal {
                lo: f64::NEG_INFINITY,
                hi: f64::INFINITY,
            };
        }
        let e = exp as i32;
        let (a, b) = (l.powi(e), r.powi(e));
        IVal {
            lo: a.min(b),
            hi: a.max(b),
        }
    }
}

/// Interval of a single [`Factor`] over `x in [l, r]`.
#[must_use]
pub fn factor_interval(f: &Factor, l: f64, r: f64) -> IVal {
    match f {
        Factor::Pow { exp, .. } => pow_interval(l, r, *exp),
        Factor::Sqrt { .. } => {
            if r < 0.0 {
                // Undefined everywhere on the interval.
                return IVal {
                    lo: f64::NEG_INFINITY,
                    hi: f64::INFINITY,
                };
            }
            if l < 0.0 {
                // Partially undefined: cannot bound safely.
                return IVal {
                    lo: f64::NEG_INFINITY,
                    hi: f64::INFINITY,
                };
            }
            IVal {
                lo: l.sqrt(),
                hi: r.sqrt(),
            }
        }
        Factor::Log2 { .. } => {
            if l <= 0.0 {
                return IVal {
                    lo: f64::NEG_INFINITY,
                    hi: f64::INFINITY,
                };
            }
            IVal {
                lo: l.log2(),
                hi: r.log2(),
            }
        }
    }
}

/// Interval of `term` where each variable `v` ranges over `env(v)`
/// returning `(lo, hi)`.
#[must_use]
pub fn term_interval(t: &Term, env: &dyn Fn(&str) -> (f64, f64)) -> IVal {
    let mut acc = IVal::point(t.coeff);
    for f in &t.factors {
        let (l, r) = env(f.var());
        acc = acc.mul(factor_interval(f, l, r));
    }
    acc
}

/// Sum of term intervals.
#[must_use]
pub fn terms_interval(terms: &[Term], env: &dyn Fn(&str) -> (f64, f64)) -> IVal {
    let mut acc = IVal::point(0.0);
    for t in terms {
        acc = acc.add(term_interval(t, env));
    }
    acc
}

/// Upper bound of `|term|` over the given variable boxes — used for the
/// exact-path magnitude check.
#[must_use]
pub fn term_abs_bound(t: &Term, env: &dyn Fn(&str) -> (f64, f64)) -> f64 {
    let iv = term_interval(t, env);
    iv.lo.abs().max(iv.hi.abs())
}

/// Apply the empirical outward margin to an upper bound `v`:
/// `v + (|v| + 1) * eps` is strictly above any f64 evaluation error of
/// relative size `eps`.
#[must_use]
pub fn upper_margin(v: f64) -> f64 {
    if v.is_finite() {
        v + (v.abs() + 1.0) * EMPIRICAL_MARGIN
    } else {
        v
    }
}

/// Apply the empirical outward margin to a lower bound `v`.
#[must_use]
pub fn lower_margin(v: f64) -> f64 {
    if v.is_finite() {
        v - (v.abs() + 1.0) * EMPIRICAL_MARGIN
    } else {
        v
    }
}

// ---------------------------------------------------------------------------
// Univariate maximization (certified upper bound)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct UNode {
    /// Integer domain `[lo, hi]`.
    lo: i128,
    hi: i128,
    /// Interval upper bound of the term sum on this node.
    upper: f64,
}

impl PartialEq for UNode {
    fn eq(&self, o: &Self) -> bool {
        self.upper == o.upper
    }
}
impl Eq for UNode {}
impl PartialOrd for UNode {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for UNode {
    fn cmp(&self, o: &Self) -> Ordering {
        self.upper.partial_cmp(&o.upper).unwrap_or(Ordering::Equal)
    }
}

/// Certified upper bound of `max_{x in [a,b] ∩ ℤ} Σ terms(x)`.
///
/// Interval branch-and-bound: returns the maximum upper bound over the
/// live frontier, which covers every feasible point — safe even when the
/// node budget is exhausted. `budget` caps expanded nodes.
#[must_use]
pub fn univariate_max(terms: &[Term], var: &str, a: i128, b: i128, budget: usize) -> f64 {
    if terms.is_empty() || a > b {
        return 0.0;
    }
    let eval = |x: i128| -> f64 {
        let xf = x as f64;
        terms
            .iter()
            .map(|t| t.eval_f64(&|v| if v == var { xf } else { f64::NAN }))
            .sum()
    };
    let node_upper = |lo: i128, hi: i128| -> f64 {
        terms_interval(terms, &|v| {
            if v == var {
                (lo as f64, hi as f64)
            } else {
                (f64::NEG_INFINITY, f64::INFINITY)
            }
        })
        .hi
    };

    let mut heap = BinaryHeap::new();
    heap.push(UNode {
        lo: a,
        hi: b,
        upper: node_upper(a, b),
    });
    let mut best_eval = f64::NEG_INFINITY;
    let mut expanded = 0usize;

    while let Some(node) = heap.pop() {
        if node.upper <= best_eval {
            continue; // cannot improve; its coverage is bounded by best_eval
        }
        if node.lo == node.hi {
            best_eval = best_eval.max(eval(node.lo));
            continue;
        }
        if expanded >= budget {
            // Budget exhausted: reinsert and report live frontier max.
            heap.push(node);
            break;
        }
        expanded += 1;
        let mid = node.lo + (node.hi - node.lo) / 2;
        for (l, r) in [(node.lo, mid), (mid + 1, node.hi)] {
            heap.push(UNode {
                lo: l,
                hi: r,
                upper: node_upper(l, r),
            });
        }
    }
    // Safe upper: every feasible point is either evaluated (<= best_eval)
    // or inside a live node (<= its upper). Pruned nodes had
    // upper <= best_eval <= result.
    let live_max = heap
        .iter()
        .map(|n| n.upper)
        .fold(f64::NEG_INFINITY, f64::max);
    upper_margin(best_eval.max(live_max))
}

// ---------------------------------------------------------------------------
// Real-valued univariate maximization
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct RNode {
    lo: f64,
    hi: f64,
    depth: u32,
    upper: f64,
}

impl PartialEq for RNode {
    fn eq(&self, o: &Self) -> bool {
        self.upper == o.upper
    }
}
impl Eq for RNode {}
impl PartialOrd for RNode {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for RNode {
    fn cmp(&self, o: &Self) -> Ordering {
        self.upper.partial_cmp(&o.upper).unwrap_or(Ordering::Equal)
    }
}

/// Certified upper bound of `max_{x in [lo,hi]} Σ terms(x)` over the
/// reals. Same live-frontier argument as [`univariate_max`]; used for
/// concave-part bounds where the Jensen average is rational.
#[must_use]
pub fn univariate_max_real(terms: &[Term], var: &str, lo: f64, hi: f64, budget: usize) -> f64 {
    if terms.is_empty() || lo.partial_cmp(&hi) != Some(Ordering::Less) {
        return if lo.is_finite() && hi.is_finite() {
            terms
                .iter()
                .map(|t| t.eval_f64(&|v| if v == var { lo } else { f64::NAN }))
                .sum()
        } else {
            0.0
        };
    }
    let eval = |x: f64| -> f64 {
        terms
            .iter()
            .map(|t| t.eval_f64(&|v| if v == var { x } else { f64::NAN }))
            .sum()
    };
    let node_upper = |l: f64, r: f64| -> f64 {
        terms_interval(terms, &|v| {
            if v == var {
                (l, r)
            } else {
                (f64::NEG_INFINITY, f64::INFINITY)
            }
        })
        .hi
    };

    let mut heap = BinaryHeap::new();
    heap.push(RNode {
        lo,
        hi,
        depth: 0,
        upper: node_upper(lo, hi),
    });
    let mut best_eval = f64::NEG_INFINITY;
    let mut expanded = 0usize;

    while let Some(node) = heap.pop() {
        if node.upper <= best_eval {
            continue;
        }
        let width = node.hi - node.lo;
        let scale = node.lo.abs().max(node.hi.abs()).max(1.0);
        if width <= 1e-9 * scale || node.depth >= 80 {
            best_eval = best_eval.max(eval(f64::midpoint(node.lo, node.hi)));
            continue;
        }
        if expanded >= budget {
            heap.push(node);
            break;
        }
        expanded += 1;
        let mid = f64::midpoint(node.lo, node.hi);
        for (l, r) in [(node.lo, mid), (mid, node.hi)] {
            heap.push(RNode {
                lo: l,
                hi: r,
                depth: node.depth + 1,
                upper: node_upper(l, r),
            });
        }
    }
    let live_max = heap
        .iter()
        .map(|n| n.upper)
        .fold(f64::NEG_INFINITY, f64::max);
    upper_margin(best_eval.max(live_max))
}
