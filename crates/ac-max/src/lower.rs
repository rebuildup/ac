//! Lowering: `ac-spec` constraints -> [`MaxProblem`] (design doc §8.1).
//!
//! Supported fragment:
//!
//! - scalar box bounds `c1 <= x <= c2` (integer, constant bounds),
//! - per-item box bounds under `ForAll` binders (`1 <= A_i <= 10^9`),
//! - one `sum(i, lo, hi, A_i) <= S` item-sum constraint,
//! - monomial product constraints `Π v^e <= P` over scalar variables,
//! - `Domain` value sets that form a contiguous integer interval.
//!
//! Everything else (`Or`, `Implies`, `GlobalPredicate`, `Unknown`,
//! non-constant bounds, non-monomial comparisons, extra sum groups, ...)
//! is *dropped* and recorded in [`MaxProblem::unresolved`]: the relaxed
//! domain only enlarges the feasible set, so upper bounds stay safe while
//! feasible lower bounds are suppressed.

use std::collections::BTreeMap;

use ac_spec::expr::Expr;
use ac_spec::spec::{Constraint, ProblemSpec, RelOp};

use crate::cost::Objective;
use crate::problem::{MaxProblem, ProductConstraint, SumGroup, VarBounds};

/// Lowers `spec.constraints` into a [`MaxProblem`] for `objective`.
///
/// The objective is taken as given (handwritten cost expression); this
/// function only interprets the constraint side. Unsupported constraints
/// land in [`MaxProblem::unresolved`].
#[must_use]
pub fn lower(spec: &ProblemSpec, objective: &Objective) -> MaxProblem {
    let mut st = LowerState::default();
    for c in &spec.constraints {
        st.walk(c);
    }
    st.finish(objective)
}

#[derive(Default)]
struct LowerState {
    /// Scalar variable -> inclusive (lo, hi).
    scalar_bounds: BTreeMap<String, (i128, i128)>,
    /// Item family base -> inclusive (lo, hi) over item values.
    item_bounds: BTreeMap<String, (i128, i128)>,
    /// Raw `sum(...) <= const` candidates (before picking one group).
    sums: Vec<SumCandidate>,
    /// Raw comparisons that may be monomial product constraints.
    product_candidates: Vec<(Expr, RelOp, Expr)>,
    /// `Domain` constraints on indexed families, keyed by display symbol,
    /// resolved against item families in `finish`.
    pending_item_domains: BTreeMap<String, (i128, i128)>,
    /// Constraints that could not be interpreted at all.
    unresolved: Vec<String>,
}

struct SumCandidate {
    /// Item family base name.
    item_var: String,
    /// Sum index lower bound expr.
    lo: Expr,
    /// Sum index upper bound expr.
    hi: Expr,
    /// Effective integer sum bound (`S` for `<=`, `S-1` for `<`).
    bound: i128,
}

impl LowerState {
    fn walk(&mut self, c: &Constraint) {
        match c {
            Constraint::And { items, .. } => {
                for it in items {
                    self.walk(it);
                }
            }
            Constraint::Compare { lhs, op, rhs, .. } => self.compare(lhs, *op, rhs),
            Constraint::ForAll {
                binders, predicate, ..
            } => self.for_all(binders, predicate),
            Constraint::Domain { symbol, values, .. } => self.domain(symbol, values),
            other => self
                .unresolved
                .push(format!("unsupported constraint kind: {}", kind_name(other))),
        }
    }

    fn unresolved_note(&mut self, what: &str) {
        self.unresolved.push(what.to_owned());
    }

