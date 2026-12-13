//! Common services shared by the session layer and both domain engines.
//!
//! Ownership follows `docs/requirements/architecture.md` §2 and §7: these
//! services sit below the session and domain layers and must not depend on
//! domain types — they exchange events and identifiers instead. Each module
//! names the work unit that fills in its behavior.
//!
//! - [`data`]: SQLite connection, WAL/`BEGIN IMMEDIATE` discipline, and the
//!   schema v1 migration set. Issue #18.
//! - [`store`]: the persistence facade — database + data dir + event bus.
//!   Issue #18.
//! - [`repos`]: typed CRUD over sessions, submissions, jobs, experiments,
//!   trials, cache metadata, file references, and meta. Issue #18.
//! - [`events`]: append-only event log with subscribe-after-seq reads and
//!   an in-memory notify seam for the IPC event stream (#16). Issue #18.
//! - [`files`]: SHA-256/size fingerprints for file source-of-truth
//!   artifacts. Issue #18.
//! - [`paths`]: project-local data directory and project-root resolution.
//!   Issue #18; ownership boundary revised by issue #480.
//! - [`jobs`]: process execution, scheduling, cancellation, recovery. Issue #20.
//! - [`network`]: `AtCoder` communication, auth, shared cache. Issue #19.
//! - [`submit`]: submission pipeline, provenance, evidence. Issue #21.
//! - [`capture`]: recording and evidence artifacts via external engines. Issue #38.

pub mod capture;
pub mod jobs;
pub mod network;
pub mod paths;
pub mod problem_ref;
pub mod storage;
pub mod submit;
pub mod unit_layout;
pub mod work_unit;

pub use problem_ref::ProblemRef;
pub use storage::{data, events, files, repos, store};
pub use unit_layout::{
    UnitLayout, UnitPaths, layout_paths, paths_for_located, standalone_paths, unit_paths,
    workspace_layout,
};
pub use work_unit::{OfficialAttachment, SourceBinding, WorkUnitBinding};
