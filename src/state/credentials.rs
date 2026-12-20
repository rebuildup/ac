//! `credentials/session.json` persistence.
//!
//! Every mutation of the credential document goes through
//! [`lock_credentials`], a cross-process lockfile, so read-modify-write
//! sections are atomic across CLI processes and TUI workers. Writers
//! are generation-checked: a stale client or network result can only
//! touch the credential it actually observed, never a newer login,
//! a logout, or a different account's handle. The lock is held only
//! for file operations — never across network I/O.
//!
//! Document shape: `{"REVEL_SESSION": "<cookie>", "handle": "<name>"}`.
//! `handle` is metadata about the session; a session file without
//! `REVEL_SESSION` is never created.

use std::fs;

use serde_json::Value;

use crate::error::{AppError, Result, io};
use crate::state::{Project, atomic_write, lock_credentials};

/// Loads the stored `REVEL_SESSION` value; `None` when absent.
#[must_use]
pub fn load_session(project: &Project) -> Option<String> {
    let text = fs::read_to_string(project.session_file()).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    session_value(&value)
}

/// Loads the stored account handle; `None` when absent.
#[must_use]
pub fn load_session_handle(project: &Project) -> Option<String> {
    let text = fs::read_to_string(project.session_file()).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value
        .get("handle")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
}

/// Persists a rotated `REVEL_SESSION` for the credential generation
/// this client loaded (`loaded`, `None` = anonymous at load time).
///
/// The write happens only while the stored credential is still that
/// same generation and the file exists: a concurrent `ac login`,
/// `ac logout`, or another client's newer rotation makes this a
/// no-op instead of clobbering the newer state. `handle` is
/// preserved because a rotation belongs to the same account.
///
/// Returns `true` when the credential was written.
///
/// # Errors
///
/// I/O or serialization failures, lock contention.
pub fn rotate_session(project: &Project, session: &str, loaded: Option<&str>) -> Result<bool> {
    let _guard = lock_credentials(project)?;
    let path = project.session_file();
    if !path.exists() {
        return Ok(false);
    }
    let mut value = session_json(project);
    if session_str(&value).as_deref() != loaded {
        return Ok(false);
    }
    value["REVEL_SESSION"] = Value::String(session.to_owned());
    write_session(project, &value)?;
    Ok(true)
}

/// Replaces the stored credential with a freshly imported session.
///
/// This is the new-login path: the document is rewritten with only
/// `REVEL_SESSION`, so a previous account's `handle` is never
/// inherited. Pair it with [`attach_session_handle`] once the account
/// name is known.
///
/// # Errors
///
/// I/O or serialization failures, lock contention.
pub fn replace_session(project: &Project, session: &str) -> Result<()> {
    let _guard = lock_credentials(project)?;
    let value = serde_json::json!({ "REVEL_SESSION": session });
    write_session(project, &value)
}

/// Records `handle` for the session generation `expected_session`
/// identifies. No-op — returning `false` — when the stored credential
/// differs (newer login, logout, rotation by another client) or is
/// absent, so a stale network result can never attach a handle to the
/// wrong account and a handle-only file is never created.
///
/// Returns `true` when the handle was written.
///
/// # Errors
///
/// I/O or serialization failures, lock contention.
pub fn attach_session_handle(
    project: &Project,
    handle: &str,
    expected_session: &str,
) -> Result<bool> {
    let _guard = lock_credentials(project)?;
    let mut value = session_json(project);
    if session_str(&value).as_deref() != Some(expected_session) {
        return Ok(false);
    }
    value["handle"] = Value::String(handle.to_owned());
    write_session(project, &value)?;
    Ok(true)
}

/// Deletes the stored credential unconditionally (explicit
/// `ac logout`). Missing file is success.
///
/// # Errors
///
/// I/O failures other than `NotFound`, lock contention.
pub fn clear_session(project: &Project) -> Result<()> {
    let _guard = lock_credentials(project)?;
    remove_session(project)
}

