//! Handwritten cost-expression maximization engine (issue #140, RA1-2).
//!
//! Computes safe upper bounds and feasible lower bounds for objective cost
//! expressions under problem-specific constraints (sum / box / product),
//! following the layered design of design doc
//! `docs/requirements/static-resource-analysis-design-v0.2.1.md` §8 and the
//! adoption decisions of ADR-0009 D-3 / ADR-0010 D-1/D-2:
//!
//! - Layer 1 (`layer1`): algebraic engine — term curvature decomposition,
//!   convex water-filling, concave Jensen bound, joint-R rule, full integer
//!   enumeration over a variable item count.
//! - Layer 2 (`layer2`): exact vertex enumeration in log space for
//!   monomial objectives under monomial product constraints.
//! - Layer 3 (`layer3`): interval branch-and-bound with a node budget;
//!   budget exhaustion returns the maximum live-node upper bound, which is
//!   still a safe upper bound.
//!
//! Results are reported through the [`ac_analysis::BoundResult`] contract.
//! Bounds computed with binary floating point and outward epsilon margins
//! (f64 + 1e-9, per spike E3) are *empirical* and unproven: they are
//! reported with [`ac_analysis::Derivation::Empirical`] and can never pose
//! as sound bounds (ADR-0010 D-2). Pure integer paths produce sound
//! `Exact`/`Interval`/`UpperBound` results.
//!
//! Boundary (R9, ADR-0008 D-2): pure library — no OJ/session/CLI/TUI
//! dependencies, no SMT solver.

// Bounds travel as exact `i128` while evaluations happen in `f64` interval
// arithmetic; these casts are the domain itself, and every rounding-sensitive
// path is guarded by outward margins (ADR-0010 D-2).
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_lossless,
    // Interval endpoints and exponents are conventionally single letters.
    clippy::many_single_char_names
)]

pub mod cost;
pub(crate) mod interval;
pub mod layer1;
pub mod layer2;
pub mod layer3;
pub mod lower;
pub mod problem;
pub mod result;

pub use cost::{CostExpr, Factor, Objective, Term};
pub use problem::{MaxProblem, ProductConstraint, SumGroup};
pub use result::{MaxOutcome, maximize};
