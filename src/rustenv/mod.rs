//! Official `AtCoder` Rust environment tracking (issue #869, ticket
//! #872).
//!
//! Three layers stay separate by contract:
//!
//! - **official sync data** — the verified snapshot of `AtCoder`'s
//!   published Rust judge environment, discovered from the official
//!   language list and install script, cached under
//!   `.atc/cache/rust-env.json` and backed by a bundled snapshot.
//! - **user settings** — `.atc/rust.toml` (ticket #871).
//! - **adopted environment** — the standard Cargo/rustup files each
//!   contest package carries (ticket #871).
//!
//! This module owns only the first layer: discovery, structural
//! verification, offline-capable persistence, and freshness. It
//! never executes the official install script — only the declared
//! data (manifest, flags, lock reference) is fetched and validated.

mod discover;
mod fetch;
mod lock;
mod model;
mod parse;
mod store;
mod sync;

pub use fetch::HttpFetch;
pub use model::EnvProvenance;
pub use sync::{status, sync_from_toml_url, sync_now};
