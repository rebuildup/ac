//! Preflight contract tests (#793 re-audit): previous-layout
//! packages, atomic multi-item validation, and slot-type checks.

use super::*;

/// Builds a package still carrying the replaced v2.0.0 layout:
/// `<label>/` at package top level holding `problem.json`,
/// `main.rs`, and `cases/` — the shape #793 retires.
fn previous_layout_package(project: &WorkspaceRoot) -> PathBuf {
    let contest_dir = package_dir(&project.root, "abc351");
    write_problem(&contest_dir.join("a"), "abc351", "abc351_a");
    fs::create_dir_all(contest_dir.join("a/cases")).expect("mkdir a/cases");
    fs::write(contest_dir.join("a/main.rs"), "fn main() {}\n").expect("main.rs");
    contest_dir
}

#[test]
fn join_refuses_previous_layout_package() {
    let (_dir, project) = temp_root();
    let contest_dir = previous_layout_package(&project);

    let err = commit_joins(&project, pending_problem("abc351", "abc351_b", "b"))
        .expect_err("previous layout must be refused");
    assert!(err.to_string().contains("replaced v2.0.0 layout"), "{err}");
    // Nothing was migrated or mixed in: no `src/`, no `cases/`,
    // and the old entries are byte-identical.
    assert!(!contest_dir.join("src").exists());
    assert!(!contest_dir.join("cases").exists());
    assert!(contest_dir.join("a/main.rs").is_file());
    assert!(contest_dir.join("a/problem.json").is_file());
}

#[test]
fn previous_layout_package_moved_outside_root_stops_blocking_join() {
    // README evacuation contract: the backup must live *outside*
    // the atc root. Renaming the package inside the collection keeps
    // the old layout detected and join refused; moving the same
    // directory out makes it a plain backup join cannot see.
    let (dir, project) = temp_root();
    let contest_dir = previous_layout_package(&project);
    let renamed = project.root.join("abc351-old");
    fs::rename(&contest_dir, &renamed).expect("rename inside root");

    let err = commit_joins(&project, pending_problem("abc351", "abc351_b", "b"))
        .expect_err("renamed package is still detected as old layout");
    assert!(err.to_string().contains("replaced v2.0.0 layout"), "{err}");
    assert!(!project.root.join("abc351").exists());

    let outside = tempfile::tempdir().expect("outside tempdir");
    let backup = outside.path().join("abc351-old");
    fs::rename(&renamed, &backup).expect("move outside root");
    commit_joins(&project, pending_problem("abc351", "abc351_b", "b"))
        .expect("outside backup must not block join");
    assert!(project.root.join("abc351/src/b.rs").is_file());
    // The evacuated package is byte-for-byte intact.
    assert!(backup.join("a/main.rs").is_file());
    assert!(backup.join("a/problem.json").is_file());
    drop(dir);
}

#[test]
fn join_target_refuses_previous_layout_before_side_effects() {
    let (_dir, project) = temp_root();
    let contest_dir = previous_layout_package(&project);

    let err = crate::commands::join::join_target(&project, "abc351_b", &|_| {}, &|_| {})
        .expect_err("entry must refuse previous layout");
    assert!(err.to_string().contains("replaced v2.0.0 layout"), "{err}");
    assert!(!project.atc_dir.join("activities").exists());
    assert!(!project.atc_dir.join("config.json").exists());
    assert!(contest_dir.join("a/main.rs").is_file());
}

#[test]
fn ensure_package_still_produces_adoptable_project() {
    // Sanity: the contest dir helper used above yields a package
    // `ensure_adoptable` accepts (guards against fixture drift).
    let dir = tempfile::tempdir().expect("tempdir");
    let contest_dir = package_dir(dir.path(), "abc351");
    let project = ContestProject {
        dir: contest_dir,
        name: "abc351".to_owned(),
    };
    crate::workspace::manifest::ensure_adoptable(&project.dir).expect("adoptable");
}

#[test]
fn join_refuses_task_claimed_by_another_package() {
    let (_dir, project) = temp_root();
    // A copied/renamed package elsewhere in the collection already
    // claims the official identity; joining it again under its
    // official package would create two result-key owners.
    let copy = package_dir(&project.root, "copy-of-abc351");
    write_problem(&copy.join("cases/a"), "abc351", "abc351_a");

    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("cross-package identity claim must be refused");
    assert!(err.to_string().contains("already claims"), "{err}");
    assert!(!project.root.join("abc351/cases/a").exists());
}

