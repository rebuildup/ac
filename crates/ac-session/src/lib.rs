//! Competition sessions: the association of contest, division, account,
//! workspace, rules, and jobs that clients operate through (C-02).
//!
//! This crate sits between clients and the domain engines per
//! `docs/requirements/architecture.md` §7: clients never reference domain
//! crates directly, and domain engines never reference this crate. It
//! depends on [`ac_services`] for shared primitives.
//!
//! Modules:
//!
//! - [`session`]: the [`ContestSession`] aggregate — identity, lifecycle
//!   phase, participation mode, contest binding, workspace, rules state,
//!   and job association.
//! - [`registry`]: the store-backed owner of all sessions; every
//!   mutation is persisted so daemon restarts restore state verbatim.
//! - [`resolve`]: target resolution from explicit session, cwd, and
//!   editing-file hints — ambiguous targets always require an explicit
//!   session, and submission resolution is deliberately stricter.
//! - [`paths`]: canonical path normalization shared by workspace identity
//!   and target resolution (symlink-tolerant).
//! - [`rules`]: contest kind, division, period, and the versioned rules
//!   document state, including the explicit "rules unknown" case.
//! - [`clock`]: local vs server-synced time for contest start/end
//!   detection.
//! - [`store`]: the persistence seam implemented by issue #18's SQLite
//!   schema; [`store::InMemorySessionStore`] covers tests and embeds.
//!
//! Edges to `ac-algorithm` and `ac-heuristic` remain absent: resolution
//! stays at session granularity (which session, which in-workspace
//! subject) and problem-level target types land with the consumers that
//! need them (#22 CLI, #23 workspace layout).

pub mod clock;
pub mod paths;
pub mod registry;
pub mod resolve;
pub mod rules;
pub mod session;
pub mod sqlite;
pub mod store;
