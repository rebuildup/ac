//! Common services shared by the session layer and both domain engines.
//!
//! Ownership follows `docs/requirements/architecture.md` §2 and §7: these
//! services sit below the session and domain layers and must not depend on
//! domain types — they exchange events and identifiers instead. Each module
//! names the work unit that fills in its behavior.
//!
//! - [`data`]: persistent state (SQLite + regular files). Issue #18.
//! - [`jobs`]: process execution, scheduling, cancellation, recovery. Issue #20.
//! - [`network`]: `AtCoder` communication, auth, shared cache. Issue #19.
//! - [`submit`]: submission pipeline, provenance, evidence. Issue #21.
//! - [`capture`]: recording and evidence artifacts via external engines. Issue #38.

pub mod capture;
pub mod data;
pub mod jobs;
pub mod network;
pub mod submit;