    /// A `lhs op rhs` comparison: box bound, sum bound, or product
    /// candidate, in that order of preference.
    fn compare(&mut self, lhs: &Expr, op: RelOp, rhs: &Expr) {
        // Box bound: `var <= const` style on a scalar variable.
        let mut boxed = false;
        for (var, is_lo, val) in box_bounds(lhs, op, rhs) {
            boxed = true;
            self.add_scalar_bound(&var, is_lo, val);
        }
        if boxed {
            // A comparison can still carry extra meaning (e.g. `x <= y+1`
            // isn't boxed at all); pure box compares are fully consumed.
            // Sum/product shapes are only tried when nothing boxed.
            return;
        }
        // Sum constraint: `sum(...) <= const` (either side).
        if let Some(s) = Self::sum_candidate(lhs, op, rhs) {
            self.sums.push(s);
            return;
        }
        if let Some(s) = Self::sum_candidate(rhs, flip_op(op), lhs) {
            self.sums.push(s);
            return;
        }
        // Anything else may be a monomial product constraint; keep raw.
        self.product_candidates.push((lhs.clone(), op, rhs.clone()));
    }

    /// `forall i in [lo,hi]: predicate` — per-item bounds on indexed
    /// families. Only single-binder ranges are supported.
    fn for_all(&mut self, binders: &[ac_spec::spec::IndexRange], predicate: &Constraint) {
        if binders.len() != 1 {
            self.unresolved_note("ForAll with multiple binders is unsupported");
            return;
        }
        let binder = &binders[0].var;
        match predicate {
            Constraint::And { items, .. } => {
                for it in items {
                    self.for_all_predicate(binder, it);
                }
            }
            other => self.for_all_predicate(binder, other),
        }
    }

    fn for_all_predicate(&mut self, binder: &str, c: &Constraint) {
        match c {
            Constraint::And { items, .. } => {
                for it in items {
                    self.for_all_predicate(binder, it);
                }
            }
            Constraint::Compare { lhs, op, rhs, .. } => {
                let mut consumed = false;
                for (is_lo, val, base) in item_bounds(lhs, *op, rhs, binder) {
                    consumed = true;
                    self.add_item_bound(&base, is_lo, val);
                }
                if !consumed {
                    self.unresolved_note("ForAll predicate is not an item box bound");
                }
            }
            other => self.unresolved_note(&format!(
                "unsupported ForAll predicate: {}",
                kind_name(other)
            )),
        }
    }

    /// `symbol in {v...}` explicit domain.
    fn domain(&mut self, symbol: &str, values: &[Expr]) {
        // Indexed-family domain (`A_i in {...}`) tightens item bounds;
        // scalar domain tightens scalar bounds. Only contiguous integer
        // sets are representable — anything else is a relaxation recorded
        // as unresolved so lower bounds stay suppressed.
        let ints: Option<Vec<i128>> = values.iter().map(Expr::as_int).collect();
        let Some(ints) = ints else {
            self.unresolved_note(&format!("non-integer domain on {symbol}"));
            return;
        };
        if ints.is_empty() {
            self.unresolved_note(&format!("empty domain on {symbol}"));
            return;
        }
        let mut sorted = ints;
        sorted.sort_unstable();
        sorted.dedup();
        let lo = sorted[0];
        let hi = sorted[sorted.len() - 1];
        let contiguous = hi - lo == sorted.len() as i128 - 1;
        if !contiguous {
            self.unresolved_note(&format!(
                "non-contiguous domain on {symbol} relaxed to [{lo},{hi}]"
            ));
        }
        if item_base_of(symbol).is_some() {
            self.pending_item_domains
                .entry(symbol.to_owned())
                .or_insert((lo, hi));
        } else {
            self.add_scalar_bound(symbol, true, lo);
            self.add_scalar_bound(symbol, false, hi);
        }
    }

    fn add_scalar_bound(&mut self, name: &str, is_lo: bool, val: i128) {
        let e = self
            .scalar_bounds
            .entry(name.to_owned())
            .or_insert((i128::MIN, i128::MAX));
        if is_lo {
            e.0 = e.0.max(val);
        } else {
            e.1 = e.1.min(val);
        }
    }

    fn add_item_bound(&mut self, base: &str, is_lo: bool, val: i128) {
        let e = self
            .item_bounds
            .entry(base.to_owned())
            .or_insert((i128::MIN, i128::MAX));
        if is_lo {
            e.0 = e.0.max(val);
        } else {
            e.1 = e.1.min(val);
        }
    }

