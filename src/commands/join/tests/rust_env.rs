use super::*;

#[test]
fn new_contest_gets_standalone_locked_rust_files_and_keeps_handedited_files() {
    let (_dir, root) = temp_root();
    let settings = root.atc_dir.join("rust.toml");
    fs::write(&settings, "snapshot = 'bundled'\n").unwrap();
    fs::write(root.atc_dir.join("template.rs"), "fn main() {}\n").unwrap();

    let join = |contest: &str, label: &str| {
        let env = crate::rust_env::for_join(&root, contest, &|_| {}).unwrap();
        super::super::commit::commit_joins(
            &root,
            pending_problem(contest, &format!("{contest}_{label}"), label),
            Some(&env),
        )
        .unwrap();
    };
    let contest = root.root.join("abc351");
    fs::create_dir(&contest).unwrap();
    assert!(pending_problem("abc351", "abc351_a", "a").needs_new_package(&root));
    join("abc351", "a");
    let manifest = fs::read_to_string(contest.join("Cargo.toml")).unwrap();
    let lock = fs::read_to_string(contest.join("Cargo.lock")).unwrap();
    assert!(manifest.contains("edition = \"2024\""));
    assert!(manifest.contains("proconio = { version = \"=0.5.0\", features = [\"derive\"] }"));
    assert!(manifest.contains("path = \"src/a.rs\""));
    assert!(lock.contains("name = \"abc351\"\nversion = \"0.1.0\""));
    assert!(!lock.contains("name = \"main\"\nversion = \"0.0.0\""));
    assert!(
        fs::read_to_string(contest.join(".cargo/config.toml"))
            .unwrap()
            .contains("\"--cfg\", \"atcoder\"")
    );
    assert_eq!(
        fs::read_to_string(contest.join("src/a.rs")).unwrap(),
        "fn main() {}\n"
    );

    let manual = "[toolchain]\nchannel = \"1.90.0\"\n";
    fs::write(contest.join("rust-toolchain.toml"), manual).unwrap();
    fs::write(
        &settings,
        "snapshot = 'bundled'\ntoolchain = '1.85.0'\nedition = '2021'\ndependencies = 'none'\n",
    )
    .unwrap();
    join("abc351", "a");
    assert_eq!(
        fs::read_to_string(contest.join("rust-toolchain.toml")).unwrap(),
        manual
    );
    assert_eq!(
        fs::read_to_string(contest.join("Cargo.toml")).unwrap(),
        manifest
    );
    assert_eq!(
        fs::read_to_string(contest.join("Cargo.lock")).unwrap(),
        lock
    );
    join("abc352", "a");
    let second = root.root.join("abc352");
    let second_manifest = fs::read_to_string(second.join("Cargo.toml")).unwrap();
    assert!(second_manifest.contains("edition = \"2021\""));
    assert!(!second_manifest.contains("[dependencies]"));
    assert!(
        fs::read_to_string(second.join("rust-toolchain.toml"))
            .unwrap()
            .contains("\"1.85.0\"")
    );
    assert!(
        fs::read_to_string(second.join("Cargo.lock"))
            .unwrap()
            .contains("name = \"abc352\"")
    );
}

#[test]
fn invalid_template_does_not_publish_any_rust_files() {
    let (_dir, root) = temp_root();
    fs::write(root.atc_dir.join("rust.toml"), "snapshot = 'bundled'\n").unwrap();
    fs::write(root.atc_dir.join("template.rs"), [0xff]).unwrap();
    let env = crate::rust_env::for_join(&root, "abc351", &|_| {}).unwrap();
    let err = super::super::commit::commit_joins(
        &root,
        pending_problem("abc351", "abc351_a", "a"),
        Some(&env),
    )
    .expect_err("invalid template should block the package");
    assert!(err.to_string().contains("template.rs"));
    assert!(!root.root.join("abc351").exists());
}

