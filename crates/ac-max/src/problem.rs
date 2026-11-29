//! Maximization problem model (design doc §8.1 inputs).
//!
//! A [`MaxProblem`] is the engine's input: an [`Objective`] plus the
//! constraint fragment the maximizer understands — scalar integer boxes,
//! one item-sum group (`T` identical items `x_i ∈ [a,b]`, `Σ x_i ≤ S`),
//! and monomial product constraints `Π v_j^{e_j} ≤ P`.
//!
//! Constraints the lowering cannot interpret are *dropped*, which only
//! enlarges the feasible domain: every reported upper bound stays safe
//! (a bound over a superset bounds the true domain), while feasible
//! lower bounds are withheld whenever uninterpreted constraints remain
//! ([`crate::MaxOutcome::has_unverified_constraints`]).

use std::collections::BTreeMap;

use crate::cost::Objective;

/// Inclusive integer box bounds of one scalar variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarBounds {
    /// Variable name as used in the objective.
    pub name: String,
    /// Inclusive lower bound.
    pub lo: i128,
    /// Inclusive upper bound.
    pub hi: i128,
}

/// The sum fragment (spike Model A): `count` items, each an integer in
/// `[item_lo, item_hi]`, with `Σ x_i <= sum_bound`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SumGroup {
    /// Item count range, inclusive: `count ∈ [count_lo, count_hi]`.
    pub count_lo: i128,
    /// See [`SumGroup::count_lo`].
    pub count_hi: i128,
    /// Per-item lower bound `a`.
    pub item_lo: i128,
    /// Per-item upper bound `b`.
    pub item_hi: i128,
    /// Sum bound `S`: `Σ x_i <= S` (or `< S` when `sum_strict`).
    pub sum_bound: i128,
    /// Whether the sum constraint is strict (`<` rather than `<=`).
    pub sum_strict: bool,
    /// Base name of the item variable, matching `sum(name, ...)` in the
    /// objective (e.g. `N` for spec items `N_i`).
    pub item_var: String,
}

/// A monomial product constraint `Π var^exp <= limit` (spike Model B).
///
/// `limit` is a real bound; `strict` records `<` versus `<=`. Exponents
/// may be negative (e.g. `N <= H*W` becomes `N·H⁻¹·W⁻¹ <= 1`).
#[derive(Debug, Clone, PartialEq)]
pub struct ProductConstraint {
    /// Variable -> integer exponent (nonzero).
    pub factors: BTreeMap<String, i64>,
    /// Right-hand bound `P`.
    pub limit: f64,
    /// Whether the constraint is strict (`< P`).
    pub strict: bool,
}

/// The complete maximization input.
#[derive(Debug, Clone)]
pub struct MaxProblem {
    /// Scalar variables with inclusive integer bounds.
    pub variables: Vec<VarBounds>,
    /// Optional item-sum group (at most one supported).
    pub items: Option<SumGroup>,
    /// Monomial product constraints over scalar variables.
    pub products: Vec<ProductConstraint>,
    /// Objective cost expression.
    pub objective: Objective,
    /// Human-readable descriptions of constraints that were dropped
    /// because the fragment does not support them. Non-empty means the
    /// feasible domain was relaxed: upper bounds remain safe, lower
    /// bounds are suppressed.
    pub unresolved: Vec<String>,
}

impl MaxProblem {
    /// Box bounds lookup by variable name.
    #[must_use]
    pub fn bounds_of(&self, name: &str) -> Option<&VarBounds> {
        self.variables.iter().find(|v| v.name == name)
    }

    /// Whether any constraint was dropped during lowering.
    #[must_use]
    pub fn has_unverified_constraints(&self) -> bool {
        !self.unresolved.is_empty()
    }

    /// Item variable names declared by the objective's `sum(...)` parts.
    #[must_use]
    pub fn objective_item_vars(&self) -> Vec<&str> {
        self.objective
            .item_terms
            .keys()
            .map(String::as_str)
            .collect()
    }
}