#[test]
fn collection_dup_identity_blocks_contest_scoped_join() {
    let (_dir, project) = temp_root();
    // Two packages already claim the same identity — the collection
    // index itself is broken, so even an unrelated join fails closed
    // rather than deepening the ambiguity.
    for name in ["pkg-a", "pkg-b"] {
        let pkg = package_dir(&project.root, name);
        write_problem(&pkg.join("cases/x"), "abc351", "abc351_a");
    }
    let err = commit_joins(&project, pending_problem("abc352", "abc352_a", "a"))
        .expect_err("broken collection index must refuse join");
    assert!(err.to_string().contains("both claim"), "{err}");
}

#[cfg(windows)]
#[test]
fn join_refuses_junctioned_cases_dir() {
    let (_dir, project) = temp_root();
    let contest_dir = package_dir(&project.root, "abc351");
    write_problem(&contest_dir.join("cases/z"), "abc351", "abc351_z");
    fs::create_dir_all(contest_dir.join("cases")).expect("mkdir cases");
    let outside = project.root.join("outside-cases");
    fs::create_dir_all(&outside).expect("mkdir outside");
    let sentinel = outside.join("sentinel.txt");
    fs::write(&sentinel, "do not touch").expect("sentinel");
    crate::workspace::boundary::junction_for_test(&contest_dir.join("cases").join("a"), &outside);

    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("junctioned cases dir must be refused");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
    assert_eq!(
        fs::read_to_string(&sentinel).expect("sentinel"),
        "do not touch"
    );
    assert!(!outside.join("sample_1.in").exists());
}

#[test]
fn join_refuses_unverified_source_without_recognized_problem() {
    let (_dir, project) = temp_root();
    let contest_dir = recognized_package(&project);
    fs::create_dir_all(contest_dir.join("src")).expect("mkdir src");
    fs::write(contest_dir.join("src/a.rs"), "fn main() {}\n").expect("src");

    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("unverified source must not bind to an official task");
    assert!(err.to_string().contains("without a recognized"), "{err}");
    assert!(contest_dir.join("src/a.rs").is_file());
    assert!(!contest_dir.join("cases/a").exists());
}

#[test]
fn join_adopts_empty_slots_and_manual_migration() {
    let (_dir, project) = temp_root();
    let contest_dir = recognized_package(&project);
    // An empty `cases/<label>/` is an unused slot atc may fill.
    fs::create_dir_all(contest_dir.join("cases/a")).expect("mkdir a");
    commit_joins(&project, pending_problem("abc351", "abc351_a", "a")).expect("empty slot adopts");
    assert!(contest_dir.join("cases/a/problem.json").is_file());
    assert!(contest_dir.join("src/a.rs").is_file());

    // A manually migrated problem — `src/<label>.rs` plus a valid
    // `cases/<label>/problem.json` claiming the task — is
    // recognized and keeps working.
    write_problem(&contest_dir.join("cases/b"), "abc351", "abc351_b");
    fs::create_dir_all(contest_dir.join("src")).expect("mkdir src");
    fs::write(contest_dir.join("src/b.rs"), "fn main() {}\n").expect("src b");
    commit_joins(&project, pending_problem("abc351", "abc351_b", "b"))
        .expect("manual migration recognized");
    assert_eq!(
        fs::read_to_string(contest_dir.join("src/b.rs")).expect("src b"),
        "fn main() {}\n"
    );
}

#[test]
fn join_validates_all_items_before_the_first_write() {
    let (_dir, project) = temp_root();
    let contest_dir = recognized_package(&project);
    // `z` already claims a *different* task; joining a contest that
    // contains both `a` (clean) and `z` (conflicting) must fail in
    // Phase 1 — `a`'s files must never be written.
    write_problem(&contest_dir.join("cases/z"), "abc351", "abc351_z9");
    let manifest_before = fs::read(contest_dir.join("Cargo.toml")).expect("manifest");
    let err = commit_joins(
        &project,
        pending_contest("abc351", &[("abc351_a", "a"), ("abc351_z", "z")]),
    )
    .expect_err("conflicting second item must fail preflight");
    assert!(err.to_string().contains("already belongs to"), "{err}");
    assert!(!contest_dir.join("cases/a").exists());
    assert!(!contest_dir.join("src/a.rs").exists());
    assert_eq!(
        fs::read(contest_dir.join("Cargo.toml")).expect("manifest"),
        manifest_before
    );
    assert!(contest_dir.join("cases/z/problem.json").is_file());
}

