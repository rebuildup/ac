//! Commit-phase boundary contract tests (#774 re-audit): legacy
//! layout refusal, symlinked write targets, package contest
//! coherence, and cross-label task claims — all fail closed before
//! the first write.

use std::fs;
use std::path::{Path, PathBuf};

use super::commit::{PendingItem, PendingJoin};
use crate::parse::problem::{LocalizedStatement, ProblemStatement};
use crate::state::WorkspaceRoot;
use crate::workspace::{ContestProject, ProblemInfo, canonical_problem_url};

fn commit_joins(
    root: &WorkspaceRoot,
    pending: PendingJoin,
) -> crate::error::Result<Vec<super::JoinedProblem>> {
    super::commit::commit_joins(root, pending, None)
}

fn temp_root() -> (tempfile::TempDir, WorkspaceRoot) {
    let dir = tempfile::tempdir().expect("tempdir");
    let atc_dir = dir.path().join(".atc");
    fs::create_dir_all(&atc_dir).expect("mkdir .atc");
    let root = dir.path().to_path_buf();
    (dir, WorkspaceRoot { root, atc_dir })
}

fn statement(contest: &str, task: &str) -> ProblemStatement {
    ProblemStatement {
        contest: contest.to_owned(),
        task: task.to_owned(),
        score: None,
        time_limit: None,
        memory_limit: None,
        statements: vec![LocalizedStatement {
            lang: "en".to_owned(),
            sections: vec![],
            samples: vec![],
        }],
    }
}

fn pending_problem(contest: &str, task: &str, label: &str) -> PendingJoin {
    PendingJoin::Problem {
        contest: contest.to_owned(),
        task: task.to_owned(),
        label: label.to_owned(),
        statement: statement(contest, task),
    }
}

fn pending_contest(contest: &str, tasks: &[(&str, &str)]) -> PendingJoin {
    PendingJoin::Contest {
        contest: contest.to_owned(),
        items: tasks
            .iter()
            .map(|(task, label)| PendingItem {
                label: (*label).to_owned(),
                task: (*task).to_owned(),
                statement: statement(contest, task),
            })
            .collect(),
    }
}

/// Writes a valid `problem.json` claiming `contest`/`task`.
fn write_problem(dir: &Path, contest: &str, task: &str) {
    fs::create_dir_all(dir).expect("mkdir problem");
    let info = ProblemInfo {
        contest: contest.to_owned(),
        task: task.to_owned(),
        url: canonical_problem_url(contest, task),
        time_limit: None,
        memory_limit: None,
        score: None,
        samples: 0,
    };
    fs::write(
        dir.join("problem.json"),
        serde_json::to_string_pretty(&info).expect("json"),
    )
    .expect("write problem.json");
}

/// A contest package directory with a manifest (required for
/// `is_contest_package` discovery and `ensure_adoptable`).
fn package_dir(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("mkdir contest");
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("write manifest");
    dir
}

/// A recognized contest package (manifest + one valid problem) is
/// adoptable without the deep skeleton scan — per-item counterpart
/// rules in `validate_items` are what guard it.
fn recognized_package(project: &WorkspaceRoot) -> PathBuf {
    let contest_dir = package_dir(&project.root, "abc351");
    write_problem(&contest_dir.join("cases/z"), "abc351", "abc351_z");
    contest_dir
}

/// Builds a pre-#774 flat-layout root and returns the project plus
/// the sentinel bytes that must survive any refused join untouched.
fn legacy_root() -> (
    tempfile::TempDir,
    WorkspaceRoot,
    Vec<u8>,
    Vec<u8>,
    Vec<u8>,
    Vec<u8>,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root_path = dir.path().to_path_buf();
    fs::create_dir_all(root_path.join(".atc")).expect("mkdir .atc");
    fs::write(root_path.join(".atc/state.json"), "{\"sentinel\":1}").expect("state.json");
    fs::write(root_path.join("Cargo.toml"), "[package]\nname=\"legacy\"\n").expect("manifest");
    fs::create_dir_all(root_path.join("src/bin")).expect("mkdir src/bin");
    fs::write(root_path.join("src/bin/a.rs"), "fn main() {}\n").expect("bin");
    fs::create_dir_all(root_path.join("cases/a")).expect("mkdir cases");
    fs::write(root_path.join("cases/a/in.txt"), "old case\n").expect("old case");
    let state = fs::read(root_path.join(".atc/state.json")).expect("read state");
    let manifest = fs::read(root_path.join("Cargo.toml")).expect("read manifest");
    let bin = fs::read(root_path.join("src/bin/a.rs")).expect("read bin");
    let case = fs::read(root_path.join("cases/a/in.txt")).expect("read case");
    let project = WorkspaceRoot {
        root: root_path,
        atc_dir: dir.path().join(".atc"),
    };
    (dir, project, state, manifest, bin, case)
}