    /// `sum(i, lo, hi, body) <= S` on either side of `op`.
    /// Returns the candidate when `lhs` is the sum and `rhs` the bound.
    fn sum_candidate(lhs: &Expr, op: RelOp, rhs: &Expr) -> Option<SumCandidate> {
        let Expr::Sum {
            index,
            lo,
            hi,
            body,
        } = lhs
        else {
            return None;
        };
        // Only `<=` / `<` bounds the sum above.
        let bound = match op {
            RelOp::Le => const_eval(rhs)?,
            RelOp::Lt => const_eval(rhs)?.checked_sub(1)?,
            _ => return None,
        };
        // Body must be exactly the indexed item variable.
        let Expr::Var(v) = body.as_ref() else {
            return None;
        };
        if v.indices.len() != 1 {
            return None;
        }
        let Expr::Var(idx) = &v.indices[0] else {
            return None;
        };
        if idx.base != *index || !idx.indices.is_empty() {
            return None;
        }
        Some(SumCandidate {
            item_var: v.base.clone(),
            lo: (**lo).clone(),
            hi: (**hi).clone(),
            bound,
        })
    }

    /// Assemble the final problem.
    fn finish(mut self, objective: &Objective) -> MaxProblem {
        // Apply pending item domains to their families.
        for (symbol, (lo, hi)) in self.pending_item_domains.clone() {
            if let Some(base) = item_base_of(&symbol) {
                let e = self.item_bounds.entry(base.to_owned()).or_insert((lo, hi));
                e.0 = e.0.max(lo);
                e.1 = e.1.min(hi);
            }
        }

        // Resolve sum candidates into at most one SumGroup.
        let mut group: Option<SumGroup> = None;
        for s in std::mem::take(&mut self.sums) {
            let Some((count_lo, count_hi)) = self.count_range(&s) else {
                self.unresolved_note(&format!("sum over {} has non-constant count", s.item_var));
                continue;
            };
            let Some(&(a, b)) = self.item_bounds.get(&s.item_var) else {
                self.unresolved_note(&format!("sum over {} has no per-item bounds", s.item_var));
                continue;
            };
            if a == i128::MIN || b == i128::MAX {
                self.unresolved_note(&format!(
                    "sum over {} has only one-sided per-item bounds",
                    s.item_var
                ));
                continue;
            }
            match &mut group {
                None => {
                    group = Some(SumGroup {
                        count_lo,
                        count_hi,
                        item_lo: a,
                        item_hi: b,
                        sum_bound: s.bound,
                        sum_strict: false,
                        item_var: s.item_var.clone(),
                    });
                }
                Some(g) if g.item_var == s.item_var => {
                    // Intersect: tighter sum bound wins (integer domain,
                    // strictness already folded into `bound`).
                    if s.bound < g.sum_bound {
                        g.sum_bound = s.bound;
                    }
                    g.count_lo = g.count_lo.max(count_lo);
                    g.count_hi = g.count_hi.min(count_hi);
                    g.item_lo = g.item_lo.max(a);
                    g.item_hi = g.item_hi.min(b);
                }
                Some(_) => self.unresolved_note(&format!(
                    "additional sum group over {} unsupported",
                    s.item_var
                )),
            }
        }

        // Scalar variables actually needed: objective scalar terms and
        // product-constraint variables.
        let mut needed: Vec<String> = Vec::new();
        for t in &objective.terms {
            for v in t.vars() {
                if !needed.iter().any(|n| n == v) {
                    needed.push(v.to_owned());
                }
            }
        }

        // Product constraints: interpret each raw comparison as
        // `Π v^e <= P`; drop uninterpretable ones.
        let mut products = Vec::new();
        for (lhs, op, rhs) in std::mem::take(&mut self.product_candidates) {
            match product_constraint(&lhs, op, &rhs) {
                Ok(Some(p)) => {
                    for v in p.factors.keys() {
                        if !needed.iter().any(|n| n == v) {
                            needed.push(v.clone());
                        }
                    }
                    products.push(p);
                }
                Ok(None) => {} // trivially true / constant-folded
                Err(why) => self.unresolved_note(&why),
            }
        }

        // Box bounds for needed variables.
        let mut variables = Vec::new();
        for name in needed {
            match self.scalar_bounds.get(&name) {
                Some(&(lo, hi)) if lo != i128::MIN && hi != i128::MAX && lo <= hi => {
                    variables.push(VarBounds { name, lo, hi });
                }
                Some(&(lo, hi)) if lo > hi => {
                    self.unresolved_note(&format!("empty box for variable {name}"));
                }
                _ => self.unresolved_note(&format!("variable {name} has no bounds")),
            }
        }

        MaxProblem {
            variables,
            items: group,
            products,
            objective: objective.clone(),
            unresolved: self.unresolved,
        }
    }

