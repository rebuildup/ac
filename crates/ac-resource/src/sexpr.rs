//! Symbolic scalar expressions: the cost/size algebra of RA2-3.
//!
//! [`SExpr`] is the analyzer's internal representation of quantities that
//! may depend on program inputs (parameters) or on loop iteration
//! variables. It is deliberately richer than the `ac-max` objective AST
//! (RA1-2): it carries explicit summation bounds, floor division, and an
//! `Unknown` bottom, which the structured-loop analysis needs before any
//! maximization happens. [`SExpr::render`] emits canonical text for
//! [`ac_analysis::SymbolicBound`]; wiring this AST into `ac-max`'s
//! `Objective` is deferred (the text contract is the boundary for now).
//!
//! Soundness rules:
//!
//! - Every operation is total: `Unknown` propagates, `i128` overflow in
//!   constant folding widens to `Unknown` (never wraps).
//! - [`SExpr::eval`] returns `None` when the value cannot be represented —
//!   callers must treat that as "no numeric claim", not as zero.
//! - [`SExpr::eval_interval`] is outward-rounded interval evaluation used
//!   to derive numeric endpoints for [`ac_analysis::BoundResult`]s.
//!
//! Grammar (rendered form):
//!
//! ```text
//! expr    := term (('+' | '-') term)*
//! term    := factor (('*' | '/') factor)*        '/' is floor division
//! factor  := NUMBER | IDENT | '(' expr ')' | 'sum' '(' IDENT ',' expr ',' expr ',' expr ')'
//! ```
//!
//! `sum(i, lo, hi, body)` is the inclusive integer sum
//! `Σ_{i=lo}^{hi} body` (empty when `hi < lo`). When `body` is affine in
//! `i` the expression is rewritten to closed form by [`SExpr::simplify`],
//! so persisted `Sum` nodes are the non-linear residue.

use std::collections::{BTreeMap, BTreeSet};

use crate::range::{ScalarRange, floor_div_i128};

/// A symbolic scalar expression over named variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SExpr {
    /// Integer constant.
    Const(i128),
    /// Named symbolic input (parameter `arg{i}`, loop variable `it{n}`).
    Var(String),
    /// `a + b`.
    Add(Box<SExpr>, Box<SExpr>),
    /// `a - b`.
    Sub(Box<SExpr>, Box<SExpr>),
    /// `a * b`.
    Mul(Box<SExpr>, Box<SExpr>),
    /// `floor(a / b)`; defined only when `b > 0` throughout.
    DivFloor(Box<SExpr>, Box<SExpr>),
    /// `Σ_{index=lo}^{hi} body` (inclusive; empty when `hi < lo`).
    /// `index` is bound inside `body` only.
    Sum {
        /// Bound variable name.
        index: String,
        /// Lower bound (inclusive).
        lo: Box<SExpr>,
        /// Upper bound (inclusive).
        hi: Box<SExpr>,
        /// Summand; may reference `index`.
        body: Box<SExpr>,
    },
    /// `max(0, e)` — clamps negative values to zero. Used for loop trip
    /// counts, which are never negative.
    NonNeg(Box<SExpr>),
    /// `log2(e)` — base-2 logarithm (ADR-0014). `e` must be [`SExpr::Var`]
    /// or [`SExpr::Const`] so `render()` emits the `log2(<ident>)` form
    /// that `ac-max`'s cost grammar accepts; callers building log charges
    /// must go through [`SExpr::log2`]. Domain convention: `log2(0)`
    /// evaluates to `0`, matching the `n * log2(n) = 0` convention at
    /// `n = 0`; negative arguments are outside the modeled domain.
    Log2(Box<SExpr>),
    /// No information — the top element of the expression lattice.
    Unknown,
}

impl SExpr {
    /// A named variable.
    #[must_use]
    pub fn var(name: impl Into<String>) -> Self {
        Self::Var(name.into())
    }

    /// The unknown (top) expression.
    #[must_use]
    pub fn unknown() -> Self {
        Self::Unknown
    }

    /// `log2(arg)` for ADR-0014 log-cost charges. `arg` must be a
    /// [`SExpr::Var`] or [`SExpr::Const`] — the ac-max cost grammar only
    /// accepts `log2(<ident>)`, so compound arguments are rejected by
    /// returning [`SExpr::Unknown`] rather than emitting unparseable
    /// text.
    #[must_use]
    pub fn log2(arg: SExpr) -> Self {
        match arg {
            SExpr::Var(_) | SExpr::Const(_) => Self::Log2(Box::new(arg)),
            _ => Self::Unknown,
        }
    }