#[test]
fn legacy_flat_layout_is_refused_and_left_byte_identical() {
    let (_dir, project, state_before, manifest_before, bin_before, case_before) = legacy_root();
    let root_path = project.root.clone();

    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("legacy layout must be refused");
    assert!(err.to_string().contains("retired flat layout"), "{err}");

    // Nothing was created, moved, or rewritten.
    assert_eq!(
        fs::read(root_path.join(".atc/state.json")).expect("state"),
        state_before
    );
    assert_eq!(
        fs::read(root_path.join("Cargo.toml")).expect("manifest"),
        manifest_before
    );
    assert_eq!(
        fs::read(root_path.join("src/bin/a.rs")).expect("bin"),
        bin_before
    );
    assert_eq!(
        fs::read(root_path.join("cases/a/in.txt")).expect("case"),
        case_before
    );
    assert!(!root_path.join("abc351").exists());
    assert!(!root_path.join(".atc/workspace.lock").exists());
}

#[test]
fn join_target_refuses_legacy_root_before_any_side_effect() {
    let (_dir, project, state_before, manifest_before, bin_before, case_before) = legacy_root();
    let root_path = project.root.clone();
    // Snapshot `.atc/` contents: the shared entry must not even create
    // the activity directory or default config before refusing.
    let mut atc_entries_before: Vec<_> = fs::read_dir(&project.atc_dir)
        .expect("read .atc")
        .map(|e| e.expect("entry").file_name())
        .collect();
    atc_entries_before.sort();

    // The guard precedes target parsing, Client construction, and
    // every atcoder call — the error is the legacy refusal itself,
    // proving zero network/registration side effects on the shared
    // CLI/TUI path.
    let err = super::join_target(&project, "abc351_a", &|_| {}, &|_| {})
        .expect_err("legacy layout must be refused at the entry");
    assert!(err.to_string().contains("retired flat layout"), "{err}");

    let mut atc_entries_after: Vec<_> = fs::read_dir(&project.atc_dir)
        .expect("read .atc")
        .map(|e| e.expect("entry").file_name())
        .collect();
    atc_entries_after.sort();
    assert_eq!(atc_entries_before, atc_entries_after);
    assert!(!project.atc_dir.join("activities").exists());
    assert!(!project.atc_dir.join("config.json").exists());
    assert_eq!(
        fs::read(root_path.join(".atc/state.json")).expect("state"),
        state_before
    );
    assert_eq!(
        fs::read(root_path.join("Cargo.toml")).expect("manifest"),
        manifest_before
    );
    assert_eq!(
        fs::read(root_path.join("src/bin/a.rs")).expect("bin"),
        bin_before
    );
    assert_eq!(
        fs::read(root_path.join("cases/a/in.txt")).expect("case"),
        case_before
    );
    assert!(!root_path.join("abc351").exists());
}

#[test]
fn join_refuses_package_holding_a_foreign_contest() {
    let (_dir, project) = temp_root();
    let contest_dir = package_dir(&project.root, "abc351");
    write_problem(&contest_dir.join("cases/x"), "abc999", "abc999_x");

    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("foreign contest in package must be refused");
    assert!(err.to_string().contains("already holds problems"), "{err}");
    // No problem directory or manifest change was made.
    assert!(!contest_dir.join("cases/a").exists());
}

#[test]
fn join_refuses_mixed_contest_package() {
    let (_dir, project) = temp_root();
    let contest_dir = package_dir(&project.root, "abc351");
    // Package already holds BOTH contests — itself a collision the
    // join must not deepen.
    write_problem(&contest_dir.join("cases/a"), "abc351", "abc351_a");
    write_problem(&contest_dir.join("cases/b"), "abc999", "abc999_b");

    // The shared collection index refuses the mixed package before
    // per-item validation even runs — still fail-closed, no writes.
    let err = commit_joins(&project, pending_problem("abc351", "abc351_b", "b"))
        .expect_err("mixed package must be refused");
    assert!(
        err.to_string().contains("multiple contests")
            || err.to_string().contains("already holds problems"),
        "{err}"
    );
}

#[test]
fn join_refuses_cross_label_claim_of_same_task() {
    let (_dir, project) = temp_root();
    let contest_dir = package_dir(&project.root, "abc351");
    // A renamed directory still claims the official task; joining
    // the same task under its official label must not create a
    // second claimant.
    write_problem(&contest_dir.join("cases/old"), "abc351", "abc351_a");

    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("cross-label claim must be refused");
    assert!(err.to_string().contains("already claims"), "{err}");
    assert!(!contest_dir.join("cases/a").exists());
}

#[test]
fn rejoin_same_label_and_task_is_allowed() {
    let (_dir, project) = temp_root();
    let contest_dir = package_dir(&project.root, "abc351");
    write_problem(&contest_dir.join("cases/a"), "abc351", "abc351_a");
    fs::create_dir_all(contest_dir.join("src")).expect("mkdir src");
    fs::write(contest_dir.join("src/a.rs"), "fn main() {}\n").expect("src");

    // Same identity under the same label: idempotent re-join.
    commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect("re-join same identity");
    assert!(contest_dir.join("src/a.rs").is_file());
}

