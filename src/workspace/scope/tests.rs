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
        write_problem(&dir.join("cases").join(label), name, task, label);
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
        atc_dir: dir.path().join(".atc"),
    };
    (dir, root)
}

#[test]
fn find_root_walks_ancestors() {
    let (_dir, root) = root_with(&[]);
    let deep = root.root.join("abc350/cases/a");
    fs::create_dir_all(&deep).expect("mkdir deep");
    assert_eq!(find_root(&deep).expect("root").root, root.root);
    assert!(find_root(Path::new("/nonexistent-atc-root")).is_none());
}

#[test]
fn legacy_state_dir_is_not_a_root() {
    // `.ac/` belongs to the retired namespace: it must never resolve
    // as a workspace root, and `atc init` creates `.atc/` alongside
    // it without touching the old directory.
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join(".ac")).expect("mkdir .ac");
    assert!(find_root(dir.path()).is_none());
    let outcome = init_project(dir.path()).expect("init");
    assert!(outcome.created);
    assert!(dir.path().join(".atc").is_dir());
    assert!(dir.path().join(".ac").is_dir());
}

#[test]
fn collection_scope_sees_all_contests() {
    let (_dir, root) = root_with(&[
        ("abc350", &[("a", "abc350_a"), ("b", "abc350_b")]),
        ("abc351", &[("a", "abc351_a")]),
    ]);
    let scope = resolve_scope(&root, &root.root).expect("scope");
    assert!(matches!(scope.kind, ScopeKind::Collection));
    let problems = select_problems(&scope, None).expect("all");
    assert_eq!(problems.len(), 3);
}

#[test]
fn contest_and_problem_scopes() {
    let (_dir, root) = root_with(&[("abc350", &[("a", "abc350_a"), ("b", "abc350_b")])]);
    let contest_dir = root.root.join("abc350");
    let scope = resolve_scope(&root, &contest_dir).expect("scope");
    match &scope.kind {
        ScopeKind::Contest(c) => assert_eq!(c.name, "abc350"),
        other => panic!("expected contest scope, got {other:?}"),
    }
    let problems = select_problems(&scope, None).expect("contest all");
    assert_eq!(problems.len(), 2);

    let problem_dir = contest_dir.join("cases").join("a");
    let scope = resolve_scope(&root, &problem_dir).expect("scope");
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
    write_problem(&dir.path().join("cases/a"), "abc350", "abc350_a", "a");
    init_project(dir.path()).expect("init");
    let root = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        atc_dir: dir.path().join(".atc"),
    };
    let scope = resolve_scope(&root, &root.root).expect("scope");
    assert!(matches!(scope.kind, ScopeKind::Contest(_)));
    let scope = resolve_scope(&root, &dir.path().join("cases/a")).expect("scope");
    assert!(matches!(scope.kind, ScopeKind::Problem { .. }));
}

#[test]
fn selectors_resolve_by_path_task_and_label() {
    let (_dir, root) = root_with(&[
        ("abc350", &[("a", "abc350_a")]),
        ("abc351", &[("a", "abc351_a")]),
    ]);
    let scope = resolve_scope(&root, &root.root).expect("scope");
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
fn compound_key_selector_resolves_official_identity() {
    let (_dir, root) = root_with(&[
        ("abc350", &[("a", "abc350_a")]),
        ("abc351", &[("a", "abc351_a")]),
    ]);
    let scope = resolve_scope(&root, &root.root).expect("scope");
    // `contest/task` is the collision-free official identity: two
    // contests may both have label `a`, and the key picks exactly one.
    let p = select_problems(&scope, Some("abc351/abc351_a")).expect("key");
    assert_eq!(p[0].key(), "abc351/abc351_a");
    assert_eq!(p[0].contest(), "abc351");
    let p = select_problems(&scope, Some("abc350/abc350_a")).expect("key");
    assert_eq!(p[0].key(), "abc350/abc350_a");
    // A key that names no joined problem is an error, not a guess.
    assert!(select_problems(&scope, Some("abc351/abc351_b")).is_err());
}

#[test]
fn key_selector_covers_renamed_standalone_package() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname=\"x\"\nversion=\"0.1.0\"\nedition=\"2021\"\n\n[workspace]\n",
    )
    .expect("write manifest");
    // The directory name differs from the official contest id; the
    // `contest/task` key still resolves through problem.json.
    write_problem(&dir.path().join("cases/a"), "abc350", "abc350_a", "a");
    init_project(dir.path()).expect("init");
    let root = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        atc_dir: dir.path().join(".atc"),
    };
    let scope = resolve_scope(&root, &root.root).expect("scope");
    let p = select_problems(&scope, Some("abc350/abc350_a")).expect("key");
    assert_eq!(p[0].key(), "abc350/abc350_a");
}