    /// Whether this is [`SExpr::Unknown`].
    #[must_use]
    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown)
    }

    /// Whether any subterm is [`SExpr::Unknown`]. Merging channels that
    /// additively combine exprs (e.g. `len_ub_expr` across branch
    /// joins) can embed `Unknown` below the root; readers that need a
    /// fully-known expr must check this, not just [`Self::is_unknown`].
    #[must_use]
    pub fn contains_unknown(&self) -> bool {
        match self {
            Self::Unknown => true,
            Self::Const(_) | Self::Var(_) => false,
            Self::Add(a, b) | Self::Sub(a, b) | Self::Mul(a, b) | Self::DivFloor(a, b) => {
                a.contains_unknown() || b.contains_unknown()
            }
            Self::Sum { lo, hi, body, .. } => {
                lo.contains_unknown() || hi.contains_unknown() || body.contains_unknown()
            }
            Self::NonNeg(e) | Self::Log2(e) => e.contains_unknown(),
        }
    }

    /// Point value when this is [`SExpr::Const`].
    #[must_use]
    pub fn as_const(&self) -> Option<i128> {
        match self {
            Self::Const(v) => Some(*v),
            _ => None,
        }
    }

    /// All free variable names (sum indices are bound, not free).
    #[must_use]
    pub fn vars(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        self.collect_vars(&mut out);
        out
    }

    fn collect_vars(&self, out: &mut BTreeSet<String>) {
        match self {
            Self::Const(_) | Self::Unknown => {}
            Self::Var(name) => {
                out.insert(name.clone());
            }
            Self::Add(a, b) | Self::Sub(a, b) | Self::Mul(a, b) | Self::DivFloor(a, b) => {
                a.collect_vars(out);
                b.collect_vars(out);
            }
            Self::Sum {
                index,
                lo,
                hi,
                body,
            } => {
                lo.collect_vars(out);
                hi.collect_vars(out);
                // Bound occurrences of `index` inside `body` are not free;
                // collect then remove.
                let mut inner = BTreeSet::new();
                body.collect_vars(&mut inner);
                inner.remove(index);
                out.extend(inner);
            }
            Self::NonNeg(e) | Self::Log2(e) => e.collect_vars(out),
        }
    }

    /// Substitutes `env` variables by expressions (capture-avoiding: a
    /// substituted `Sum` index shadows env entries of the same name).
    #[must_use]
    pub fn subst(&self, env: &BTreeMap<String, SExpr>) -> SExpr {
        if env.is_empty() {
            return self.clone();
        }
        self.subst_inner(env)
    }

    fn subst_inner(&self, env: &BTreeMap<String, SExpr>) -> SExpr {
        match self {
            Self::Const(_) | Self::Unknown => self.clone(),
            Self::Var(name) => env.get(name).cloned().unwrap_or_else(|| self.clone()),
            Self::Add(a, b) => {
                Self::Add(Box::new(a.subst_inner(env)), Box::new(b.subst_inner(env)))
            }
            Self::Sub(a, b) => {
                Self::Sub(Box::new(a.subst_inner(env)), Box::new(b.subst_inner(env)))
            }
            Self::Mul(a, b) => {
                Self::Mul(Box::new(a.subst_inner(env)), Box::new(b.subst_inner(env)))
            }
            Self::DivFloor(a, b) => {
                Self::DivFloor(Box::new(a.subst_inner(env)), Box::new(b.subst_inner(env)))
            }
            Self::Sum {
                index,
                lo,
                hi,
                body,
            } => {
                // Remove the bound name from env inside body.
                let mut inner_env = env.clone();
                inner_env.remove(index);
                Self::Sum {
                    index: index.clone(),
                    lo: Box::new(lo.subst_inner(env)),
                    hi: Box::new(hi.subst_inner(env)),
                    body: Box::new(body.subst_inner(&inner_env)),
                }
            }
            Self::NonNeg(e) => Self::NonNeg(Box::new(e.subst_inner(env))),
            Self::Log2(e) => Self::Log2(Box::new(e.subst_inner(env))),
        }
    }

    /// Number of AST nodes — the budget-relevant size measure.
    #[must_use]
    pub fn node_count(&self) -> usize {
        match self {
            Self::Const(_) | Self::Var(_) | Self::Unknown => 1,
            Self::Add(a, b) | Self::Sub(a, b) | Self::Mul(a, b) | Self::DivFloor(a, b) => {
                1 + a.node_count() + b.node_count()
            }
            Self::Sum {
                index: _,
                lo,
                hi,
                body,
            } => 1 + lo.node_count() + hi.node_count() + body.node_count(),
            Self::NonNeg(e) | Self::Log2(e) => 1 + e.node_count(),
        }
    }

    /// Whether the tree has **more than** `limit` nodes, with early
    /// exit — the hot-path counterpart of `node_count() > limit` used
    /// by per-instruction budget checks (issue #202).
    #[must_use]
    pub fn exceeds_nodes(&self, limit: usize) -> bool {
        // Budget of `limit + 1` node visits: exhausting it means the
        // tree has at least `limit + 1` nodes.
        let mut left = limit.saturating_add(1);
        self.take_nodes(&mut left)
    }

    /// Consumes one unit of `left` per visited node; returns `true` as
    /// soon as the budget is exhausted while nodes remain.
    fn take_nodes(&self, left: &mut usize) -> bool {
        if *left == 0 {
            return true;
        }
        *left -= 1;
        match self {
            Self::Const(_) | Self::Var(_) | Self::Unknown => false,
            Self::Add(a, b) | Self::Sub(a, b) | Self::Mul(a, b) | Self::DivFloor(a, b) => {
                a.take_nodes(left) || b.take_nodes(left)
            }
            Self::Sum {
                index: _,
                lo,
                hi,
                body,
            } => lo.take_nodes(left) || hi.take_nodes(left) || body.take_nodes(left),
            Self::NonNeg(e) | Self::Log2(e) => e.take_nodes(left),
        }
    }

    /// Substitution with a result-size guard (issue #202): returns
    /// `None` when the substituted tree would exceed `max_nodes`, so
    /// callers can degrade to [`SExpr::Unknown`] *before* allocating the
    /// oversized tree. The estimate is exact — [`SExpr::subst`] rebuilds
    /// the same shape with `env` exprs spliced at `Var` leaves.
    #[must_use]
    pub fn subst_within(&self, env: &BTreeMap<String, SExpr>, max_nodes: usize) -> Option<SExpr> {
        // Precompute replacement sizes once — `node_count` per `Var`
        // occurrence would make the estimate itself quadratic.
        let sizes: BTreeMap<String, usize> = env
            .iter()
            .map(|(k, v)| (k.clone(), v.node_count()))
            .collect();
        if self.subst_estimate(&sizes) > max_nodes {
            return None;
        }
        Some(self.subst(env))
    }

    /// Exact node count of [`SExpr::subst`] without building it.
    /// `sizes` maps each substitutable name to its replacement's node
    /// count; `Var` leaves contribute that size once per *occurrence*
    /// (substitution duplicates shared exprs).
    fn subst_estimate(&self, sizes: &BTreeMap<String, usize>) -> usize {
        match self {
            Self::Const(_) | Self::Unknown => 1,
            Self::Var(name) => sizes.get(name).copied().unwrap_or(1),
            Self::Add(a, b) | Self::Sub(a, b) | Self::Mul(a, b) | Self::DivFloor(a, b) => {
                1 + a.subst_estimate(sizes) + b.subst_estimate(sizes)
            }
            Self::Sum {
                index,
                lo,
                hi,
                body,
            } => {
                // `index` is shadowed inside `body`: occurrences of the
                // bound name are not substituted there.
                let mut inner = sizes.clone();
                inner.remove(index);
                1 + lo.subst_estimate(sizes)
                    + hi.subst_estimate(sizes)
                    + body.subst_estimate(&inner)
            }
            Self::NonNeg(e) | Self::Log2(e) => 1 + e.subst_estimate(sizes),
        }
    }

    /// Point evaluation under `env` (variable name → integer value).
    /// `None` = cannot represent (unknown var, division by non-positive,
    /// non-terminating sum, `i128` overflow).
    #[must_use]
    pub fn eval(&self, env: &BTreeMap<String, i128>) -> Option<i128> {
        match self {
            Self::Const(v) => Some(*v),
            Self::Var(name) => env.get(name).copied(),
            Self::Unknown => None,
            Self::Add(a, b) => a.eval(env)?.checked_add(b.eval(env)?),
            Self::Sub(a, b) => a.eval(env)?.checked_sub(b.eval(env)?),
            Self::Mul(a, b) => a.eval(env)?.checked_mul(b.eval(env)?),
            Self::DivFloor(a, b) => {
                let d = b.eval(env)?;
                if d <= 0 {
                    return None;
                }
                floor_div_i128(a.eval(env)?, d)
            }
            Self::Sum {
                index,
                lo,
                hi,
                body,
            } => eval_sum(index, lo, hi, body, env, 0),
            Self::NonNeg(e) => Some(e.eval(env)?.max(0)),
            Self::Log2(e) => {
                let v = e.eval(env)?;
                if v < 0 {
                    return None;
                }
                // `log2(0) = 0` convention (ADR-0014): the `n * log2(n)`
                // charge shape is 0 at `n = 0`.
                Some(if v == 0 { 0 } else { ceil_log2_i128(v) })
            }
        }
    }

    /// Interval evaluation under `env` (variable name → range). Outward
    /// rounded: the result always covers every point evaluation.
    #[must_use]
    pub fn eval_interval(&self, env: &BTreeMap<String, ScalarRange>) -> ScalarRange {
        match self {
            Self::Const(v) => ScalarRange::point(*v),
            Self::Var(name) => env.get(name).cloned().unwrap_or_else(ScalarRange::full),
            Self::Unknown => ScalarRange::full(),
            Self::Add(a, b) => a.eval_interval(env).add(&b.eval_interval(env)),
            Self::Sub(a, b) => a.eval_interval(env).sub(&b.eval_interval(env)),
            Self::Mul(a, b) => a.eval_interval(env).mul(&b.eval_interval(env)),
            Self::DivFloor(a, b) => a.eval_interval(env).div_floor_pos(&b.eval_interval(env)),
            Self::Sum {
                index,
                lo,
                hi,
                body,
            } => eval_sum_interval(index, lo, hi, body, env),
            Self::NonNeg(e) => {
                let r = e.eval_interval(env);
                if r.is_empty() {
                    return ScalarRange::empty();
                }
                // `max(0, e)` is always >= 0; unbounded-below `e` still
                // gives lower bound 0.
                ScalarRange::between(Some(r.lo.map_or(0, |l| l.max(0))), r.hi.map(|h| h.max(0)))
            }
            Self::Log2(e) => {
                let r = e.eval_interval(env);
                if r.is_empty() {
                    return ScalarRange::empty();
                }
                // Domain: `log2` is defined for `arg >= 1`; `arg = 0`
                // contributes 0 by convention, `arg < 0` is outside the
                // modeled domain. With `hi <= 0` the only feasible value
                // is 0 → point 0 (hi < 0 means no feasible value).
                match r.hi {
                    Some(h) if h < 0 => return ScalarRange::empty(),
                    Some(0) => return ScalarRange::point(0),
                    _ => {}
                }
                // Outward rounding: lower bound from the smallest
                // feasible argument `max(lo, 1)`, upper bound from `hi`
                // (unbounded `hi` stays unbounded).
                let lo_arg = r.lo.map_or(1, |l| l.max(1));
                let lo_val = if lo_arg <= 1 { 0 } else { floor_log2_i128(lo_arg) };
                let hi_val = r.hi.map(|h| if h <= 1 { 0 } else { ceil_log2_i128(h) });
                ScalarRange::between(Some(lo_val), hi_val)
            }
        }
    }

    /// Attempts the closed form for `Σ_{index=lo}^{hi} body` when `body`
    /// is affine in `index`: `body = a*index + b` gives
    /// `a * T*(lo+hi)/2 + b*T` with `T = hi-lo+1`.
    ///
    /// Returns the rewritten expression, or `None` when the body is not
    /// affine or the bounds contain the index.
    #[must_use]
    pub fn sum_closed_form(&self) -> Option<SExpr> {
        let Self::Sum {
            index,
            lo,
            hi,
            body,
        } = self
        else {
            return None;
        };
        if lo.vars().contains(index) || hi.vars().contains(index) {
            return None;
        }
        let (a, b) = body.affine_in(index)?;
        // T = hi - lo + 1
        let t = SExpr::Add(
            Box::new(SExpr::Sub(
                Box::new((**hi).clone()),
                Box::new((**lo).clone()),
            )),
            Box::new(SExpr::Const(1)),
        );
        // sum_i = T * (lo + hi) / 2   (exact: T*(lo+hi) is always even)
        let sum_i = SExpr::DivFloor(
            Box::new(SExpr::Mul(
                Box::new(t.clone()),
                Box::new(SExpr::Add(
                    Box::new((**lo).clone()),
                    Box::new((**hi).clone()),
                )),
            )),
            Box::new(SExpr::Const(2)),
        );
        Some(SExpr::Add(
            Box::new(SExpr::Mul(Box::new(a), Box::new(sum_i))),
            Box::new(SExpr::Mul(Box::new(b), Box::new(t))),
        ))
    }

    /// Decomposes `self` as `a*index + b` where `a` and `b` do not
    /// contain `index`. Returns `(a, b)`; `b` may itself be affine-free.
    fn affine_in(&self, index: &str) -> Option<(SExpr, SExpr)> {
        match self {
            SExpr::Var(name) if name == index => Some((SExpr::Const(1), SExpr::Const(0))),
            SExpr::Const(v) => Some((SExpr::Const(0), SExpr::Const(*v))),
            SExpr::Add(a, b) => {
                let (a1, b1) = a.affine_in(index)?;
                let (a2, b2) = b.affine_in(index)?;
                Some((
                    SExpr::Add(Box::new(a1), Box::new(a2)),
                    SExpr::Add(Box::new(b1), Box::new(b2)),
                ))
            }
            SExpr::Sub(a, b) => {
                let (a1, b1) = a.affine_in(index)?;
                let (a2, b2) = b.affine_in(index)?;
                Some((
                    SExpr::Sub(Box::new(a1), Box::new(a2)),
                    SExpr::Sub(Box::new(b1), Box::new(b2)),
                ))
            }
            SExpr::Mul(a, b) => {
                // At most one side may contain `index`, and it must be
                // affine with zero constant part (pure `c*index`).
                let a_has = a.vars().contains(index);
                let b_has = b.vars().contains(index);
                match (a_has, b_has) {
                    (true, false) => {
                        let (ca, cb) = a.affine_in(index)?;
                        if !cb.is_zero_const() {
                            return None;
                        }
                        Some((
                            SExpr::Mul(Box::new(ca), Box::new((**b).clone())),
                            SExpr::Const(0),
                        ))
                    }
                    (false, true) => {
                        let (cb_, cc) = b.affine_in(index)?;
                        if !cc.is_zero_const() {
                            return None;
                        }
                        Some((
                            SExpr::Mul(Box::new(cb_), Box::new((**a).clone())),
                            SExpr::Const(0),
                        ))
                    }
                    (false, false) => Some((
                        SExpr::Const(0),
                        SExpr::Mul(Box::new((**a).clone()), Box::new((**b).clone())),
                    )),
                    (true, true) => None,
                }
            }
            _ => None,
        }
    }

    /// `log2` simplification: constant-folds `log2(c)` (with the
    /// `log2(0) = 0` convention) and otherwise keeps the node.
    fn simplify_log2(e: &SExpr) -> SExpr {
        let inner = e.simplify();
        match inner.as_const() {
            Some(v) if v <= 1 => SExpr::Const(0),
            Some(v) => SExpr::Const(ceil_log2_i128(v)),
            None => SExpr::Log2(Box::new(inner)),
        }
    }

    fn is_zero_const(&self) -> bool {
        matches!(self, SExpr::Const(0))
    }

    /// Constant folding and sum closed forms. Does not reorder or
    /// reassociate (keeps evidence-readable structure); only collapses
    /// `Const op Const` and `Sum` → closed form.
    #[must_use]
    pub fn simplify(&self) -> SExpr {
        // `Unknown` is absorbing: `x + unknown` carries no more information
        // than `unknown` for bound purposes, and keeping it makes rendered
        // cost expressions readable.
        match self {
            Self::Add(a, b) | Self::Sub(a, b) | Self::Mul(a, b) | Self::DivFloor(a, b)
                if a.is_unknown() || b.is_unknown() =>
            {
                return Self::Unknown;
            }
            Self::Sum { lo, hi, body, .. }
                if lo.is_unknown() || hi.is_unknown() || body.is_unknown() =>
            {
                return Self::Unknown;
            }
            Self::Log2(e) if e.is_unknown() => return Self::Unknown,
            _ => {}
        }

        match self {
            Self::Const(_) | Self::Var(_) | Self::Unknown | Self::NonNeg(_) | Self::Log2(_) => {
                match self {
                    Self::NonNeg(e) => {
                        let inner = e.simplify();
                        match inner.as_const() {
                            Some(v) => Self::Const(v.max(0)),
                            None => Self::NonNeg(Box::new(inner)),
                        }
                    }
                    Self::Log2(e) => Self::simplify_log2(e),
                    other => other.clone(),
                }
            }
            Self::Add(a, b) => {
                let (a, b) = (a.simplify(), b.simplify());
                // Identity/annihilator and self-cancellation rules:
                // exact for integer-valued exprs and they keep
                // accumulator joins from growing `(x - x)` /
                // `0 + x` cruft that compounds across branches
                // (issue #217).
                if a.is_zero_const() {
                    return b;
                }
                if b.is_zero_const() {
                    return a;
                }
                match (a.as_const(), b.as_const()) {
                    (Some(x), Some(y)) => x.checked_add(y).map_or(Self::Unknown, Self::Const),
                    _ => Self::Add(Box::new(a), Box::new(b)),
                }
            }
            Self::Sub(a, b) => {
                let (a, b) = (a.simplify(), b.simplify());
                if b.is_zero_const() {
                    return a;
                }
                if a == b {
                    return Self::Const(0);
                }
                if let (Some(x), Some(y)) = (a.as_const(), b.as_const()) {
                    return x.checked_sub(y).map_or(Self::Unknown, Self::Const);
                }
                // Spine cancellation: when `b` sits literally on
                // `a`'s left `Add` spine, `(l + r) - b =
                // (l - b) + r` peels one level and recurses,
                // recovering the delta instead of emitting a
                // `Sub` of two near-identical accumulator
                // chains (issue #217). Only attempted when `b`
                // is actually on the spine — otherwise the
                // `Sub` is left untouched rather than
                // re-associated.
                if let Self::Add(l, r) = &a {
                    if add_spine_contains(&a, &b) {
                        let inner =
                            Self::Sub(Box::new((**l).clone()), Box::new(b.clone())).simplify();
                        return Self::Add(Box::new(inner), Box::new((**r).clone())).simplify();
                    }
                }
                Self::Sub(Box::new(a), Box::new(b))
            }
            Self::Mul(a, b) => {
                let (a, b) = (a.simplify(), b.simplify());
                match (a.as_const(), b.as_const()) {
                    (Some(x), Some(y)) => x.checked_mul(y).map_or(Self::Unknown, Self::Const),
                    (Some(0), _) | (_, Some(0)) => Self::Const(0),
                    (Some(1), _) => b,
                    (_, Some(1)) => a,
                    _ => Self::Mul(Box::new(a), Box::new(b)),
                }
            }
            Self::DivFloor(a, b) => {
                let (a, b) = (a.simplify(), b.simplify());
                match (a.as_const(), b.as_const()) {
                    (Some(x), Some(y)) if y > 0 => {
                        floor_div_i128(x, y).map_or(Self::Unknown, Self::Const)
                    }
                    _ => Self::DivFloor(Box::new(a), Box::new(b)),
                }
            }
            Self::Sum {
                index,
                lo,
                hi,
                body,
            } => {
                if let Some(closed) = self.sum_closed_form() {
                    let closed = closed.simplify();
                    // The closed form splices the body's affine
                    // decomposition (`a*index + b`) into `a*sum_i +
                    // b*T`, duplicating large index-free subtrees.
                    // Across nested or sequential sums that duplication
                    // compounds exponentially and was the dominant
                    // source of >100k-node cost expressions on ordinary
                    // programs (issue #217). `Sum` evaluates through
                    // the same closed form numerically at bound time,
                    // so keeping the compact `Sum` loses nothing —
                    // take the closed form only when it is not larger.
                    if closed.node_count() <= self.node_count() {
                        return closed;
                    }
                }
                Self::Sum {
                    index: index.clone(),
                    lo: Box::new((**lo).clone().simplify()),
                    hi: Box::new((**hi).clone().simplify()),
                    body: Box::new((**body).clone().simplify()),
                }
            }
        }
    }

    /// Canonical text form for [`ac_analysis::SymbolicBound`].
    #[must_use]
    pub fn render(&self) -> String {
        self.render_prec(0)
    }

    fn render_prec(&self, parent: u8) -> String {
        // Precedence: Add/Sub = 1, Mul/DivFloor = 2, atoms/Sum = 3.
        let (text, prec) = match self {
            Self::Const(v) => (v.to_string(), 3),
            Self::Var(name) => (name.clone(), 3),
            Self::Unknown => ("unknown".to_owned(), 3),
            Self::Add(a, b) => (format!("{} + {}", a.render_prec(1), b.render_prec(2)), 1),
            Self::Sub(a, b) => (format!("{} - {}", a.render_prec(1), b.render_prec(2)), 1),
            Self::Mul(a, b) => (format!("{} * {}", a.render_prec(2), b.render_prec(3)), 2),
            Self::DivFloor(a, b) => (format!("floor({} / {})", a.render(), b.render()), 3),
            Self::Sum {
                index,
                lo,
                hi,
                body,
            } => (
                format!(
                    "sum({index}, {}, {}, {})",
                    lo.render(),
                    hi.render(),
                    body.render()
                ),
                3,
            ),
            Self::NonNeg(e) => (format!("max(0, {})", e.render()), 3),
            Self::Log2(e) => (format!("log2({})", e.render()), 3),
        };
        if prec < parent {
            format!("({text})")
        } else {
            text
        }
    }
}

