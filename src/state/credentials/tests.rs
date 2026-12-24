use super::*;
use std::fs;

fn temp_project() -> (tempfile::TempDir, WorkspaceRoot) {
    let dir = tempfile::tempdir().expect("tempdir");
    let atc_dir = dir.path().join(".atc");
    fs::create_dir_all(&atc_dir).expect("mkdir .atc");
    let root = dir.path().to_path_buf();
    (dir, WorkspaceRoot { root, atc_dir })
}

/// Base describing "no credential was stored".
fn empty_base() -> CredentialBase {
    CredentialBase {
        had_session: false,
        generation: None,
    }
}

#[test]
fn session_roundtrip_and_clear() {
    let (_dir, project) = temp_project();
    assert!(load_session(&project).is_none());
    save_new_session(&project, "sess-value", &empty_base())
        .expect("save session")
        .expect("commit");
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
    let generation = save_new_session(&project, "old-cookie", &empty_base())
        .expect("save session")
        .expect("commit");
    save_session_handle_for_generation(&project, "tourist", Some(&generation)).expect("handle");
    assert!(
        rotate_session(&project, "rotated", Some(&generation), Some("old-cookie")).expect("rotate")
    );
    assert_eq!(load_session(&project).as_deref(), Some("rotated"));
    assert_eq!(load_session_handle(&project).as_deref(), Some("tourist"));
    // A stale generation can neither rotate nor attach — even
    // though the stored cookie changed since the stale client
    // loaded it.
    assert!(!rotate_session(&project, "stale", Some("other-gen"), Some("rotated")).expect("stale"));
    assert!(
        !save_session_handle_for_generation(&project, "mallory", Some("other-gen"))
            .expect("stale handle")
    );
    assert_eq!(load_session(&project).as_deref(), Some("rotated"));
    assert_eq!(load_session_handle(&project).as_deref(), Some("tourist"));
    // Missing session is never rotated into existence.
    clear_session(&project).expect("clear");
    assert!(!rotate_session(&project, "ghost", Some(&generation), Some("rotated")).expect("ghost"));
    assert!(load_session(&project).is_none());
}

/// Two clients on the same generation: the first rotation wins,
/// and the second client's older cookie cannot roll it back —
/// the compare token is the cookie its request actually sent.
#[test]
fn same_generation_stale_cookie_cannot_roll_back() {
    let (_dir, project) = temp_project();
    let generation = save_new_session(&project, "cookie-0", &empty_base())
        .expect("save session")
        .expect("commit");
    // Client A rotates first: sent cookie-0, stored cookie-0 → ok.
    assert!(
        rotate_session(&project, "cookie-1", Some(&generation), Some("cookie-0"))
            .expect("rotate a")
    );
    // Client B loaded cookie-0 and its delayed response also
    // carries a rotation; stored is now cookie-1 ≠ sent cookie-0.
    assert!(
        !rotate_session(&project, "cookie-0b", Some(&generation), Some("cookie-0"))
            .expect("rotate b")
    );
    assert_eq!(load_session(&project).as_deref(), Some("cookie-1"));
    // A writer whose sent cookie already matches the store may
    // still CAS-write (idempotent); the value is unchanged.
    assert!(
        rotate_session(&project, "cookie-1", Some(&generation), Some("cookie-1"))
            .expect("same value")
    );
    assert_eq!(load_session(&project).as_deref(), Some("cookie-1"));
}

/// The import commit applies only over the credential state the
/// client observed: intervening login/logout/expiry turns it
/// into a no-op instead of resurrecting or clobbering state.
#[test]
fn import_commit_is_base_scoped() {
    let (_dir, project) = temp_project();
    // Empty base commits onto an empty store.
    let generation = save_new_session(&project, "first", &empty_base())
        .expect("commit")
        .expect("generation");
    // A second commit over the same empty base now fails: the
    // store moved on (this models a concurrent login/logout).
    assert!(
        save_new_session(&project, "second", &empty_base())
            .expect("stale")
            .is_none()
    );
    assert_eq!(load_session(&project).as_deref(), Some("first"));
    // A client that observed `first`'s generation may commit a
    // re-login; cookie rotation within the generation is fine.
    rotate_session(&project, "first-rotated", Some(&generation), Some("first")).expect("rotate");
    let base = CredentialBase {
        had_session: true,
        generation: Some(generation.clone()),
    };
    let next = save_new_session(&project, "second", &base)
        .expect("commit")
        .expect("generation");
    assert_ne!(next, generation);
    assert_eq!(load_session(&project).as_deref(), Some("second"));
    // After logout the old base can no longer commit.
    clear_session(&project).expect("clear");
    assert!(
        save_new_session(&project, "third", &base)
            .expect("stale")
            .is_none()
    );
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
    assert!(
        rotate_session(&project, "legacy-rotated", None, Some("legacy")).expect("legacy rotate")
    );
    assert_eq!(load_session_handle(&project).as_deref(), Some("old_user"));
    // New login over the observed legacy base: fresh generation,
    // no inherited handle.
    let base = CredentialBase {
        had_session: true,
        generation: None,
    };
    let generation = save_new_session(&project, "new-cookie", &base)
        .expect("new session")
        .expect("commit");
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
            // Each writer commits over whatever base it observes
            // inside the lock window; losers simply retry-free
            // fail their base check, which is the contract.
            let base = match load_session_info(&project) {
                Some(info) => CredentialBase {
                    had_session: true,
                    generation: info.generation,
                },
                None => empty_base(),
            };
            if let Some(generation) =
                save_new_session(&project, &format!("cookie-{i}"), &base).expect("save")
            {
                save_session_handle_for_generation(
                    &project,
                    &format!("user{i}"),
                    Some(generation.as_str()),
                )
                .expect("attach");
            }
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
