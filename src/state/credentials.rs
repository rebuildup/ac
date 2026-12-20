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
use crate::state::{Project, atomic_write, lock::lock_credentials};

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

/// `session.json` parsed as an object (`{}` when absent or malformed).
fn session_json(project: &Project) -> Value {
    let value: Value = fs::read_to_string(project.session_file())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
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

fn write_session(project: &Project, value: &Value) -> Result<()> {
    let dir = project.credentials_dir();
    fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
    let json = serde_json::to_vec_pretty(value)
        .map_err(|err| AppError::env(format!("cannot serialize session: {err}")))?;
    atomic_write(&project.session_file(), &json, true)
}

/// Loads the full session snapshot; `None` when no usable
/// `REVEL_SESSION` is stored.
#[must_use]
pub(crate) fn load_session_info(project: &Project) -> Option<SessionInfo> {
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
pub fn load_session(project: &Project) -> Option<String> {
    load_session_info(project).map(|info| info.cookie)
}

/// Loads the stored account handle (written after a successful
/// login); `None` when absent.
#[must_use]
pub fn load_session_handle(project: &Project) -> Option<String> {
    load_session_info(project).and_then(|info| info.handle)
}

/// Stores a freshly imported credential: new document containing
/// only `REVEL_SESSION` and a new `generation` — a new login never
/// inherits the previous account's `handle`. Returns the generation
/// so the caller can bind follow-up writes (handle attach) to this
/// login.
///
/// # Errors
///
/// Lock, I/O, serialization, or RNG failures.
pub fn save_new_session(project: &Project, session: &str) -> Result<String> {
    let generation = new_generation()?;
    let _guard = lock_credentials(project)?;
    let value = serde_json::json!({
        "REVEL_SESSION": session,
        "generation": generation,
    });
    write_session(project, &value)?;
    Ok(generation)
}

/// Persists a rotated `REVEL_SESSION` for the *same* login
/// generation, preserving `handle`/`generation`. The compare and
/// the write happen under the credentials lock, so a concurrent
/// logout or new login can never be overwritten by a stale client.
/// Returns `false` (no write) when the stored generation differs or
/// no session exists.
///
/// # Errors
///
/// Lock, I/O, or serialization failures.
pub(crate) fn rotate_session(
    project: &Project,
    session: &str,
    expected_generation: Option<&str>,
) -> Result<bool> {
    let _guard = lock_credentials(project)?;
    let mut value = session_json(project);
    if !has_cookie(&value) || session_generation(&value).as_deref() != expected_generation {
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
    project: &Project,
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
/// `ac logout`). Missing file is success. Runs under the
/// credentials lock.
///
/// # Errors
///
/// Lock or I/O failures other than `NotFound`.
pub fn clear_session(project: &Project) -> Result<()> {
    let _guard = lock_credentials(project)?;
    remove_session(project)
}

/// Deletes the stored credential only while its generation still
/// matches `expected_generation` — the compare and the delete are
/// one atomic section, so a credential imported by a concurrent
/// `ac login` can never be removed by a stale check. A missing file
/// already satisfies the postcondition and returns `true`; a
/// different generation returns `false`.
///
/// # Errors
///
/// Lock or I/O failures.
pub(crate) fn clear_session_for_generation(
    project: &Project,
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

fn remove_session(project: &Project) -> Result<()> {
    match fs::remove_file(project.session_file()) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io(&project.session_file(), err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_project() -> (tempfile::TempDir, Project) {
        let dir = tempfile::tempdir().expect("tempdir");
        let ac_dir = dir.path().join(".ac");
        fs::create_dir_all(&ac_dir).expect("mkdir .ac");
        let root = dir.path().to_path_buf();
        (dir, Project { root, ac_dir })
    }

    #[test]
    fn session_roundtrip_and_clear() {
        let (_dir, project) = temp_project();
        assert!(load_session(&project).is_none());
        save_new_session(&project, "sess-value").expect("save session");
        assert_eq!(load_session(&project).as_deref(), Some("sess-value"));
        clear_session(&project).expect("clear");
        assert!(load_session(&project).is_none());
    }

    /// Cookie rotation preserves `handle`/`generation` for the same
    /// login but refuses to write over a different generation —
    /// including across cookie rotations, which the cookie value
    /// itself cannot express.
    #[test]
    fn rotate_session_is_generation_scoped() {
        let (_dir, project) = temp_project();
        let generation = save_new_session(&project, "old-cookie").expect("save session");
        save_session_handle_for_generation(&project, "tourist", Some(&generation)).expect("handle");
        assert!(rotate_session(&project, "rotated", Some(&generation)).expect("rotate"));
        assert_eq!(load_session(&project).as_deref(), Some("rotated"));
        assert_eq!(load_session_handle(&project).as_deref(), Some("tourist"));
        // A stale generation can neither rotate nor attach — even
        // though the stored cookie changed since the stale client
        // loaded it.
        assert!(!rotate_session(&project, "stale", Some("other-gen")).expect("stale"));
        assert!(
            !save_session_handle_for_generation(&project, "mallory", Some("other-gen"))
                .expect("stale handle")
        );
        assert_eq!(load_session(&project).as_deref(), Some("rotated"));
        assert_eq!(load_session_handle(&project).as_deref(), Some("tourist"));
        // Missing session is never rotated into existence.
        clear_session(&project).expect("clear");
        assert!(!rotate_session(&project, "ghost", Some(&generation)).expect("ghost"));
        assert!(load_session(&project).is_none());
    }

    /// Legacy files without `generation` rotate under `None`, a new
    /// login never inherits the old handle, and conditional delete
    /// is generation-scoped.
    #[test]
    fn legacy_session_and_fresh_login_contract() {
        let (_dir, project) = temp_project();
        fs::create_dir_all(project.credentials_dir()).expect("mkdir");
        fs::write(
            project.session_file(),
            r#"{"REVEL_SESSION":"legacy","handle":"old_user"}"#,
        )
        .expect("legacy file");
        assert!(rotate_session(&project, "legacy-rotated", None).expect("legacy rotate"));
        assert_eq!(load_session_handle(&project).as_deref(), Some("old_user"));
        // New login: fresh generation, no inherited handle.
        let generation = save_new_session(&project, "new-cookie").expect("new session");
        let info = load_session_info(&project).expect("info");
        assert_eq!(info.generation.as_deref(), Some(generation.as_str()));
        assert!(info.handle.is_none());
        // Conditional delete: wrong generation keeps the file.
        assert!(!clear_session_for_generation(&project, Some("wrong")).expect("wrong gen"));
        assert!(load_session(&project).is_some());
        assert!(clear_session_for_generation(&project, Some(&generation)).expect("right gen"));
        assert!(load_session(&project).is_none());
    }

    #[test]
    fn handle_write_never_creates_session() {
        let (_dir, project) = temp_project();
        assert!(!save_session_handle_for_generation(&project, "tourist", None).expect("noop"));
        assert!(!project.session_file().exists());
    }

    #[test]
    fn concurrent_writers_serialize() {
        let (_dir, project) = temp_project();
        let project = std::sync::Arc::new(project);
        let mut handles = Vec::new();
        for i in 0..8 {
            let project = std::sync::Arc::clone(&project);
            handles.push(std::thread::spawn(move || {
                let generation = save_new_session(&project, &format!("cookie-{i}")).expect("save");
                save_session_handle_for_generation(
                    &project,
                    &format!("user{i}"),
                    Some(generation.as_str()),
                )
                .expect("attach");
            }));
        }
        for handle in handles {
            handle.join().expect("join");
        }
        // The file must be a coherent document: a session, a
        // generation, and at most one handle — never a torn merge.
        let text = fs::read_to_string(project.session_file()).expect("read");
        let value: Value = serde_json::from_str(&text).expect("json");
        assert!(value.get("REVEL_SESSION").is_some());
        assert!(value.get("generation").is_some());
        assert!(value.get("handle").is_some());
    }
}