/// `floor(log2(v))` for `v >= 1` (ADR-0014). `v <= 1` maps to 0.
fn floor_log2_i128(v: i128) -> i128 {
    debug_assert!(v >= 1);
    if v <= 1 {
        return 0;
    }
    u128::try_from(v).map_or(0, |u| i128::from(u.ilog2()))
}

/// `ceil(log2(v))` for `v >= 1` (ADR-0014) — the outward-rounded upper
/// bound used by point `eval` and `simplify` so a `Log2` node never
/// under-approximates the real logarithm on the modeled domain.
fn ceil_log2_i128(v: i128) -> i128 {
    debug_assert!(v >= 1);
    if v <= 1 {
        return 0;
    }
    // `ceil(log2(v)) = floor(log2(v - 1)) + 1` for `v >= 2`.
    floor_log2_i128(v - 1) + 1
}

/// Point-evaluates `Sum` with a recursion depth guard (pathological
/// nesting cannot occur from the analyzer, but `eval` is public).
fn eval_sum(
    index: &str,
    lo: &SExpr,
    hi: &SExpr,
    body: &SExpr,
    env: &BTreeMap<String, i128>,
    depth: u32,
) -> Option<i128> {
    if depth > 32 {
        return None;
    }
    // Concrete empty range short-circuits before the closed form, which
    // is only valid for non-negative trip counts.
    if let (Some(l), Some(h)) = (lo.eval(env), hi.eval(env)) {
        if h < l {
            return Some(0);
        }
    }
    // Closed form first.
    let probe = SExpr::Sum {
        index: index.to_owned(),
        lo: Box::new(lo.clone()),
        hi: Box::new(hi.clone()),
        body: Box::new(body.clone()),
    };
    if let Some(closed) = probe.sum_closed_form() {
        return closed.eval(env);
    }
    let lo_v = lo.eval(env)?;
    let hi_v = hi.eval(env)?;
    let count = hi_v.checked_sub(lo_v)?.checked_add(1)?;
    if count <= 0 {
        return Some(0);
    }
    // Only small concrete sums are evaluated by iteration.
    if count > 4096 {
        return None;
    }
    let mut acc: i128 = 0;
    let mut i = lo_v;
    loop {
        let mut inner = env.clone();
        inner.insert(index.to_owned(), i);
        acc = acc.checked_add(body.eval(&inner)?)?;
        if i == hi_v {
            return Some(acc);
        }
        i = i.checked_add(1)?;
    }
}

