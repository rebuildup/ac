use std::fs;

use super::*;
use crate::workspace::{ProblemInfo, init_project};

fn write_problem(dir: &Path, contest: &str, task: &str, label: &str) {
    fs::create_dir_all(dir).expect("mkdir");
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
    .expect("write");
    let _ = label;
}

fn package(root: &Path, name: &str, problems: &[(&str, &str)]) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("mkdir contest");
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname=\"x\"\nversion=\"0.1.0\"\nedition=\"2021\"\n\n[workspace]\n",
    )
    .expect("write manifest");
    for (label, task) in problems {
        write_problem(&dir.join(label), name, task, label);
    }
}

fn root_with(contests: &[(&str, &[(&str, &str)])]) -> (tempfile::TempDir, WorkspaceRoot) {
    let dir = tempfile::tempdir().expect("tempdir");
    init_project(dir.path()).expect("init");
    for (name, problems) in contests {
        package(dir.path(), name, problems);
    }
    let root = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        ac_dir: dir.path().join(".ac"),
    };
    (dir, root)
}

#[test]
fn find_root_walks_ancestors() {
    let (_dir, root) = root_with(&[]);
    let deep = root.root.join("abc350/a/cases");
    fs::create_dir_all(&deep).expect("mkdir deep");
    assert_eq!(find_root(&deep).expect("root").root, root.root);
    assert!(find_root(Path::new("/nonexistent-ac-root")).is_none());
}

#[test]
fn collection_scope_sees_all_contests() {
    let (_dir, root) = root_with(&[
        ("abc350", &[("a", "abc350_a"), ("b", "abc350_b")]),
        ("abc351", &[("a", "abc351_a")]),
    ]);
    let scope = resolve_scope(&root, &root.root);
    assert!(matches!(scope.kind, ScopeKind::Collection));
    let problems = select_problems(&scope, None).expect("all");
    assert_eq!(problems.len(), 3);
}

#[test]
fn contest_and_problem_scopes() {
    let (_dir, root) = root_with(&[("abc350", &[("a", "abc350_a"), ("b", "abc350_b")])]);
    let contest_dir = root.root.join("abc350");
    let scope = resolve_scope(&root, &contest_dir);
    match &scope.kind {
        ScopeKind::Contest(c) => assert_eq!(c.name, "abc350"),
        other => panic!("expected contest scope, got {other:?}"),
    }
    let problems = select_problems(&scope, None).expect("contest all");
    assert_eq!(problems.len(), 2);

    let problem_dir = contest_dir.join("a");
    let scope = resolve_scope(&root, &problem_dir);
    match &scope.kind {
        ScopeKind::Problem { problem, .. } => assert_eq!(problem.label, "a"),
        other => panic!("expected problem scope, got {other:?}"),
    }
    // Bare selector inside problem scope resolves within the contest.
    let problems = select_problems(&scope, Some("b")).expect("b");
    assert_eq!(problems[0].task(), "abc350_b");
}

#[test]
fn standalone_root_is_its_own_contest() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Make dir.path() itself a contest package.
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname=\"x\"\nversion=\"0.1.0\"\nedition=\"2021\"\n\n[workspace]\n",
    )
    .expect("write manifest");
    write_problem(&dir.path().join("a"), "abc350", "abc350_a", "a");
    init_project(dir.path()).expect("init");
    let root = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        ac_dir: dir.path().join(".ac"),
    };
    let scope = resolve_scope(&root, &root.root);
    assert!(matches!(scope.kind, ScopeKind::Contest(_)));
    let scope = resolve_scope(&root, &dir.path().join("a"));
    assert!(matches!(scope.kind, ScopeKind::Problem { .. }));
}

#[test]
fn selectors_resolve_by_path_task_and_label() {
    let (_dir, root) = root_with(&[
        ("abc350", &[("a", "abc350_a")]),
        ("abc351", &[("a", "abc351_a")]),
    ]);
    let scope = resolve_scope(&root, &root.root);
    // contest/label
    let p = select_problems(&scope, Some("abc350/a")).expect("path");
    assert_eq!(p[0].task(), "abc350_a");
    // task id
    let p = select_problems(&scope, Some("abc351_a")).expect("task");
    assert_eq!(p[0].label, "a");
    // contest name
    let p = select_problems(&scope, Some("abc351")).expect("contest");
    assert_eq!(p.len(), 1);
    // bare label ambiguous across contests
    let err = select_problems(&scope, Some("a")).expect_err("ambiguous");
    assert!(err.to_string().contains("ambiguous"));
    // unknown
    assert!(select_problems(&scope, Some("zzz")).is_err());
}

#[test]
fn bare_label_unique_within_contest_scope() {
    let (_dir, root) = root_with(&[("abc350", &[("a", "abc350_a"), ("b", "abc350_b")])]);
    let scope = resolve_scope(&root, &root.root.join("abc350"));
    let p = select_problems(&scope, Some("b")).expect("b");
    assert_eq!(p[0].task(), "abc350_b");
}

#[test]
fn select_problem_requires_single_target() {
    let (_dir, root) = root_with(&[("abc350", &[("a", "abc350_a"), ("b", "abc350_b")])]);
    let scope = resolve_scope(&root, &root.root.join("abc350"));
    assert!(select_problem(&scope, None).is_err());
    assert_eq!(
        select_problem(&scope, Some("a")).expect("a").task(),
        "abc350_a"
    );
    let problem_scope = resolve_scope(&root, &root.root.join("abc350/a"));
    assert_eq!(
        select_problem(&problem_scope, None).expect("self").task(),
        "abc350_a"
    );
}
