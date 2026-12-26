//! Sync orchestration: freshness-gated reads, explicit refresh, and
//! the bundled offline floor.
//!
//! Contract (issue #872):
//!
//! - Fresh verified snapshots are reused without fetching.
//! - Expired snapshots trigger one bounded refresh; failure falls
//!   back to the stale verified payload — never to "assume current".
//! - With no verified cache, the bundled snapshot is used and
//!   reported as [`EnvProvenance::Bundled`].
//! - Every attempt outcome is persisted separately from the verified
//!   payload, atomically, without destroying last-good data.
//! - Nothing here runs on TUI render or per-test/submit paths;
//!   consumers call [`current`] only where a definition is needed.

use crate::error::{AppError, Result};
use crate::state::WorkspaceRoot;

use super::discover::{self, Discovery};
use super::fetch::Fetch;
use super::model::{EffectiveEnv, EnvProvenance, EnvSnapshot, SNAPSHOT_SCHEMA, SyncAttempt};
use super::store::{bundled_snapshot, env_digest, load_snapshot, save_snapshot};

/// Verified payloads younger than this are reused without fetching.
pub const FRESH_TTL_MS: u64 = 24 * 60 * 60 * 1000;

/// The effective official environment for `root`: fresh cache →
/// refresh-on-expiry → stale cache → bundled snapshot, in that
/// order. Provenance always reflects what actually happened.
///
/// # Errors
///
/// Only when even the bundled snapshot is unusable (a build defect).
pub fn current(root: &WorkspaceRoot, fetch: &dyn Fetch) -> Result<EffectiveEnv> {
    current_at(root, fetch, crate::activity::now_ms())
}

/// [`current`] with an explicit clock (tests).
pub fn current_at(root: &WorkspaceRoot, fetch: &dyn Fetch, now_ms: u64) -> Result<EffectiveEnv> {
    let cached = load_snapshot(root);
    if let Some(snapshot) = &cached {
        let age = now_ms.saturating_sub(snapshot.verified_at_ms);
        if age <= FRESH_TTL_MS {
            return Ok(effective_from_snapshot(snapshot, EnvProvenance::Fresh));
        }
    }
    match refresh(root, fetch, now_ms, cached.as_ref()) {
        Ok(snapshot) => Ok(effective_from_snapshot(&snapshot, EnvProvenance::Fresh)),
        Err(err) => {
            if let Some(snapshot) = cached {
                let age = now_ms.saturating_sub(snapshot.verified_at_ms);
                return Ok(effective_from_snapshot(
                    &snapshot,
                    EnvProvenance::Stale {
                        age_ms: age,
                        error: Some(err.to_string()),
                    },
                ));
            }
            let bundled = bundled_snapshot()?;
            Ok(EffectiveEnv {
                env: bundled.env,
                provenance: EnvProvenance::Bundled {
                    verified_at_ms: bundled.verified_at_ms,
                },
                sources: None,
                digest: Some(bundled.digest),
                last_error: Some(err.to_string()),
            })
        }
    }
}

/// Explicit sync: always re-discovers and re-verifies, then
/// atomically persists the result. On failure the previous verified
/// payload is preserved and the attempt is recorded; the error is
/// returned to the caller.
///
/// # Errors
///
/// Discovery/verification failures (cache left intact), or snapshot
/// persistence failures.
pub fn sync_now(
    root: &WorkspaceRoot,
    fetch: &dyn Fetch,
    contest: Option<&str>,
) -> Result<EnvSnapshot> {
    sync_now_at(root, fetch, contest, crate::activity::now_ms())
}

/// [`sync_now`] with an explicit clock (tests).
pub fn sync_now_at(
    root: &WorkspaceRoot,
    fetch: &dyn Fetch,
    contest: Option<&str>,
    now_ms: u64,
) -> Result<EnvSnapshot> {
    run_sync(root, now_ms, || discover::discover(fetch, contest))
}

