//! Algorithm competition domain (ABC/ARC/AGC etc.): tasks, cases,
//! local test runs, submissions, and practice attempts.
//!
//! This crate owns the Algorithm-side vocabulary the real pipelines
//! consume: case kinds and comparators ([`case`]), local verdicts
//! ([`verdict`]), input generation ([`generate`]), and output
//! comparison ([`compare`]). It depends only on the shared lower-layer
//! identity type and must never depend on `ac-heuristic`,
//! `ac-session`, `ac-daemon`, or any client — that direction is
//! enforced by the workspace dependency graph.
//!
//! Issue #498 convergence: the former skeleton record types
//! (`Solution`, `TestRun`, `Case`, `Submission`, `PracticeAttempt`)
//! duplicated the real execution and submission pipelines and were
//! removed. The pipelines are now the single models: local test runs
//! live with the test runner in the CLI crate, submissions live in
//! `ac-services`' submission pipeline, and official problem identity
//! is `ac_services::ProblemRef`.

pub mod case;
pub mod compare;
pub mod generate;
pub mod ids;
pub mod testcase_yaml;
pub mod verdict;