#[test]
fn join_rejects_wrong_slot_types_in_preflight() {
    // Inside a recognized package the adoptable scan is skipped, so
    // the Phase-1 slot-type checks are what must catch these.
    let (_dir, project) = temp_root();
    let contest_dir = recognized_package(&project);
    // `cases/<label>` exists as a regular file.
    fs::write(contest_dir.join("cases/a"), "not a dir").expect("cases/a file");
    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("case-dir-as-file must fail");
    assert!(err.to_string().contains("not a directory"), "{err}");
    fs::remove_file(contest_dir.join("cases/a")).expect("rm cases/a");

    // `src/<label>.rs` exists as a directory.
    fs::create_dir_all(contest_dir.join("src/a.rs")).expect("mkdir a.rs dir");
    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("source-as-dir must fail");
    assert!(err.to_string().contains("not a file"), "{err}");
}

#[test]
fn join_rechecks_case_fold_with_existing_metadata() {
    let (_dir, project) = temp_root();
    let contest_dir = recognized_package(&project);
    // `src/A.rs` differs from the join label `a` only by case — on
    // case-insensitive filesystems it *is* the `src/a.rs` slot, so
    // the near-miss check must fire even though `cases/a` already
    // has valid metadata. (`cases/A` cannot express this on
    // case-insensitive volumes — it would be the same directory.)
    write_problem(&contest_dir.join("cases/a"), "abc351", "abc351_a");
    fs::create_dir_all(contest_dir.join("src")).expect("mkdir src");
    fs::write(contest_dir.join("src/A.rs"), "fn main() {}\n").expect("src A");
    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("case-folded sibling must be refused");
    assert!(err.to_string().contains("different casing"), "{err}");
}

#[test]
fn join_ignores_non_rs_src_entries_in_case_fold_check() {
    let (_dir, project) = temp_root();
    let contest_dir = recognized_package(&project);
    // `src/A/mod.rs` is a directory tree, not the `src/a.rs` slot —
    // it must not case-fold-collide with label `a`.
    fs::create_dir_all(contest_dir.join("src/A")).expect("mkdir src/A");
    fs::write(contest_dir.join("src/A/mod.rs"), "pub fn f() {}\n").expect("mod.rs");
    commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect("directory tree must not block join");
    assert!(contest_dir.join("src/a.rs").is_file());
    assert!(contest_dir.join("src/A/mod.rs").is_file());
}

#[cfg(unix)]
#[test]
fn join_surfaces_case_dir_read_failure_in_preflight() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, project) = temp_root();
    let contest_dir = recognized_package(&project);
    // An existing `cases/<label>/` whose enumeration fails is not
    // an empty slot: the error must surface in Phase 1, before
    // `ensure_package`/materialize can write anything.
    let case_dir = contest_dir.join("cases/a");
    fs::create_dir_all(&case_dir).expect("mkdir a");
    fs::set_permissions(&case_dir, fs::Permissions::from_mode(0o000)).expect("chmod");
    // Privileged runtimes (root, some containers) read mode-000
    // directories anyway — the failure cannot be injected there.
    if fs::read_dir(&case_dir).is_ok() {
        fs::set_permissions(&case_dir, fs::Permissions::from_mode(0o755)).expect("chmod back");
        return;
    }
    let result = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"));
    fs::set_permissions(&case_dir, fs::Permissions::from_mode(0o755)).expect("chmod back");
    let err = result.expect_err("unreadable case dir must fail preflight");
    // Phase 1 must stop before Phase 2 writes anything:
    // `ensure_package` creates `.gitignore`, so its absence proves
    // the join never reached the write stage — and the error names
    // the unreadable `cases/a` slot, not a later write failure.
    assert!(err.to_string().contains("cases"), "{err}");
    assert!(!contest_dir.join(".gitignore").exists());
    assert!(!contest_dir.join("src/a.rs").exists());
    assert!(!case_dir.join("problem.json").exists());
}