    /// Item count range from a sum candidate's index bounds.
    fn count_range(&self, s: &SumCandidate) -> Option<(i128, i128)> {
        let lo = const_eval(&s.lo)?;
        if let Some(hi) = const_eval(&s.hi) {
            Some((hi - lo + 1, hi - lo + 1))
        } else {
            // `hi` may be a scalar variable (e.g. `T`): borrow its box.
            let Expr::Var(v) = &s.hi else {
                return None;
            };
            if !v.indices.is_empty() {
                return None;
            }
            let &(tlo, thi) = self.scalar_bounds.get(&v.base)?;
            if tlo == i128::MIN || thi == i128::MAX {
                return None;
            }
            Some((tlo - lo + 1, thi - lo + 1))
        }
    }
}

// ---------------------------------------------------------------------------
// Constraint interpretation helpers
// ---------------------------------------------------------------------------

fn kind_name(c: &Constraint) -> &'static str {
    match c {
        Constraint::Compare { .. } => "compare",
        Constraint::And { .. } => "and",
        Constraint::Or { .. } => "or",
        Constraint::Implies { .. } => "implies",
        Constraint::ForAll { .. } => "forall",
        Constraint::Domain { .. } => "domain",
        Constraint::GlobalPredicate { .. } => "global_predicate",
        Constraint::Unknown { .. } => "unknown",
    }
}

fn flip_op(op: RelOp) -> RelOp {
    match op {
        RelOp::Lt => RelOp::Gt,
        RelOp::Le => RelOp::Ge,
        RelOp::Gt => RelOp::Lt,
        RelOp::Ge => RelOp::Le,
        RelOp::Eq => RelOp::Eq,
        RelOp::Ne => RelOp::Ne,
    }
}

/// Constant-fold an [`Expr`] to `i128`. Only closed integer arithmetic is
/// accepted — variables, sums, lengths, sets, and non-exact division all
/// return `None`.
#[must_use]
pub fn const_eval(e: &Expr) -> Option<i128> {
    match e {
        Expr::Int(i) => i.as_str().parse().ok(),
        Expr::Add(xs) => xs
            .iter()
            .try_fold(0i128, |a, x| a.checked_add(const_eval(x)?)),
        Expr::Mul(xs) => xs
            .iter()
            .try_fold(1i128, |a, x| a.checked_mul(const_eval(x)?)),
        Expr::Neg(x) => const_eval(x)?.checked_neg(),
        Expr::Abs(x) => const_eval(x).map(i128::abs),
        Expr::Div { lhs, rhs } => {
            let (a, b) = (const_eval(lhs)?, const_eval(rhs)?);
            if b != 0 && a % b == 0 {
                a.checked_div(b)
            } else {
                None
            }
        }
        Expr::Pow { lhs, rhs } => {
            let (a, b) = (const_eval(lhs)?, const_eval(rhs)?);
            if (0..=8).contains(&b) {
                a.checked_pow(u32::try_from(b).ok()?)
            } else {
                None
            }
        }
        Expr::Min(xs) => xs.iter().filter_map(const_eval).min(),
        Expr::Max(xs) => xs.iter().filter_map(const_eval).max(),
        _ => None,
    }
}

