//! Analysis budgets: hard limits that turn non-termination and memory
//! exhaustion into *degraded but sound* partial results (issue #202,
//! RA2-5 corpus evaluation).
//!
//! The abstract interpreter has no natural fixpoint iteration — it is a
//! single structured pass — but real Charon-lowered IR produces
//! symbolic [`SExpr`](crate::sexpr::SExpr) cost expressions and abstract
//! states whose size is unbounded: loop `Sum` wrappers, call-cost
//! substitution, and branch joins compound expression trees until a
//! single clone costs seconds and peak RSS reaches gigabytes.
//!
//! [`AnalysisBudget`] bounds four independent axes. Exhausting any of
//! them never produces a wrong bound: cost/size expressions degrade to
//! [`SExpr::Unknown`] (the lattice top), affected functions are marked
//! `may_diverge`/`unknown_cost` with a coverage gap, and remaining work
//! is skipped — i.e. precision is lost, never correctness.
//!
//! # Axes
//!
//! - `max_wall_time`: total wall-clock budget for one
//!   [`analyze_program_with_budget`](crate::report::analyze_program_with_budget)
//!   call. Checked periodically during execution; on expiry the
//!   in-flight function and all not-yet-analyzed functions degrade.
//! - `max_instrs_per_function`: abstract instructions executed per
//!   function body (counted at [`exec_block`](crate::exec::exec_block)
//!   granularity, including nested arm/loop-body passes). Bounds the
//!   work one function can do regardless of expression sizes.
//! - `max_expr_nodes`: per-`SExpr` node cap. Any stored expression
//!   larger than this is replaced by `Unknown` at the point it is
//!   produced or swept; expressions already inside the state are
//!   re-capped periodically as a backstop.
//! - `max_state_entries`: cap on `values + mem + allocs` entries in one
//!   abstract state. States are cloned per branch arm, so unbounded
//!   entry counts multiply memory quadratically.
//!
//! A field set to `0` is the *strictest* reading (nothing fits); use
//! [`AnalysisBudget::unlimited`] for the pre-budget behavior. Defaults
//! are deliberately generous: they only engage on inputs that would
//! otherwise not finish in practice.

use std::time::Duration;

/// Resource limits for one analysis run. See the module docs.
#[derive(Debug, Clone)]
pub struct AnalysisBudget {
    /// Total wall-clock budget for the whole `analyze_program` call.
    pub max_wall_time: Duration,
    /// Max abstract instructions executed per function.
    pub max_instrs_per_function: u64,
    /// Max AST nodes in any single stored [`SExpr`](crate::sexpr::SExpr).
    pub max_expr_nodes: usize,
    /// Max `values + mem + allocs` entries in one abstract state.
    pub max_state_entries: usize,
}

impl Default for AnalysisBudget {
    /// Conservative defaults: small fixtures (hundreds of instructions,
    /// exprs of tens of nodes) are nowhere near these limits, while the
    /// RA2-5 corpus blow-ups (millions of expr nodes, >300 s) are cut
    /// off early with degraded results.
    fn default() -> Self {
        Self {
            max_wall_time: Duration::from_secs(60),
            max_instrs_per_function: 65_536,
            max_expr_nodes: 8_192,
            max_state_entries: 16_384,
        }
    }
}

impl AnalysisBudget {
    /// No effective limits (pre-#202 behavior). Kept for callers that
    /// must reproduce historical results exactly; production entry
    /// points should use [`AnalysisBudget::default`].
    #[must_use]
    pub fn unlimited() -> Self {
        Self {
            max_wall_time: Duration::from_secs(u64::MAX / 4),
            max_instrs_per_function: u64::MAX,
            max_expr_nodes: usize::MAX,
            max_state_entries: usize::MAX,
        }
    }
}
