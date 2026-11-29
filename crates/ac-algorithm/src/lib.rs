//! Algorithm competition domain (ABC/ARC/AGC etc.): tasks, solutions, cases,
//! local test runs, submissions, and practice attempts.
//!
//! This crate owns the Algorithm-side state model and transitions described
//! in `docs/requirements/architecture.md` §2. It depends only on
//! [`ac_services`] for shared primitives such as [`ac_services::jobs::JobId`]
//! and must never depend on `ac-heuristic`, `ac-session`, `ac-daemon`, or
//! any client — that direction is enforced by the workspace dependency
//! graph.
//!
//! Types here are the domain skeleton for issue #15. Behavior (state
//! transitions, statistics, generation, comparison) lands in the P2-A work
//! units; persisted schema is owned by issue #18.

pub mod case;
pub mod compare;
pub mod generate;
pub mod ids;
pub mod practice;
pub mod solution;
pub mod submission;
pub mod test_run;
pub mod testcase_yaml;
pub mod verdict;
