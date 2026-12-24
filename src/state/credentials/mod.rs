//! `credentials/session.json` persistence.
//!
//! The document carries `REVEL_SESSION`, an optional account
//! `handle`, and a `generation` id assigned fresh on every
//! login/import and preserved across cookie rotation. `AtCoder`
//! rotates `REVEL_SESSION` mid-request, so the cookie value cannot
//! identify "the same login" — the generation can. Every mutation
//! runs under `credentials/session.lock` and compare-and-write
//! sections (rotation persistence, handle attach, expiry delete)
//! are indivisible across CLI processes, TUI workers, and
//! watch-join: a stale writer can never resurrect a logged-out
//! session, overwrite a newer login, or attach a handle resolved
//! for an older account. The lock is held only for file operations
//! — never across network I/O.
//!
//! `generation`-less documents (pre-upgrade files) behave as the
//! `None` generation: they rotate, accept handle attach, and can be
//! conditionally cleared under `None`, and the first successful
//! rotation keeps them generation-less until the next login.

use std::fs;

use serde_json::Value;

use crate::error::{AppError, Result, io};
use crate::state::{WorkspaceRoot, atomic_write, lock::lock_credentials};

/// Session credential snapshot: cookie plus the fields writers use
/// for cross-process staleness checks.
#[derive(Clone, Debug)]
pub(crate) struct SessionInfo {
    /// `REVEL_SESSION` cookie value.
    pub cookie: String,
    /// Login generation (`None` for pre-generation files).
    pub generation: Option<String>,
    /// Account handle when known.
    pub handle: Option<String>,
}

/// Credential state a writer observed before its network section.
/// Commit conditions compare the store against this base so a
/// delayed writer can only act on the credential it actually saw.
#[derive(Clone, Debug)]
pub(crate) struct CredentialBase {
    /// Whether a `REVEL_SESSION` was stored at observation time.
    pub had_session: bool,
    /// Login generation (`None` for pre-generation files).
    pub generation: Option<String>,
}

/// `session.json` parsed as an object (`{}` when absent or malformed).
fn session_json(project: &WorkspaceRoot) -> Value {
    let value: Value = fs::read_to_string(project.session_file())
        .ok()
        .and_then(|t| crate::json::from_str(&t).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if value.is_object() {
        value
    } else {
        serde_json::json!({})
    }
}

/// `true` when the object holds a non-empty `REVEL_SESSION`.
fn has_cookie(value: &Value) -> bool {
    value
        .get("REVEL_SESSION")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
}

/// `generation` field of a session object (`None` when absent).
fn session_generation(value: &Value) -> Option<String> {
    value
        .get("generation")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
}

/// Fresh random generation id for a new login.
fn new_generation() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| AppError::env(format!("cannot generate session generation: {e}")))?;
    {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(32);
        for b in bytes {
            let _ = write!(out, "{b:02x}");
        }
        Ok(out)
    }
}

fn write_session(project: &WorkspaceRoot, value: &Value) -> Result<()> {
    let dir = project.credentials_dir();
    project.check_state_path(&dir)?;
    fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
    let json = serde_json::to_vec_pretty(value)
        .map_err(|err| AppError::env(format!("cannot serialize session: {err}")))?;
    project.check_state_path(&project.session_file())?;
    atomic_write(&project.session_file(), &json, true)
}

/// Loads the full session snapshot; `None` when no usable
/// `REVEL_SESSION` is stored.
#[must_use]
pub(crate) fn load_session_info(project: &WorkspaceRoot) -> Option<SessionInfo> {
    let value = session_json(project);
    if !has_cookie(&value) {
        return None;
    }
    Some(SessionInfo {
        cookie: value["REVEL_SESSION"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        generation: session_generation(&value),
        handle: value
            .get("handle")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|s| !s.is_empty()),
    })
}

/// Loads the stored `REVEL_SESSION` value; `None` when absent.
#[must_use]
pub fn load_session(project: &WorkspaceRoot) -> Option<String> {
    load_session_info(project).map(|info| info.cookie)
}

/// Loads the stored account handle (written after a successful
/// login); `None` when absent.
#[must_use]
pub fn load_session_handle(project: &WorkspaceRoot) -> Option<String> {
    load_session_info(project).and_then(|info| info.handle)
}

