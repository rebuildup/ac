use super::*;

#[test]
fn join_copies_one_template_to_new_solutions_and_keeps_existing_bytes() {
    let (_dir, root) = temp_root();
    let template = root.atc_dir.join("template.rs");
    let original = "// 日本語\r\n\r\nfn main() { println!(\"{{}}\"); }\r\n";
    fs::write(&template, original).expect("custom template");
    let contest = root.root.join("abc351");
    commit_joins(
        &root,
        pending_contest(
            "abc351",
            &[("abc351_a", "a"), ("abc351_b", "b"), ("abc351_ex", "ex")],
        ),
    )
    .expect("whole contest join");
    for label in ["a", "b"] {
        assert_eq!(
            fs::read(contest.join(format!("src/{label}.rs"))).expect("solution"),
            original.as_bytes()
        );
    }
    assert!(contest.join("cases/ex/problem.json").is_file());
    assert!(!contest.join("src/ex.rs").exists());

    let next = "fn main() { /* revised */ }";
    fs::write(&template, next).expect("updated template");
    fs::write(contest.join("src/b.rs"), "").expect("empty existing solution");
    commit_joins(&root, pending_problem("abc351", "abc351_c", "c")).expect("single join");
    commit_joins(
        &root,
        pending_contest(
            "abc351",
            &[("abc351_a", "a"), ("abc351_b", "b"), ("abc351_c", "c")],
        ),
    )
    .expect("re-join");
    assert_eq!(
        fs::read(contest.join("src/a.rs")).unwrap(),
        original.as_bytes()
    );
    assert_eq!(fs::read(contest.join("src/b.rs")).unwrap(), b"");
    assert_eq!(fs::read(contest.join("src/c.rs")).unwrap(), next.as_bytes());
}

#[test]
fn join_uses_builtin_template_for_old_workspace() {
    let (_dir, root) = temp_root();
    commit_joins(&root, pending_problem("abc351", "abc351_a", "a")).expect("single join");
    assert_eq!(
        fs::read(root.root.join("abc351/src/a.rs")).unwrap(),
        crate::workspace::template::DEFAULT.as_bytes()
    );
    assert!(!root.atc_dir.join("template.rs").exists());
}

#[test]
fn invalid_template_refuses_join_before_contest_changes() {
    let (_dir, root) = temp_root();
    let template = root.atc_dir.join("template.rs");
    fs::write(&template, [0xff]).expect("invalid UTF-8");
    assert_rejected(&root, "template.rs");
    fs::remove_file(&template).unwrap();
    fs::create_dir(&template).unwrap();
    assert_rejected(&root, "regular file");
}

#[cfg(unix)]
#[test]
fn linked_template_refuses_init_and_join() {
    let (_dir, root) = temp_root();
    let missing = root.root.join("missing.rs");
    std::os::unix::fs::symlink(&missing, root.atc_dir.join("template.rs")).unwrap();
    let err = crate::workspace::init_project(&root.root).expect_err("linked template");
    assert!(err.to_string().contains("symlink"), "{err}");
    assert_rejected(&root, "symlink");
    assert!(!missing.exists());
}

#[cfg(windows)]
#[test]
fn junction_template_refuses_init_and_join() {
    let (_dir, root) = temp_root();
    let outside = root.root.join("outside");
    fs::create_dir(&outside).unwrap();
    crate::workspace::boundary::junction_for_test(&root.atc_dir.join("template.rs"), &outside);
    let err = crate::workspace::init_project(&root.root).expect_err("junctioned template");
    assert!(err.to_string().contains("junction"), "{err}");
    assert_rejected(&root, "junction");
}

fn assert_rejected(root: &WorkspaceRoot, expected: &str) {
    let err = commit_joins(
        root,
        pending_contest("abc351", &[("abc351_a", "a"), ("abc351_b", "b")]),
    )
    .expect_err("invalid template");
    assert!(err.to_string().contains(expected), "{err}");
    assert!(!root.root.join("abc351").exists());
}