/// Interval-evaluates `Sum`: closed form when affine, small concrete
/// iteration otherwise, full range when neither applies.
fn eval_sum_interval(
    index: &str,
    lo: &SExpr,
    hi: &SExpr,
    body: &SExpr,
    env: &BTreeMap<String, ScalarRange>,
) -> ScalarRange {
    let lo_r = lo.eval_interval(env);
    let hi_r = hi.eval_interval(env);
    // Concrete bounds are handled exactly first: the closed form is only
    // valid for non-negative trip counts, which concrete `hi < lo` would
    // violate.
    if let (Some(l), Some(h)) = (lo_r.point_value(), hi_r.point_value()) {
        if h < l {
            return ScalarRange::point(0);
        }
        // `h - l` can overflow `i128` (e.g. bounds at the type extremes);
        // saturating keeps the comparison honest — an unrepresentable
        // span is never "small", so it falls through to the closed form
        // or the `count * body` bound instead of wrapping into a
        // near-infinite concrete loop (issue #241).
        if h.saturating_sub(l) <= 4096 {
            let mut acc = ScalarRange::point(0);
            for i in l..=h {
                let mut inner = env.clone();
                inner.insert(index.to_owned(), ScalarRange::point(i));
                acc = acc.add(&body.eval_interval(&inner));
            }
            return acc;
        }
        // Large concrete range: fall through to the closed form.
    }
    let probe = SExpr::Sum {
        index: index.to_owned(),
        lo: Box::new(lo.clone()),
        hi: Box::new(hi.clone()),
        body: Box::new(body.clone()),
    };
    if let Some(closed) = probe.sum_closed_form() {
        return closed.eval_interval(env);
    }
    // Non-affine body, non-concrete bounds: every term `body(i)` for
    // `i ∈ [lo, hi]` lies inside the body's interval evaluated with
    // `index` ranging over `[lo_r, hi_r]`, so the sum is bounded by
    // `count * body_range` where `count = max(0, hi - lo + 1)`. The
    // interval product is outward-sound: `Σ t_i ≤ count * body_hi`
    // and `count * body_hi` is itself an endpoint product of the two
    // ranges (same for the lower side). Loose but finite whenever the
    // bounds are — this is what keeps nested-loop cost exprs
    // derivable instead of collapsing to `full` (issue #217).
    let count = SExpr::NonNeg(Box::new(SExpr::Add(
        Box::new(SExpr::Sub(Box::new(hi.clone()), Box::new(lo.clone()))),
        Box::new(SExpr::Const(1)),
    )))
    .eval_interval(env);
    let mut inner = env.clone();
    inner.insert(index.to_owned(), ScalarRange::between(lo_r.lo, hi_r.hi));
    let body_r = body.eval_interval(&inner);
    count.mul(&body_r)
}