#[test]
fn bare_label_unique_within_contest_scope() {
    let (_dir, root) = root_with(&[("abc350", &[("a", "abc350_a"), ("b", "abc350_b")])]);
    let scope = resolve_scope(&root, &root.root.join("abc350")).expect("scope");
    let p = select_problems(&scope, Some("b")).expect("b");
    assert_eq!(p[0].task(), "abc350_b");
}

#[test]
fn select_problem_requires_single_target() {
    let (_dir, root) = root_with(&[("abc350", &[("a", "abc350_a"), ("b", "abc350_b")])]);
    let scope = resolve_scope(&root, &root.root.join("abc350")).expect("scope");
    assert!(select_problem(&scope, None).is_err());
    assert_eq!(
        select_problem(&scope, Some("a")).expect("a").task(),
        "abc350_a"
    );
    let problem_scope = resolve_scope(&root, &root.root.join("abc350/cases/a")).expect("scope");
    assert_eq!(
        select_problem(&problem_scope, None).expect("self").task(),
        "abc350_a"
    );
}

/// A package directory whose problems claim an official identity —
/// used to build cross-package duplicates the shared index must
/// refuse.
fn claiming_package(root: &Path, dir_name: &str, contest: &str, task: &str) {
    let dir = root.join(dir_name);
    fs::create_dir_all(&dir).expect("mkdir package");
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname=\"x\"\nversion=\"0.1.0\"\nedition=\"2021\"\n\n[workspace]\n",
    )
    .expect("write manifest");
    write_problem(&dir.join("cases/a"), contest, task, "a");
}

#[test]
fn duplicate_identity_across_packages_fails_every_scope() {
    let (_dir, root) = root_with(&[]);
    package(&root.root, "abc350", &[("a", "abc350_a")]);
    // A copied package claims the same official identity under a
    // different directory name.
    claiming_package(&root.root, "backup", "abc350", "abc350_a");

    // Collection scope: the shared index refuses before any selector
    // or default can pick a winner.
    let scope = resolve_scope(&root, &root.root).expect("scope");
    let err = select_problems(&scope, None).expect_err("collection default must fail");
    assert!(err.to_string().contains("both claim"), "{err}");
    let err = select_problems(&scope, Some("a")).expect_err("selector must fail");
    assert!(err.to_string().contains("both claim"), "{err}");

    // Contest scope shares the same index — a local scan would have
    // missed the foreign claimant and allowed a colliding result key.
    let scope = resolve_scope(&root, &root.root.join("abc350")).expect("scope");
    let err = select_problems(&scope, None).expect_err("contest default must fail");
    assert!(err.to_string().contains("both claim"), "{err}");
    let err =
        select_problems(&scope, Some("abc350/abc350_a")).expect_err("compound selector must fail");
    assert!(err.to_string().contains("both claim"), "{err}");
}

#[test]
fn source_path_selectors_resolve() {
    let (_dir, root) = root_with(&[
        ("abc350", &[("a", "abc350_a")]),
        ("abc351", &[("a", "abc351_a")]),
    ]);
    let scope = resolve_scope(&root, &root.root).expect("scope");
    // `src/<label>.rs` is ambiguous across contests, like the bare
    // label — never a first-match guess.
    let err = select_problems(&scope, Some("src/a.rs")).expect_err("ambiguous");
    assert!(err.to_string().contains("ambiguous"), "{err}");
    // `<contest>/src/<label>.rs` pins the package.
    let p = select_problems(&scope, Some("abc350/src/a.rs")).expect("qualified");
    assert_eq!(p[0].key(), "abc350/abc350_a");
    // The filesystem spelling of the source may differ in case.
    let p = select_problems(&scope, Some("abc351/src/A.rs")).expect("case-folded");
    assert_eq!(p[0].key(), "abc351/abc351_a");
    // Unknown source paths fail closed.
    assert!(select_problems(&scope, Some("src/zzz.rs")).is_err());
    assert!(select_problems(&scope, Some("abc350/src/zzz.rs")).is_err());
}