/// Deletes the stored credential only while it still holds
/// `expected_session` — the compare and the delete are one atomic
/// section, so a credential imported by a concurrent `ac login` can
/// never be removed by a stale check. Returns `true` when deleted.
///
/// # Errors
///
/// I/O failures other than `NotFound`, lock contention.
pub fn clear_session_if(project: &Project, expected_session: &str) -> Result<bool> {
    let _guard = lock_credentials(project)?;
    let value = session_json(project);
    if session_str(&value).as_deref() != Some(expected_session) {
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

fn write_session(project: &Project, value: &Value) -> Result<()> {
    let dir = project.credentials_dir();
    fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
    let json = serde_json::to_vec_pretty(value)
        .map_err(|err| AppError::env(format!("cannot serialize session: {err}")))?;
    atomic_write(&project.session_file(), &json, true)
}

/// `REVEL_SESSION` string inside a session document.
fn session_str(value: &Value) -> Option<String> {
    session_value(value)
}

fn session_value(value: &Value) -> Option<String> {
    value
        .get("REVEL_SESSION")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
}

/// Current `session.json` content as an object (`{}` when absent or
/// malformed), so writers merge fields instead of clobbering.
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
        replace_session(&project, "sess-value").expect("replace");
        assert_eq!(load_session(&project).as_deref(), Some("sess-value"));
        clear_session(&project).expect("clear");
        assert!(load_session(&project).is_none());
    }

    #[test]
    fn rotate_preserves_handle_only_for_same_generation() {
        let (_dir, project) = temp_project();
        replace_session(&project, "cookie-a").expect("replace");
        attach_session_handle(&project, "tourist", "cookie-a").expect("attach");
        assert!(rotate_session(&project, "cookie-a2", Some("cookie-a")).expect("rotate"));
        assert_eq!(load_session(&project).as_deref(), Some("cookie-a2"));
        assert_eq!(load_session_handle(&project).as_deref(), Some("tourist"));
        // A different generation must not be overwritten.
        assert!(!rotate_session(&project, "stale", Some("cookie-a")).expect("rotate"));
        assert_eq!(load_session(&project).as_deref(), Some("cookie-a2"));
    }

    #[test]
    fn replace_drops_previous_handle() {
        let (_dir, project) = temp_project();
        replace_session(&project, "cookie-a").expect("replace");
        attach_session_handle(&project, "tourist", "cookie-a").expect("attach");
        replace_session(&project, "cookie-b").expect("new login");
        assert_eq!(load_session(&project).as_deref(), Some("cookie-b"));
        assert!(load_session_handle(&project).is_none());
    }

    #[test]
    fn attach_never_creates_handle_only_file() {
        let (_dir, project) = temp_project();
        assert!(!attach_session_handle(&project, "tourist", "cookie-a").expect("attach"));
        assert!(!project.session_file().exists());
        replace_session(&project, "cookie-a").expect("replace");
        assert!(!attach_session_handle(&project, "tourist", "cookie-b").expect("attach"));
        assert!(load_session_handle(&project).is_none());
        assert!(attach_session_handle(&project, "tourist", "cookie-a").expect("attach"));
        assert_eq!(load_session_handle(&project).as_deref(), Some("tourist"));
    }

    #[test]
    fn clear_if_only_removes_matching_generation() {
        let (_dir, project) = temp_project();
        replace_session(&project, "cookie-a").expect("replace");
        assert!(!clear_session_if(&project, "cookie-b").expect("clear_if"));
        assert_eq!(load_session(&project).as_deref(), Some("cookie-a"));
        assert!(clear_session_if(&project, "cookie-a").expect("clear_if"));
        assert!(load_session(&project).is_none());
    }

    #[test]
    fn concurrent_writers_serialize() {
        let (_dir, project) = temp_project();
        let project = std::sync::Arc::new(project);
        let mut handles = Vec::new();
        for i in 0..8 {
            let project = std::sync::Arc::clone(&project);
            handles.push(std::thread::spawn(move || {
                let session = format!("cookie-{i}");
                replace_session(&project, &session).expect("replace");
                attach_session_handle(&project, &format!("user{i}"), &session).expect("attach");
            }));
        }
        for handle in handles {
            handle.join().expect("join");
        }
        // The file must be a coherent document: a session and at most
        // one handle, never a torn merge.
        let text = fs::read_to_string(project.session_file()).expect("read");
        let value: Value = serde_json::from_str(&text).expect("json");
        assert!(value.get("REVEL_SESSION").is_some());
        assert!(value.get("handle").is_some());
    }
}
