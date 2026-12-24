//! Submit-boundary contract tests (#793 re-audit F3): a linked
//! package/metadata/source/case entry must be refused before the
//! submit body is read — and before `Client` exists, so nothing can
//! reach the network.

use std::fs;

use crate::state::WorkspaceRoot;
#[cfg(unix)]
use crate::workspace::ProblemRef;
use crate::workspace::init_project;
use crate::workspace::scope::ScopeKind;
use crate::workspace::{ContestProject, ProblemInfo, Scope};

use super::submit_solution_inner;

fn write_problem(dir: &std::path::Path, contest: &str, task: &str) {
    fs::create_dir_all(dir).expect("mkdir problem");
    let info = ProblemInfo {
        contest: contest.to_owned(),
        task: task.to_owned(),
        url: format!("https://atcoder.jp/contests/{contest}/tasks/{task}"),
        time_limit: None,
        memory_limit: None,
        score: None,
        samples: 0,
    };
    fs::write(
        dir.join("problem.json"),
        serde_json::to_string(&info).expect("json"),
    )
    .expect("write problem.json");
}

/// Workspace root + one contest package holding problem `a`.
fn fixture() -> (tempfile::TempDir, WorkspaceRoot, Scope) {
    let dir = tempfile::tempdir().expect("tempdir");
    init_project(dir.path()).expect("init");
    let root = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        atc_dir: dir.path().join(".atc"),
    };
    let package = root.root.join("abc350");
    fs::create_dir_all(&package).expect("mkdir package");
    fs::write(
        package.join("Cargo.toml"),
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("manifest");
    write_problem(&package.join("cases/a"), "abc350", "abc350_a");
    let scope = Scope {
        root: root.clone(),
        kind: ScopeKind::Contest(ContestProject {
            dir: package,
            name: "abc350".to_owned(),
        }),
    };
    (dir, root, scope)
}

#[cfg(unix)]
#[test]
fn linked_source_is_refused_before_any_client_or_post() {
    let (_dir, root, scope) = fixture();
    let package = root.root.join("abc350");
    let outside = root.root.join("outside-secret.rs");
    fs::write(&outside, "fn main() { println!(\"outside\"); }\n").expect("sentinel");
    fs::create_dir_all(package.join("src")).expect("mkdir src");
    std::os::unix::fs::symlink(&outside, package.join("src/a.rs")).expect("symlink");

    // `submit_solution_inner` verifies the problem boundary before
    // `Client::new`/`ensure_authenticated` — the sentinel bytes can
    // never become a POST body and no request is ever attempted.
    let err = submit_solution_inner(&root, &scope, Some("a"), None, &|_| {}, &|_| {})
        .expect_err("linked source must be refused");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
}

#[cfg(unix)]
#[test]
fn linked_problem_metadata_is_refused_before_any_client_or_post() {
    let (_dir, root, _scope) = fixture();
    let package = root.root.join("abc350");
    let outside = root.root.join("outside");
    fs::create_dir_all(&outside).expect("mkdir outside");
    write_problem(&outside, "abc999", "abc999_a");
    fs::create_dir_all(package.join("src")).expect("mkdir src");
    fs::write(package.join("src/a.rs"), "fn main() {}\n").expect("src");
    let case_dir = package.join("cases/a");
    fs::remove_file(case_dir.join("problem.json")).expect("rm json");
    std::os::unix::fs::symlink(outside.join("problem.json"), case_dir.join("problem.json"))
        .expect("symlink json");

    // Problem scope resolves the `ProblemRef` directly (scope
    // resolution would refuse the linked metadata earlier — both
    // paths fail before `Client::new`). `verify_files` then refuses
    // the linked `problem.json` itself.
    let problem = ProblemRef {
        package: package.clone(),
        label: "a".to_owned(),
        info: ProblemInfo {
            contest: "abc350".to_owned(),
            task: "abc350_a".to_owned(),
            url: "https://atcoder.jp/contests/abc350/tasks/abc350_a".to_owned(),
            time_limit: None,
            memory_limit: None,
            score: None,
            samples: 0,
        },
    };
    let scope = Scope {
        root: root.clone(),
        kind: ScopeKind::Problem {
            contest: ContestProject {
                dir: package,
                name: "abc350".to_owned(),
            },
            problem,
        },
    };
    let err = submit_solution_inner(&root, &scope, None, None, &|_| {}, &|_| {})
        .expect_err("linked metadata must be refused");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
}

#[cfg(windows)]
#[test]
fn junctioned_source_dir_is_refused_before_any_client_or_post() {
    let (_dir, root, scope) = fixture();
    let package = root.root.join("abc350");
    let outside = root.root.join("outside-src");
    fs::create_dir_all(&outside).expect("mkdir outside");
    fs::write(outside.join("a.rs"), "fn main() {}\n").expect("outside src");
    // Reparse-point equivalent of the unix symlink cases: `src/`
    // itself is a junction, so `verify_files` must refuse before
    // `Client` exists even though problem metadata resolves cleanly.
    crate::workspace::boundary::junction_for_test(&package.join("src"), &outside);

    let err = submit_solution_inner(&root, &scope, Some("a"), None, &|_| {}, &|_| {})
        .expect_err("junctioned case dir must be refused");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
}