/// Status view for `atc env status`: the effective environment plus
/// the recorded last attempt, without forcing a refresh decision
/// beyond [`current`]'s freshness contract.
///
/// # Errors
///
/// Same as [`current`].
pub fn status(root: &WorkspaceRoot, fetch: &dyn Fetch) -> Result<EffectiveEnv> {
    current(root, fetch)
}

/// Runs discovery and persists a fresh verified snapshot. Used by
/// [`current_at`] on TTL expiry; `previous` is preserved on failure
/// so its payload survives for the stale fallback.
fn refresh(
    root: &WorkspaceRoot,
    fetch: &dyn Fetch,
    now_ms: u64,
    previous: Option<&EnvSnapshot>,
) -> Result<EnvSnapshot> {
    let result = discover::discover(fetch, None).inspect_err(|err| {
        // Persist the failed attempt before propagating so the
        // record survives even though `run_sync` is bypassed here.
        let _ = record_attempt(root, previous, now_ms, err);
    })?;
    let snapshot = snapshot_from_discovery(result, now_ms);
    save_snapshot(root, &snapshot)?;
    Ok(snapshot)
}

/// Explicit-URL variant of [`sync_now`] for recovery when normal
/// discovery cannot reach the official list.
///
/// # Errors
///
/// Same as [`sync_now`].
pub fn sync_from_toml_url(
    root: &WorkspaceRoot,
    fetch: &dyn Fetch,
    toml_url: &str,
) -> Result<EnvSnapshot> {
    run_sync(root, crate::activity::now_ms(), || {
        discover::discover_from_toml_url(fetch, toml_url)
    })
}

/// Shared sync tail: run `discover_fn`, persist on success, record
/// the attempt (preserving any verified payload) on failure.
fn run_sync(
    root: &WorkspaceRoot,
    now_ms: u64,
    discover_fn: impl FnOnce() -> Result<Discovery>,
) -> Result<EnvSnapshot> {
    let previous = load_snapshot(root);
    match discover_fn() {
        Ok(found) => {
            let snapshot = snapshot_from_discovery(found, now_ms);
            save_snapshot(root, &snapshot)?;
            Ok(snapshot)
        }
        Err(err) => {
            record_attempt(root, previous.as_ref(), now_ms, &err)?;
            Err(err)
        }
    }
}

fn snapshot_from_discovery(found: Discovery, now_ms: u64) -> EnvSnapshot {
    EnvSnapshot {
        schema: SNAPSHOT_SCHEMA,
        verified_at_ms: now_ms,
        digest: env_digest(&found.env),
        env: found.env,
        sources: found.sources,
        last_attempt: Some(SyncAttempt {
            at_ms: now_ms,
            ok: true,
            error: None,
        }),
    }
}

/// Records a failed attempt without touching the verified payload.
/// With no prior snapshot there is nothing safe to persist (a file
/// requires a verified payload), so the failure only propagates.
fn record_attempt(
    root: &WorkspaceRoot,
    previous: Option<&EnvSnapshot>,
    now_ms: u64,
    err: &AppError,
) -> Result<()> {
    let Some(previous) = previous else {
        return Ok(());
    };
    let mut snapshot = previous.clone();
    snapshot.last_attempt = Some(SyncAttempt {
        at_ms: now_ms,
        ok: false,
        error: Some(err.to_string()),
    });
    save_snapshot(root, &snapshot)
}

fn effective_from_snapshot(snapshot: &EnvSnapshot, provenance: EnvProvenance) -> EffectiveEnv {
    EffectiveEnv {
        env: snapshot.env.clone(),
        provenance,
        sources: Some(snapshot.sources.clone()),
        digest: Some(snapshot.digest.clone()),
        last_error: snapshot
            .last_attempt
            .as_ref()
            .filter(|a| !a.ok)
            .and_then(|a| a.error.clone()),
    }
}

#[cfg(test)]
mod tests;
