//! Commit-phase boundary contract tests (#774 re-audit): legacy
//! layout refusal, symlinked write targets, package contest
//! coherence, and cross-label task claims — all fail closed before
//! the first write.

use std::fs;
use std::path::{Path, PathBuf};

use super::commit::{PendingItem, PendingJoin, commit_joins};
use crate::parse::problem::{LocalizedStatement, ProblemStatement};
use crate::state::WorkspaceRoot;
use crate::workspace::{ContestProject, ProblemInfo, canonical_problem_url};

fn temp_root() -> (tempfile::TempDir, WorkspaceRoot) {
    let dir = tempfile::tempdir().expect("tempdir");
    let ac_dir = dir.path().join(".ac");
    fs::create_dir_all(&ac_dir).expect("mkdir .ac");
    let root = dir.path().to_path_buf();
    (dir, WorkspaceRoot { root, ac_dir })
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

#[test]
fn legacy_flat_layout_is_refused_and_left_byte_identical() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root_path = dir.path().to_path_buf();
    // Pre-#774 markers: `.ac/state.json` + root `Cargo.toml` + the
    // old `src/bin` tree.
    fs::create_dir_all(root_path.join(".ac")).expect("mkdir .ac");
    fs::write(root_path.join(".ac/state.json"), "{\"sentinel\":1}").expect("state.json");
    fs::write(root_path.join("Cargo.toml"), "[package]\nname=\"legacy\"\n").expect("manifest");
    fs::create_dir_all(root_path.join("src/bin")).expect("mkdir src/bin");
    fs::write(root_path.join("src/bin/a.rs"), "fn main() {}\n").expect("bin");
    let state_before = fs::read(root_path.join(".ac/state.json")).expect("read state");
    let manifest_before = fs::read(root_path.join("Cargo.toml")).expect("read manifest");
    let bin_before = fs::read(root_path.join("src/bin/a.rs")).expect("read bin");

    let project = WorkspaceRoot {
        root: root_path.clone(),
        ac_dir: root_path.join(".ac"),
    };
    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("legacy layout must be refused");
    assert!(err.to_string().contains("retired flat layout"), "{err}");

    // Nothing was created, moved, or rewritten.
    assert_eq!(
        fs::read(root_path.join(".ac/state.json")).expect("state"),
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
    assert!(!root_path.join("abc351").exists());
    assert!(!root_path.join(".ac/workspace.lock").exists());
}

#[test]
fn join_refuses_package_holding_a_foreign_contest() {
    let (_dir, project) = temp_root();
    let contest_dir = package_dir(&project.root, "abc351");
    write_problem(&contest_dir.join("x"), "abc999", "abc999_x");

    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("foreign contest in package must be refused");
    assert!(err.to_string().contains("already holds problems"), "{err}");
    // No problem directory or manifest change was made.
    assert!(!contest_dir.join("a").exists());
}

#[test]
fn join_refuses_mixed_contest_package() {
    let (_dir, project) = temp_root();
    let contest_dir = package_dir(&project.root, "abc351");
    // Package already holds BOTH contests — itself a collision the
    // join must not deepen.
    write_problem(&contest_dir.join("a"), "abc351", "abc351_a");
    write_problem(&contest_dir.join("b"), "abc999", "abc999_b");

    let err = commit_joins(&project, pending_problem("abc351", "abc351_b", "b"))
        .expect_err("mixed package must be refused");
    assert!(err.to_string().contains("already holds problems"), "{err}");
}

#[test]
fn join_refuses_cross_label_claim_of_same_task() {
    let (_dir, project) = temp_root();
    let contest_dir = package_dir(&project.root, "abc351");
    // A renamed directory still claims the official task; joining
    // the same task under its official label must not create a
    // second claimant.
    write_problem(&contest_dir.join("old"), "abc351", "abc351_a");

    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("cross-label claim must be refused");
    assert!(err.to_string().contains("already claims"), "{err}");
    assert!(!contest_dir.join("a").exists());
}

#[test]
fn rejoin_same_label_and_task_is_allowed() {
    let (_dir, project) = temp_root();
    let contest_dir = package_dir(&project.root, "abc351");
    write_problem(&contest_dir.join("a"), "abc351", "abc351_a");
    fs::write(contest_dir.join("a/main.rs"), "fn main() {}\n").expect("main.rs");

    // Same identity under the same label: idempotent re-join.
    commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect("re-join same identity");
    assert!(contest_dir.join("a/main.rs").is_file());
}

#[cfg(unix)]
#[test]
fn join_refuses_symlinked_contest_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ac_dir = dir.path().join(".ac");
    fs::create_dir_all(&ac_dir).expect("mkdir .ac");
    let project = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        ac_dir,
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
    // a stray non-ac directory would make the contest dir itself
    // foreign (covered by `ensure_adoptable`).
    write_problem(&contest_dir.join("z"), "abc351", "abc351_z");
    let problem_dir = contest_dir.join("a");
    fs::create_dir_all(&problem_dir).expect("mkdir a");
    write_problem(&problem_dir, "abc351", "abc351_a");
    let outside = project.root.join("outside-cases");
    fs::create_dir_all(&outside).expect("mkdir outside");
    let sentinel = outside.join("sentinel.txt");
    fs::write(&sentinel, "do not touch").expect("sentinel");
    std::os::unix::fs::symlink(&outside, problem_dir.join("cases")).expect("symlink cases");

    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("linked cases dir must be refused");
    assert!(err.to_string().contains("symlink"), "{err}");
    assert_eq!(
        fs::read_to_string(&sentinel).expect("sentinel"),
        "do not touch"
    );
    assert!(!outside.join("sample_1.in").exists());
}