/// Stores a freshly imported credential as a new login generation —
/// a new login never inherits the previous account's `handle`.
///
/// The commit is conditional on `base`, the credential state the
/// importing client observed: it applies only while the store still
/// holds that same credential (same generation; cookie may have
/// rotated within it) or is still empty when nothing was stored.
/// An intervening `atc login`, `atc logout`, or credential expiry
/// makes the commit a no-op (`Ok(None)`) so a delayed import can
/// never resurrect or overwrite newer state — the caller retries.
/// Among concurrent imports the last commit over an unchanged base
/// wins; earlier imports' follow-up writes fail their own
/// generation checks.
///
/// Returns the new generation on commit, `None` when the store
/// moved on.
///
/// # Errors
///
/// Lock, I/O, serialization, or RNG failures.
pub fn save_new_session(
    project: &WorkspaceRoot,
    session: &str,
    base: &CredentialBase,
) -> Result<Option<String>> {
    let generation = new_generation()?;
    let _guard = lock_credentials(project)?;
    let current = session_json(project);
    let base_current = if base.had_session {
        has_cookie(&current)
            && session_generation(&current).as_deref() == base.generation.as_deref()
    } else {
        !has_cookie(&current)
    };
    if !base_current {
        return Ok(None);
    }
    let value = serde_json::json!({
        "REVEL_SESSION": session,
        "generation": generation,
    });
    write_session(project, &value)?;
    Ok(Some(generation))
}

/// Persists a rotated `REVEL_SESSION` for the *same* login
/// generation, preserving `handle`/`generation`. The compare and
/// the write happen under the credentials lock, so a concurrent
/// logout or new login can never be overwritten by a stale client.
///
/// `expected_prev` is the cookie value the writer's request actually
/// sent: the write applies only while the stored cookie still equals
/// it. Within one generation another client may rotate the cookie
/// first — a delayed response carrying an older cookie then fails
/// the compare instead of rolling the newer cookie back. Returns
/// `false` (no write) on generation mismatch, cookie mismatch, or
/// missing session.
///
/// # Errors
///
/// Lock, I/O, or serialization failures.
pub(crate) fn rotate_session(
    project: &WorkspaceRoot,
    session: &str,
    expected_generation: Option<&str>,
    expected_prev: Option<&str>,
) -> Result<bool> {
    let _guard = lock_credentials(project)?;
    let mut value = session_json(project);
    if !has_cookie(&value) || session_generation(&value).as_deref() != expected_generation {
        return Ok(false);
    }
    if value["REVEL_SESSION"].as_str() != expected_prev {
        return Ok(false);
    }
    value["REVEL_SESSION"] = Value::String(session.to_owned());
    write_session(project, &value)?;
    Ok(true)
}

/// Records `handle` only while the stored generation still matches
/// `expected_generation` — the compare and write are indivisible
/// under the lock, so a handle resolved for an older login can
/// never land on a newer one, and a handle-only file is never
/// created. Returns `false` on mismatch or missing session.
///
/// # Errors
///
/// Lock, I/O, or serialization failures.
pub(crate) fn save_session_handle_for_generation(
    project: &WorkspaceRoot,
    handle: &str,
    expected_generation: Option<&str>,
) -> Result<bool> {
    let _guard = lock_credentials(project)?;
    let mut value = session_json(project);
    if !has_cookie(&value) || session_generation(&value).as_deref() != expected_generation {
        return Ok(false);
    }
    value["handle"] = Value::String(handle.to_owned());
    write_session(project, &value)?;
    Ok(true)
}

/// Deletes the stored credential unconditionally (explicit
/// `atc logout`). Missing file is success. Runs under the
/// credentials lock.
///
/// # Errors
///
/// Lock or I/O failures other than `NotFound`.
pub fn clear_session(project: &WorkspaceRoot) -> Result<()> {
    let _guard = lock_credentials(project)?;
    remove_session(project)
}

/// Deletes the stored credential only while its generation still
/// matches `expected_generation` — the compare and the delete are
/// one atomic section, so a credential imported by a concurrent
/// `atc login` can never be removed by a stale check. A missing file
/// already satisfies the postcondition and returns `true`; a
/// different generation returns `false`.
///
/// # Errors
///
/// Lock or I/O failures.
pub(crate) fn clear_session_for_generation(
    project: &WorkspaceRoot,
    expected_generation: Option<&str>,
) -> Result<bool> {
    let _guard = lock_credentials(project)?;
    let value = session_json(project);
    if !has_cookie(&value) {
        return Ok(true);
    }
    if session_generation(&value).as_deref() != expected_generation {
        return Ok(false);
    }
    remove_session(project)?;
    Ok(true)
}

fn remove_session(project: &WorkspaceRoot) -> Result<()> {
    project.check_state_path(&project.session_file())?;
    match fs::remove_file(project.session_file()) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io(&project.session_file(), err)),
    }
}

#[cfg(test)]
mod tests;
