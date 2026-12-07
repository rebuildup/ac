//! `ac-resource`: static resource analysis core over the `ac-frontend`
//! Program IR (issue #200, RA2-3; design doc
//! `docs/requirements/static-resource-analysis-design-v0.2.1.md` §5.1,
//! §6.2.1, §7, §12.3).
//!
//! The crate performs abstract interpretation — interval ranges for
//! scalars, symbolic [`SExpr`] cost/size expressions, tracked aggregate
//! allocations with separate container-length and nested-family member
//! sums, affine loop-induction trip counts, and termination/overflow
//! propagation — then emits [`ac_analysis::BoundResult`]s with evidence
//! and assumptions. It is a library crate: nothing here is wired into
//! the `ac` CLI yet.
//!
//! # Module map
//!
//! - [`range`]: [`ScalarRange`] interval arithmetic over `i128`.
//! - [`sexpr`]: symbolic expressions (affine ops, `Sum`, `NonNeg`,
//!   `DivFloor`) with interval evaluation.
//! - [`domain`]: allocation/abstract-value domain (`AllocInfo`,
//!   `AbsValue`, `PlaceKey`).
//! - [`state`]: [`AbsState`] threaded through execution; joins,
//!   accumulators, assumption/evidence collection.
//! - [`library`]: recognized std container ops → aggregate deltas
//!   (design doc §6.2.1).
//! - [`exec`]: structured interpreter over `Block`/`Instr`.
//! - [`loopbound`]: loop guard detection, induction, symbolic
//!   single-pass trip-count execution.
//! - [`analyze`]: [`Analyzer`] driver, call graph, [`FnSummary`]s.
//! - [`report`]: [`BoundResult`] emission.

pub mod analyze;
pub mod budget;
pub mod domain;
pub mod exec;
pub mod loopbound;
pub mod range;
pub mod report;
pub mod sexpr;
pub mod state;
pub mod stdlib;

pub use stdlib::{library, library_registry};

pub use analyze::Analyzer;
pub use budget::AnalysisBudget;
pub use report::{analyze_program, analyze_program_with_budget};
pub use state::{AbsState, FnSummary};