#[test]
fn source_path_selector_inside_contest_scope() {
    let (_dir, root) = root_with(&[("abc350", &[("a", "abc350_a"), ("b", "abc350_b")])]);
    let scope = resolve_scope(&root, &root.root.join("abc350")).expect("scope");
    let p = select_problems(&scope, Some("src/b.rs")).expect("src selector");
    assert_eq!(p[0].task(), "abc350_b");
}

#[test]
fn windows_backslash_source_selectors_resolve() {
    let (_dir, root) = root_with(&[("abc350", &[("a", "abc350_a"), ("b", "abc350_b")])]);
    let scope = resolve_scope(&root, &root.root.join("abc350")).expect("scope");
    // `src\a.rs` is the Windows spelling of `src/a.rs`.
    let p = select_problems(&scope, Some("src\\a.rs")).expect("backslash selector");
    assert_eq!(p[0].task(), "abc350_a");
    let p = select_problems(&scope, Some("abc350\\src\\b.rs")).expect("qualified");
    assert_eq!(p[0].task(), "abc350_b");
}

#[test]
fn invalid_problem_metadata_errors_instead_of_widening() {
    let (_dir, root) = root_with(&[("abc350", &[("a", "abc350_a")])]);
    let problem_dir = root.root.join("abc350/cases/a");
    fs::write(problem_dir.join("problem.json"), "not json").expect("corrupt");
    // cwd inside the broken problem dir must error — never fall
    // back to contest scope and run the whole contest.
    let err = resolve_scope(&root, &problem_dir).expect_err("invalid metadata");
    assert!(
        err.to_string().contains("invalid problem directory"),
        "{err}"
    );
    // A `problem.json` that is itself a directory is just as invalid.
    fs::remove_file(problem_dir.join("problem.json")).expect("rm");
    fs::create_dir(problem_dir.join("problem.json")).expect("mkdir json");
    assert!(resolve_scope(&root, &problem_dir).is_err());
}

#[cfg(unix)]
#[test]
fn linked_problem_dir_and_metadata_error_instead_of_widening() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_project(dir.path()).expect("init");
    let root = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        atc_dir: dir.path().join(".atc"),
    };
    package(dir.path(), "abc350", &[("a", "abc350_a")]);
    let outside = dir.path().join("outside");
    fs::create_dir_all(&outside).expect("mkdir outside");

    // A symlinked `cases/<label>` must error, not widen to contest.
    let link = root.root.join("abc350/cases/b");
    std::os::unix::fs::symlink(&outside, &link).expect("symlink dir");
    let err = resolve_scope(&root, &link).expect_err("linked problem dir");
    assert!(err.to_string().contains("symlink/junction"), "{err}");

    // A linked `problem.json` inside a real dir must error too.
    let real = root.root.join("abc350/cases/c");
    fs::create_dir_all(&real).expect("mkdir c");
    let target = outside.join("problem.json");
    write_problem(&outside, "abc350", "abc350_c", "c");
    std::os::unix::fs::symlink(&target, real.join("problem.json")).expect("symlink json");
    let err = resolve_scope(&root, &real).expect_err("linked metadata");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
}

#[cfg(unix)]
#[test]
fn symlinked_contest_dir_errors_instead_of_collection_scope() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_project(dir.path()).expect("init");
    let root = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        atc_dir: dir.path().join(".atc"),
    };
    package(dir.path(), "abc350", &[("a", "abc350_a")]);
    let outside = dir.path().join("outside-contest");
    fs::create_dir_all(&outside).expect("mkdir outside");
    let link = root.root.join("linked");
    std::os::unix::fs::symlink(&outside, &link).expect("symlink");
    let nested = link.join("deeper");
    fs::create_dir_all(&nested).expect("mkdir nested");
    let err = resolve_scope(&root, &nested).expect_err("linked contest dir");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
}

