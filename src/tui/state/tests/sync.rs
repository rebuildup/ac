//! `sync_profile` cache-mirror tests.

use std::fs;

use crate::cache::Submission;
use crate::state::Project;
use crate::tui::state::{fixture_state, temp_project};

fn seed_submissions(project: &Project, handle: &str) {
    let dir = crate::cache::cache_dir(project);
    fs::create_dir_all(&dir).expect("cache dir");
    let subs = vec![Submission {
        id: 1,
        contest: "abc351".to_owned(),
        problem: "abc351_a".to_owned(),
        epoch_second: 1_700_000_000,
        result: "AC".to_owned(),
        language: "Rust".to_owned(),
        exec_ms: Some(10),
    }];
    let bytes = serde_json::to_vec(&subs).expect("json");
    fs::write(crate::cache::submissions_file(project, handle), bytes).expect("write");
}

/// Logout clears the in-memory profile data; logging back in as the
/// same handle must reload it even though the cache file's mtime is
/// unchanged (the disk mirror is authoritative, the mtime map is only
/// a reload shortcut).
#[test]
fn profile_reloads_after_relogin_with_unchanged_cache() {
    let (_dir, project) = temp_project();
    seed_submissions(&project, "alice");
    let mut s = fixture_state(&[]);
    s.account = Some("alice".to_owned());
    s.sync_profile(&project);
    assert_eq!(s.submissions.len(), 1);

    s.account = None;
    s.sync_profile(&project);
    assert_eq!(s.submissions, Vec::<Submission>::new());

    s.account = Some("alice".to_owned());
    s.sync_profile(&project);
    assert_eq!(
        s.submissions.len(),
        1,
        "submissions must reload after re-login"
    );
}