/// Scalar variable reference (no indices) -> name.
fn scalar_var(e: &Expr) -> Option<&str> {
    match e {
        Expr::Var(v) if v.indices.is_empty() => Some(v.base.as_str()),
        _ => None,
    }
}

/// Extract box bounds `(name, is_lower, value)` from `lhs op rhs` where
/// one side is a scalar variable and the other a constant.
fn box_bounds(lhs: &Expr, op: RelOp, rhs: &Expr) -> Vec<(String, bool, i128)> {
    let mut out = Vec::new();
    // var on the left.
    if let Some(name) = scalar_var(lhs) {
        if let Some(c) = const_eval(rhs) {
            out.extend(var_op_const(name, op, c));
            return out;
        }
    }
    // const on the left, var on the right: flip the operator.
    if let Some(name) = scalar_var(rhs) {
        if let Some(c) = const_eval(lhs) {
            out.extend(var_op_const(name, flip_op(op), c));
        }
    }
    out
}

/// `var op c` -> bound entries. `is_lo = true` marks a lower bound.
fn var_op_const(name: &str, op: RelOp, c: i128) -> Vec<(String, bool, i128)> {
    match op {
        RelOp::Le => vec![(name.to_owned(), false, c)],
        RelOp::Lt => c
            .checked_sub(1)
            .map_or_else(Vec::new, |v| vec![(name.to_owned(), false, v)]),
        RelOp::Ge => vec![(name.to_owned(), true, c)],
        RelOp::Gt => c
            .checked_add(1)
            .map_or_else(Vec::new, |v| vec![(name.to_owned(), true, v)]),
        RelOp::Eq => vec![(name.to_owned(), true, c), (name.to_owned(), false, c)],
        RelOp::Ne => Vec::new(),
    }
}

/// Extract per-item bounds `(is_lower, value, family_base)` from
/// `lhs op rhs` inside a `ForAll` over `binder`.
fn item_bounds(lhs: &Expr, op: RelOp, rhs: &Expr, binder: &str) -> Vec<(bool, i128, String)> {
    let mut out = Vec::new();
    for (var_side, const_side, eff_op) in [(lhs, rhs, op), (rhs, lhs, flip_op(op))] {
        let Expr::Var(v) = var_side else {
            continue;
        };
        if v.indices.len() != 1 {
            continue;
        }
        let Expr::Var(idx) = &v.indices[0] else {
            continue;
        };
        if idx.base != binder || !idx.indices.is_empty() {
            continue;
        }
        let Some(c) = const_eval(const_side) else {
            continue;
        };
        for (is_lo, val) in var_op_const("", eff_op, c)
            .into_iter()
            .map(|(_, l, v)| (l, v))
            .collect::<Vec<_>>()
        {
            out.push((is_lo, val, v.base.clone()));
        }
    }
    out
}