#[cfg(unix)]
#[test]
fn join_refuses_symlinked_problem_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ac_dir = dir.path().join(".ac");
    fs::create_dir_all(&ac_dir).expect("mkdir .ac");
    let project = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        ac_dir,
    };
    let outside = dir.path().join("outside-problem");
    write_problem(&outside, "abc351", "abc351_a");
    let contest_dir = package_dir(&project.root, "abc351");
    // A real problem makes the package recognizable so the
    // problem-directory symlink guard — not `ensure_adoptable` — is
    // what refuses the join.
    write_problem(&contest_dir.join("z"), "abc351", "abc351_z");
    std::os::unix::fs::symlink(&outside, contest_dir.join("a")).expect("symlink problem");

    let err = commit_joins(&project, pending_problem("abc351", "abc351_a", "a"))
        .expect_err("linked problem dir must be refused");
    assert!(err.to_string().contains("symlink"), "{err}");
}

#[test]
fn join_adopts_plain_directory_without_clobbering() {
    let (_dir, project) = temp_root();
    let contest_dir = package_dir(&project.root, "abc351");
    // Inside an already-valid package a plain directory named like
    // the label is adopted — every pre-existing file is kept.
    write_problem(&contest_dir.join("z"), "abc351", "abc351_z");
    fs::create_dir_all(contest_dir.join("a")).expect("mkdir a");
    fs::write(contest_dir.join("a/notes.txt"), "user file").expect("user file");

    commit_joins(&project, pending_contest("abc351", &[("abc351_a", "a")]))
        .expect("adopt plain directory");
    assert_eq!(
        fs::read_to_string(contest_dir.join("a/notes.txt")).expect("user file"),
        "user file"
    );
    assert!(contest_dir.join("a/problem.json").is_file());
    assert!(contest_dir.join("a/main.rs").is_file());
}

#[test]
fn standalone_root_rejects_foreign_contest_join() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ac_dir = dir.path().join(".ac");
    fs::create_dir_all(&ac_dir).expect("mkdir .ac");
    // Standalone contest package at the root itself.
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"abc351\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("manifest");
    write_problem(&dir.path().join("a"), "abc351", "abc351_a");
    let project = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        ac_dir,
    };

    let err = commit_joins(&project, pending_problem("abc352", "abc352_a", "a"))
        .expect_err("foreign contest join into standalone root must fail");
    assert!(
        err.to_string().contains("standalone contest project"),
        "{err}"
    );
    assert!(!dir.path().join("abc352_a").exists());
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
