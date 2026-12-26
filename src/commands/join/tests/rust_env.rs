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
    join("abc351", "a");
    let contest = root.root.join("abc351");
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