#[test]
fn source_path_selectors_fold_src_and_package_name() {
    let (_dir, root) = root_with(&[
        ("abc350", &[("a", "abc350_a")]),
        ("abc351", &[("a", "abc351_a")]),
    ]);
    let scope = resolve_scope(&root, &root.root).expect("scope");
    // The `src` path element folds case like the label and `.rs`.
    let p = select_problems(&scope, Some("Src/a.rs")).expect_err("still ambiguous");
    assert!(p.to_string().contains("ambiguous"), "{p}");
    // The qualified form pins the package; both the package name
    // and the `src` element fold case.
    for selector in ["ABC350/src/a.rs", "abc350/SRC/a.rs", "ABC350/Src/A.rs"] {
        let p = select_problems(&scope, Some(selector)).expect(selector);
        assert_eq!(p[0].key(), "abc350/abc350_a", "{selector}");
    }
    // The `contest/label` directory form folds the package name too.
    let p = select_problems(&scope, Some("ABC350/a")).expect("contest/label");
    assert_eq!(p[0].key(), "abc350/abc350_a");
}

#[test]
fn key_selector_keeps_priority_over_case_variant_package() {
    let (_dir, root) = root_with(&[]);
    // Package dir `ABC350` folds to contest `abc350`, but no
    // exact-case `abc350` package exists. The official `contest/task`
    // key must keep the priority it had before case-folding: the
    // `contest/label` path form must not preempt it.
    let dir = root.root.join("ABC350");
    fs::create_dir_all(&dir).expect("mkdir package");
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname=\"x\"\nversion=\"0.1.0\"\nedition=\"2021\"\n\n[workspace]\n",
    )
    .expect("write manifest");
    write_problem(&dir.join("cases/a"), "abc350", "abc350_a", "a");
    // A second problem whose *label* equals the would-be key's
    // task part: path-form matching would wrongly select it.
    write_problem(
        &dir.join("cases/abc350_a"),
        "abc350",
        "abc350_b",
        "abc350_a",
    );
    let scope = resolve_scope(&root, &root.root).expect("scope");
    let p = select_problems(&scope, Some("abc350/abc350_a")).expect("key");
    assert_eq!(p[0].task(), "abc350_a");
    assert_eq!(p[0].label, "a");
    // Selectors that are not official keys still resolve through
    // the case-folded path form.
    let p = select_problems(&scope, Some("abc350/a")).expect("path");
    assert_eq!(p[0].task(), "abc350_a");
    let p = select_problems(&scope, Some("ABC350/abc350_a")).expect("exact dir");
    assert_eq!(p[0].task(), "abc350_b");
}

#[test]
fn case_folded_label_twins_are_ambiguous_not_first_match() {
    let (_dir, root) = root_with(&[]);
    package(
        &root.root,
        "abc350",
        &[("A", "abc350_A"), ("a", "abc350_a")],
    );
    // `cases/A` and `cases/a` coexist only on case-sensitive
    // volumes; elsewhere they are the same directory.
    let upper = root.root.join("abc350/cases/A");
    let lower = root.root.join("abc350/cases/a");
    if fs::canonicalize(&upper).ok() == fs::canonicalize(&lower).ok() {
        return;
    }
    for scope_dir in [root.root.clone(), root.root.join("abc350")] {
        let scope = resolve_scope(&root, &scope_dir).expect("scope");
        for selector in ["abc350/a", "abc350/A", "abc350/src/a.rs"] {
            let err = select_problems(&scope, Some(selector))
                .expect_err(&format!("{selector} must be ambiguous"));
            assert!(err.to_string().contains("ambiguous"), "{selector}: {err}");
        }
        // The exact official identity still resolves unambiguously.
        let p = select_problems(&scope, Some("abc350/abc350_A")).expect("task key");
        assert_eq!(p[0].label, "A");
    }
}
