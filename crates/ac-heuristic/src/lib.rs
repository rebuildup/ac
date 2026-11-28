//! Heuristic competition domain (AHC short/long-term, interactive, division
//! based): evaluation toolsets, seed sets, candidates, experiments, trials,
//! scores, baselines, comparisons, sweeps, and visualizations.
//!
//! This crate owns the Heuristic-side state model described in
//! `docs/requirements/architecture.md` §2 — an independent domain that must
//! never depend on `ac-algorithm`, `ac-session`, `ac-daemon`, or any client.
//! Evaluation semantics are delegated to official contest tools
//! (ADR-0004, spike #11); this crate models the experiment contracts around
//! them.
//!
//! Types here are the domain skeleton for issue #15. Execution, statistics,
//! and UI-facing behavior land in the P2-H/P3 work units; persisted schema
//! is owned by issue #18.

pub mod baseline;
pub mod candidate;
pub mod comparison;
pub mod evaluation;
pub mod experiment;
pub mod ids;
pub mod score;
pub mod seed_set;
pub mod sweep;
pub mod toolset;
pub mod trial;
pub mod visualization;