/// Whether `b` appears as a node on `a`'s left `Add` spine — i.e.
/// `a` can be written `((…((b + d1) + d2) + …) + dn)`.
fn add_spine_contains(a: &SExpr, b: &SExpr) -> bool {
    let mut cur = a;
    loop {
        if cur == b {
            return true;
        }
        match cur {
            SExpr::Add(l, _) => cur = l,
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn const_fold_and_render() {
        let e = SExpr::Add(Box::new(SExpr::Const(2)), Box::new(SExpr::Const(3)));
        assert_eq!(e.simplify(), SExpr::Const(5));
        let e = SExpr::Mul(
            Box::new(SExpr::var("n")),
            Box::new(SExpr::Sub(
                Box::new(SExpr::var("n")),
                Box::new(SExpr::Const(1)),
            )),
        );
        assert_eq!(e.render(), "n * (n - 1)");
    }

    #[test]
    fn sum_closed_form_triangle() {
        // sum(i, 0, n-1, i) = n*(n-1)/2
        let n = SExpr::var("n");
        let sum = SExpr::Sum {
            index: "i".to_owned(),
            lo: Box::new(SExpr::Const(0)),
            hi: Box::new(SExpr::Sub(Box::new(n.clone()), Box::new(SExpr::Const(1)))),
            body: Box::new(SExpr::var("i")),
        };
        let closed = sum.simplify();
        let mut env = BTreeMap::new();
        env.insert("n".to_owned(), 10);
        assert_eq!(closed.eval(&env), Some(45));
        // Rendered form must be evaluable text.
        assert!(closed.render().contains('n'));
    }

    #[test]
    fn eval_interval_outward() {
        let mut env = BTreeMap::new();
        env.insert("n".to_owned(), ScalarRange::between(Some(0), Some(10)));
        let e = SExpr::var("n");
        assert_eq!(
            e.eval_interval(&env),
            ScalarRange::between(Some(0), Some(10))
        );
        let unknown = SExpr::unknown().eval_interval(&env);
        assert_eq!(unknown, ScalarRange::full());
    }

    #[test]
    fn div_floor_requires_positive() {
        let e = SExpr::DivFloor(Box::new(SExpr::Const(7)), Box::new(SExpr::Const(2)));
        assert_eq!(e.simplify().eval(&BTreeMap::new()), Some(3));
        let bad = SExpr::DivFloor(Box::new(SExpr::Const(7)), Box::new(SExpr::Const(0)));
        assert_eq!(bad.eval(&BTreeMap::new()), None);
    }

    /// Regression for issue #241: a concrete `Sum` whose bounds span
    /// more than `i128::MAX` must not wrap `h - l` into the small-range
    /// iteration path (debug panic / release near-infinite loop); it
    /// falls through to the outward-sound `count * body` bound.
    #[test]
    fn sum_interval_huge_concrete_bounds_do_not_wrap() {
        // Non-affine body (i*i) so no closed form applies.
        let sum = SExpr::Sum {
            index: "i".to_owned(),
            lo: Box::new(SExpr::Const(i128::MIN)),
            hi: Box::new(SExpr::Const(i128::MAX)),
            body: Box::new(SExpr::Mul(
                Box::new(SExpr::var("i")),
                Box::new(SExpr::var("i")),
            )),
        };
        let r = sum.eval_interval(&BTreeMap::new());
        assert_eq!(r, ScalarRange::full(), "must degrade outward, not wrap");
    }

    #[test]
    fn sum_interval_small_concrete_non_affine() {
        // sum(i, 0, 3, i*i) = 0 + 1 + 4 + 9 = 14.
        let sum = SExpr::Sum {
            index: "i".to_owned(),
            lo: Box::new(SExpr::Const(0)),
            hi: Box::new(SExpr::Const(3)),
            body: Box::new(SExpr::Mul(
                Box::new(SExpr::var("i")),
                Box::new(SExpr::var("i")),
            )),
        };
        assert_eq!(sum.eval_interval(&BTreeMap::new()), ScalarRange::point(14));
    }

    #[test]
    fn log2_render_and_eval() {
        // ADR-0014: `log2(<ident>)` is the only ac-max-parseable form;
        // compound arguments degrade to `Unknown` instead of emitting
        // unparseable text.
        let e = SExpr::log2(SExpr::var("n"));
        assert_eq!(e.render(), "log2(n)");
        let compound = SExpr::log2(SExpr::Add(
            Box::new(SExpr::var("n")),
            Box::new(SExpr::Const(1)),
        ));
        assert_eq!(compound, SExpr::Unknown);

        let mut env = BTreeMap::new();
        env.insert("n".to_owned(), 8);
        assert_eq!(e.eval(&env), Some(3));
        env.insert("n".to_owned(), 0);
        assert_eq!(e.eval(&env), Some(0), "log2(0) = 0 convention");
        env.insert("n".to_owned(), -1);
        assert_eq!(e.eval(&env), None, "negative arg is outside domain");
    }

    #[test]
    fn log2_interval_outward() {
        let e = SExpr::log2(SExpr::var("n"));
        let mut env = BTreeMap::new();
        env.insert("n".to_owned(), ScalarRange::between(Some(0), Some(8)));
        // args {0..=8} → log2 values {0,0,1,2,2,3,3,3,3} ⊆ [0,3].
        assert_eq!(
            e.eval_interval(&env),
            ScalarRange::between(Some(0), Some(3))
        );
        env.insert("n".to_owned(), ScalarRange::between(Some(5), Some(5)));
        // floor(log2 5) = 2 <= log2 5 < 3 = ceil(log2 5).
        assert_eq!(
            e.eval_interval(&env),
            ScalarRange::between(Some(2), Some(3))
        );
        env.insert("n".to_owned(), ScalarRange::between(Some(0), Some(0)));
        assert_eq!(e.eval_interval(&env), ScalarRange::point(0));
        env.insert("n".to_owned(), ScalarRange::full());
        let r = e.eval_interval(&env);
        assert_eq!(r.lo, Some(0));
        assert_eq!(r.hi, None, "unbounded arg → unbounded log2");
    }

    #[test]
    fn log2_simplify_folds_constants() {
        assert_eq!(
            SExpr::log2(SExpr::Const(8)).simplify(),
            SExpr::Const(3)
        );
        assert_eq!(
            SExpr::log2(SExpr::Const(0)).simplify(),
            SExpr::Const(0)
        );
        // Non-constant arg survives simplification.
        let e = SExpr::log2(SExpr::var("n")).simplify();
        assert_eq!(e.render(), "log2(n)");
        // `log2(unknown)` absorbs to `Unknown`.
        assert_eq!(
            SExpr::log2(SExpr::unknown()).simplify(),
            SExpr::Unknown
        );
    }
}
