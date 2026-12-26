//! Snapshot persistence for the official Rust environment.
//!
//! `.atc/cache/rust-env.json` holds the last *verified* payload plus
//! the most recent sync attempt — written atomically, gitignored via
//! the existing `cache/` entry. A bundled snapshot compiled into the
//! binary is the offline floor: it is never reported as freshly
//! verified official data.

use std::fs;
use std::path::PathBuf;

use sha2::{Digest, Sha256};

use crate::error::{AppError, Result};
use crate::state::{WorkspaceRoot, atomic_write};

use super::model::{EnvSnapshot, SNAPSHOT_SCHEMA};

/// Bundled snapshot shipped inside the binary (generated from the
/// official sources at release time; see `docs/`).
const BUNDLED: &str = include_str!("bundled.json");

/// `.atc/cache/rust-env.json` path.
#[must_use]
pub fn cache_file(root: &WorkspaceRoot) -> PathBuf {
    root.atc_dir().join("cache").join("rust-env.json")
}

/// Lowercase-hex SHA-256 — payload digests and lock checksums.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Digest of the canonical `env` serialization — stable because the
/// model uses ordered maps/vectors only.
#[must_use]
pub fn env_digest(env: &super::model::OfficialRustEnv) -> String {
    let bytes = serde_json::to_vec(env).unwrap_or_default();
    sha256_hex(&bytes)
}

/// Loads the cached snapshot; `None` when absent or malformed (a
/// corrupt cache degrades to bundled, never crashes consumers).
#[must_use]
pub fn load_snapshot(root: &WorkspaceRoot) -> Option<EnvSnapshot> {
    let text = fs::read_to_string(cache_file(root)).ok()?;
    let snapshot: EnvSnapshot = crate::json::from_str(&text).ok()?;
    (snapshot.schema == SNAPSHOT_SCHEMA).then_some(snapshot)
}

/// Atomically persists `snapshot` (parent dirs created; the state
/// path boundary is enforced like every other `.atc/` write).
///
/// # Errors
///
/// Serialization, boundary, or I/O failures.
pub fn save_snapshot(root: &WorkspaceRoot, snapshot: &EnvSnapshot) -> Result<()> {
    let path = cache_file(root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AppError::env(format!("cannot create {}: {e}", parent.display())))?;
    }
    root.check_state_path(&path)?;
    let bytes = serde_json::to_vec_pretty(snapshot)
        .map_err(|e| AppError::env(format!("cannot serialize rust-env.json: {e}")))?;
    atomic_write(&path, &bytes, false)
}

/// The snapshot bundled into this `atc` build. Always available;
/// provenance marks it [`super::EnvProvenance::Bundled`].
///
/// # Errors
///
/// [`AppError::env`] when the embedded document is malformed — a
/// build-time defect, surfaced loudly rather than silently ignored.
pub fn bundled_snapshot() -> Result<EnvSnapshot> {
    let snapshot: EnvSnapshot = crate::json::from_str(BUNDLED)
        .map_err(|e| AppError::env(format!("bundled rust-env snapshot is malformed: {e}")))?;
    if snapshot.schema != SNAPSHOT_SCHEMA {
        return Err(AppError::env(format!(
            "bundled rust-env snapshot schema {} unsupported",
            snapshot.schema
        )));
    }
    Ok(snapshot)
}