#[cfg(unix)]
#[test]
fn join_refuses_symlinked_contest_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let atc_dir = dir.path().join(".atc");
    fs::create_dir_all(&atc_dir).expect("mkdir .atc");
    let project = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        atc_dir,
    };
    let outside = dir.path().join("outside");
    fs::create_dir_all(&outside).expect("mkdir outside");
    let sentinel = outside.join("sentinel.txt");
    fs::write(&sentinel, "do not touch").expect("sentinel");
    std::os::unix::fs::symlink(&outside, dir.path().join("abc351")).expect("symlink");

    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("linked contest dir must be refused");
    assert!(err.to_string().contains("symlink"), "{err}");
    assert_eq!(
        fs::read_to_string(&sentinel).expect("sentinel"),
        "do not touch"
    );
    assert!(!outside.join("a").exists());
}

#[cfg(unix)]
#[test]
fn join_refuses_symlinked_cases_dir() {
    let (_dir, project) = temp_root();
    let contest_dir = package_dir(&project.root, "abc351");
    // The package must already be a recognizable contest package —
    // a stray non-atc directory would make the contest dir itself
    // foreign (covered by `ensure_adoptable`).
    write_problem(&contest_dir.join("cases/z"), "abc351", "abc351_z");
    fs::create_dir_all(contest_dir.join("cases")).expect("mkdir cases");
    let outside = project.root.join("outside-cases");
    fs::create_dir_all(&outside).expect("mkdir outside");
    let sentinel = outside.join("sentinel.txt");
    fs::write(&sentinel, "do not touch").expect("sentinel");
    std::os::unix::fs::symlink(&outside, contest_dir.join("cases/a")).expect("symlink case dir");

    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("linked case dir must be refused");
    assert!(err.to_string().contains("symlink"), "{err}");
    assert_eq!(
        fs::read_to_string(&sentinel).expect("sentinel"),
        "do not touch"
    );
    assert!(!outside.join("problem.json").exists());
    assert!(!outside.join("sample_1.in").exists());
}

#[cfg(unix)]
#[test]
fn join_refuses_symlinked_src_dir() {
    let (_dir, project) = temp_root();
    let contest_dir = package_dir(&project.root, "abc351");
    // A real problem makes the package recognizable; the linked
    // `src/` tree must never receive the solution scaffold.
    write_problem(&contest_dir.join("cases/z"), "abc351", "abc351_z");
    let outside = project.root.join("outside-src");
    fs::create_dir_all(&outside).expect("mkdir outside");
    let sentinel = outside.join("sentinel.txt");
    fs::write(&sentinel, "do not touch").expect("sentinel");
    std::os::unix::fs::symlink(&outside, contest_dir.join("src")).expect("symlink src");

    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("linked src dir must be refused");
    assert!(err.to_string().contains("symlink"), "{err}");
    assert_eq!(
        fs::read_to_string(&sentinel).expect("sentinel"),
        "do not touch"
    );
    assert!(!outside.join("a.rs").exists());
}

#[test]
fn join_refuses_nonempty_unrecognized_case_slot() {
    let (_dir, project) = temp_root();
    let contest_dir = recognized_package(&project);
    // Inside an already-valid package a `cases/<label>/` directory
    // holding files but no `problem.json` is unverified content —
    // refused, and every byte is preserved.
    fs::create_dir_all(contest_dir.join("cases/a")).expect("mkdir a");
    fs::write(contest_dir.join("cases/a/notes.txt"), "user file").expect("user file");

    let err = commit_joins(&project, pending_contest("abc351", &[("abc351_a", "a")]))
        .expect_err("unverified case slot must be refused");
    assert!(err.to_string().contains("no valid problem.json"), "{err}");
    assert_eq!(
        fs::read_to_string(contest_dir.join("cases/a/notes.txt")).expect("user file"),
        "user file"
    );
    assert!(!contest_dir.join("cases/a/problem.json").exists());
    assert!(!contest_dir.join("src/a.rs").exists());
}

#[test]
fn standalone_root_rejects_foreign_contest_join() {
    let dir = tempfile::tempdir().expect("tempdir");
    let atc_dir = dir.path().join(".atc");
    fs::create_dir_all(&atc_dir).expect("mkdir .atc");
    // Standalone contest package at the root itself.
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"abc351\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("manifest");
    write_problem(&dir.path().join("cases/a"), "abc351", "abc351_a");
    let project = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        atc_dir,
    };

    let err = commit_joins(&project, pending_problem("abc352", "abc352_a", "a"))
        .expect_err("foreign contest join into standalone root must fail");
    assert!(
        err.to_string().contains("standalone contest project"),
        "{err}"
    );
    assert!(!dir.path().join("src/a.rs").exists());
}

mod preflight;
mod rust_env;
mod template;