/// Item-family base for a `Domain` symbol like `A_i`: a trailing
/// `_<index>` marks an item reference; the base is the family name.
fn item_base_of(symbol: &str) -> Option<&str> {
    let (base, rest) = symbol.rsplit_once('_')?;
    if base.is_empty() || rest.is_empty() {
        return None;
    }
    // The remainder must look like an index (`i`, `i,j`, `{i,j}`).
    if rest
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == ',' || c == '{' || c == '}')
    {
        Some(base)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Monomial product constraints
// ---------------------------------------------------------------------------

/// A monomial `c * Π var^exp` extracted from an [`Expr`].
struct Monomial {
    /// Variable -> exponent.
    exps: BTreeMap<String, i64>,
    /// Positive constant factor (as f64 for the real bound `P`).
    konst: f64,
}

/// Extract a monomial from `e`; `None` for non-monomial shapes.
fn monomial(e: &Expr) -> Option<Monomial> {
    match e {
        Expr::Int(i) => Some(Monomial {
            exps: BTreeMap::new(),
            konst: i.as_str().parse::<f64>().ok()?,
        }),
        Expr::Var(v) if v.indices.is_empty() => {
            let mut exps = BTreeMap::new();
            *exps.entry(v.base.clone()).or_insert(0) += 1;
            Some(Monomial { exps, konst: 1.0 })
        }
        Expr::Mul(xs) => {
            let mut acc = Monomial {
                exps: BTreeMap::new(),
                konst: 1.0,
            };
            for x in xs {
                let m = monomial(x)?;
                for (v, e) in m.exps {
                    *acc.exps.entry(v).or_insert(0) += e;
                }
                acc.konst *= m.konst;
            }
            Some(acc)
        }
        Expr::Pow { lhs, rhs } => {
            // `(monomial)^k` — only integer exponents on a single var or
            // a var base keep this in the fragment.
            let k = const_eval(rhs)?;
            let ik = i64::try_from(k).ok()?;
            match lhs.as_ref() {
                Expr::Var(v) if v.indices.is_empty() => {
                    let mut exps = BTreeMap::new();
                    *exps.entry(v.base.clone()).or_insert(0) += ik;
                    Some(Monomial { exps, konst: 1.0 })
                }
                _ => None,
            }
        }
        Expr::Div { lhs, rhs } => {
            let mut a = monomial(lhs)?;
            let b = monomial(rhs)?;
            for (v, e) in b.exps {
                *a.exps.entry(v).or_insert(0) -= e;
            }
            if b.konst == 0.0 {
                return None;
            }
            a.konst /= b.konst;
            Some(a)
        }
        Expr::Neg(_)
        | Expr::Add(_)
        | Expr::Min(_)
        | Expr::Max(_)
        | Expr::Abs(_)
        | Expr::Sum { .. }
        | Expr::Prod { .. }
        | Expr::Len { .. }
        | Expr::Set(_)
        | Expr::Tuple(_)
        | Expr::Var(_) => None,
    }
}

/// Interpret `lhs op rhs` as `Π v^e <= P`. Returns:
/// - `Ok(Some(p))`: a product constraint,
/// - `Ok(None)`: comparison trivially true / constant — dropped silently,
/// - `Err(why)`: uninterpretable — recorded as unresolved.
fn product_constraint(
    lhs: &Expr,
    op: RelOp,
    rhs: &Expr,
) -> Result<Option<ProductConstraint>, String> {
    // Normalize to `lhs <= rhs`.
    let (l, r, strict) = match op {
        RelOp::Le => (lhs, rhs, false),
        RelOp::Lt => (lhs, rhs, true),
        RelOp::Ge => (rhs, lhs, false),
        RelOp::Gt => (rhs, lhs, true),
        // `==` on non-box shapes and `!=` stay unresolved: encoding them
        // as one-sided inequalities would silently relax (or wrongly
        // tighten) the domain.
        RelOp::Eq | RelOp::Ne => {
            return Err(format!("{op:?} product constraint unsupported"));
        }
    };
    let ml = monomial(l).ok_or_else(|| "left side is not a monomial".to_owned())?;
    let mr = monomial(r).ok_or_else(|| "right side is not a monomial".to_owned())?;
    // ml * cl <= mr * cr  <=>  Π v^(ml-mr) <= cr/cl, requires cl,cr > 0.
    if ml.konst <= 0.0 || mr.konst <= 0.0 {
        return Err("product constraint with non-positive constant".to_owned());
    }
    let mut exps: BTreeMap<String, i64> = BTreeMap::new();
    for (v, e) in ml.exps {
        *exps.entry(v).or_insert(0) += e;
    }
    for (v, e) in mr.exps {
        *exps.entry(v).or_insert(0) -= e;
    }
    exps.retain(|_, e| *e != 0);
    if exps.is_empty() {
        // Pure constant comparison: evaluate and drop if true.
        let lhs_v = ml.konst;
        let rhs_v = mr.konst;
        let ok = if strict {
            lhs_v < rhs_v
        } else {
            lhs_v <= rhs_v
        };
        return if ok {
            Ok(None)
        } else {
            Err("constant-false product constraint (empty domain unsupported)".to_owned())
        };
    }
    Ok(Some(ProductConstraint {
        factors: exps,
        limit: mr.konst / ml.konst,
        strict,
    }))
}