#[test]
fn inspect_and_apply_requires_an_unchanged_plan_and_preserves_joined_content() {
    use crate::rust_env::update::run_for_contest;

    let (_dir, root) = temp_root();
    let settings = root.atc_dir.join("rust.toml");
    fs::write(&settings, "snapshot = 'bundled'\n").unwrap();
    let env = crate::rust_env::for_join(&root, "abc351", &|_| {}).unwrap();
    super::super::commit::commit_joins(
        &root,
        pending_problem("abc351", "abc351_a", "a"),
        Some(&env),
    )
    .unwrap();
    let contest = root.root.join("abc351");
    let source = contest.join("src/a.rs");
    let problem = contest.join("cases/a/problem.json");
    fs::write(&source, "fn main() { println!(\"kept\"); }\n").unwrap();
    let problem_before = fs::read(&problem).unwrap();
    let manifest_path = contest.join("Cargo.toml");
    let original = fs::read(&manifest_path).unwrap();
    let lock_path = contest.join("Cargo.lock");
    let original_lock = fs::read(&lock_path).unwrap();

    let first = run_for_contest(&root, "abc351", None).unwrap();
    assert!(
        first.lines()[0].contains("up to date"),
        "{:?}",
        first.lines()
    );
    fs::write(
        &settings,
        "snapshot = 'bundled'\ndependencies = 'none'\nedition = '2021'\n",
    )
    .unwrap();
    let inspection = run_for_contest(&root, "abc351", None).unwrap();
    assert!(
        inspection
            .lines()
            .iter()
            .any(|line| line.contains("edition: 2024 → 2021"))
    );
    let plan = inspection.plan.unwrap();
    assert_eq!(fs::read(&manifest_path).unwrap(), original);
    assert_eq!(fs::read(&lock_path).unwrap(), original_lock);
    assert!(run_for_contest(&root, "abc351", Some("old-plan")).is_err());
    assert_eq!(fs::read(&manifest_path).unwrap(), original);

    run_for_contest(&root, "abc351", Some(&plan)).unwrap();
    let configured = fs::read_to_string(&manifest_path).unwrap();
    assert!(configured.contains("edition = \"2021\""));
    assert!(!configured.contains("[dependencies]"));
    assert!(configured.contains("path = \"src/a.rs\""));
    assert!(!fs::read_to_string(lock_path).unwrap().contains("proconio"));
    assert_eq!(
        fs::read_to_string(source).unwrap(),
        "fn main() { println!(\"kept\"); }\n"
    );
    assert_eq!(fs::read(problem).unwrap(), problem_before);
    let current = run_for_contest(&root, "abc351", None).unwrap();
    assert!(current.plan.is_none());
    assert!(current.lines()[0].contains("up to date"));
}

#[test]
fn inspect_distinguishes_unmanaged_and_manually_edited_contests() {
    use crate::rust_env::update::run_for_contest;

    let (_dir, root) = temp_root();
    let settings = root.atc_dir.join("rust.toml");
    fs::write(&settings, "snapshot = 'bundled'\n").unwrap();
    let env = crate::rust_env::for_join(&root, "abc351", &|_| {}).unwrap();
    super::super::commit::commit_joins(
        &root,
        pending_problem("abc351", "abc351_a", "a"),
        Some(&env),
    )
    .unwrap();
    commit_joins(&root, pending_problem("abc352", "abc352_a", "a")).unwrap();
    let unmanaged = run_for_contest(&root, "abc352", None).unwrap();
    assert!(unmanaged.lines()[0].contains("no atc management record"));
    assert!(unmanaged.plan.is_none());

    let contest = root.root.join("abc351");
    fs::write(&settings, "snapshot = 'bundled'\nedition = '2021'\n").unwrap();
    let inspected = run_for_contest(&root, "abc351", None).unwrap();
    let plan = inspected.plan.unwrap();
    let config = contest.join(".cargo/config.toml");
    let user_config = "[build]\nrustflags = ['--cfg', 'custom']\n";
    fs::write(&config, user_config).unwrap();
    let modified = run_for_contest(&root, "abc351", None).unwrap();
    assert!(modified.lines()[0].contains("differ from the generated environment"));
    assert!(modified.plan.is_none());
    assert!(run_for_contest(&root, "abc351", Some(&plan)).is_err());
    assert_eq!(fs::read_to_string(&config).unwrap(), user_config);

    #[cfg(unix)]
    {
        fs::remove_file(&config).unwrap();
        let other = root.root.join("outside-config");
        fs::write(&other, user_config).unwrap();
        std::os::unix::fs::symlink(&other, &config).unwrap();
        assert!(run_for_contest(&root, "abc351", Some(&plan)).is_err());
        assert_eq!(fs::read_to_string(&other).unwrap(), user_config);
    }
}
