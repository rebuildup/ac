use super::*;

fn write_problem(dir: &Path, contest: &str, task: &str) {
    fs::create_dir_all(dir).expect("mkdir problem");
    let info = ProblemInfo {
        contest: contest.to_owned(),
        task: task.to_owned(),
        url: format!("https://atcoder.jp/contests/{contest}/tasks/{task}"),
        time_limit: Some("2000 ms".to_owned()),
        memory_limit: Some("1024 MB".to_owned()),
        score: Some(100),
        samples: 2,
    };
    fs::write(
        dir.join("problem.json"),
        serde_json::to_string_pretty(&info).expect("json"),
    )
    .expect("write problem.json");
}

fn contest_package(root: &Path, name: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("mkdir contest");
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("write manifest");
    write_problem(&dir.join("cases/a"), name, &format!("{name}_a"));
}

#[test]
fn case_inputs_order_embedded_numbers_numerically() {
    let dir = Path::new("/p/a/cases");
    let mut inputs = [
        dir.join("sample_10.in"),
        dir.join("sample_2.in"),
        dir.join("extra.in"),
        dir.join("sample_1.in"),
    ];
    inputs.sort_by(|a, b| compare_case_inputs(a, b));
    let names: Vec<_> = inputs
        .iter()
        .map(|p| p.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        names,
        ["extra.in", "sample_1.in", "sample_2.in", "sample_10.in"]
    );
}

#[test]
fn case_inputs_tiebreak_is_deterministic() {
    let dir = Path::new("/p/a/cases");
    let mut inputs = [dir.join("sample_1.in"), dir.join("sample_01.in")];
    inputs.sort_by(|a, b| compare_case_inputs(a, b));
    let names: Vec<_> = inputs
        .iter()
        .map(|p| p.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["sample_01.in", "sample_1.in"]);
}

#[test]
fn normalize_label_folds_and_trims() {
    assert_eq!(normalize_label("A").expect("A"), "a");
    assert_eq!(normalize_label("Ex 1").expect("ex1"), "ex-1");
    assert_eq!(normalize_label("--A--").expect("a"), "a");
    assert_eq!(normalize_label("問題A").expect("pa"), "a");
    assert!(normalize_label("   ").is_err());
    assert!(normalize_label(&"x".repeat(40)).is_err());
}

#[test]
fn init_creates_only_atc_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("collection");
    let outcome = init_project(&target).expect("init");
    assert!(outcome.created);
    assert!(target.join(".atc/.gitignore").is_file());
    assert!(target.join(".atc/rust.toml").is_file());
    assert_eq!(
        fs::read(target.join(".atc/template.rs")).expect("default template"),
        template::DEFAULT.as_bytes()
    );
    assert!(!target.join("Cargo.toml").exists());
    assert!(!target.join("src").exists());
    // Idempotent.
    assert!(!init_project(&target).expect("re-init").created);
}

#[test]
fn init_backfills_missing_template_and_preserves_preexisting_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let atc_dir = dir.path().join(".atc");
    fs::create_dir(&atc_dir).expect("preexisting state dir");
    let path = atc_dir.join("template.rs");
    let custom = "fn main() { /* 日本語 */ }\r\n";
    let rust_settings = "snapshot = 'bundled'\n";
    fs::write(&path, custom).expect("preexisting template");
    fs::write(atc_dir.join("rust.toml"), rust_settings).expect("preexisting Rust settings");
    let outcome = init_project(dir.path()).expect("init");
    assert!(!outcome.created);
    assert_eq!(fs::read(&path).expect("custom template"), custom.as_bytes());
    assert_eq!(
        fs::read_to_string(atc_dir.join("rust.toml")).unwrap(),
        rust_settings
    );
    assert!(
        !fs::read_to_string(atc_dir.join(".gitignore"))
            .expect("ignore file")
            .contains("template.rs")
    );

    fs::remove_file(&path).expect("simulate older workspace");
    assert!(!init_project(dir.path()).expect("re-init").created);
    assert_eq!(
        fs::read(path).expect("default template"),
        template::DEFAULT.as_bytes()
    );
}

#[test]
fn init_rejects_inside_existing_workspace() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("collection");
    init_project(&root).expect("init");
    let nested = root.join("abc350");
    let err = init_project(&nested).expect_err("must reject");
    assert!(err.to_string().contains("existing atc workspace"));
}

#[test]
fn contest_package_requires_manifest_and_problem() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    // Cargo.toml alone is not a contest package.
    let bare = root.join("bare");
    fs::create_dir_all(&bare).expect("mkdir");
    fs::write(bare.join("Cargo.toml"), "[package]\nname=\"x\"\n").expect("write");
    assert!(!is_contest_package(&bare));
    // Manifest + problem dir qualifies.
    contest_package(root, "abc350");
    assert!(is_contest_package(&root.join("abc350")));
}

#[test]
fn list_problems_skips_malformed_entries() {
    let dir = tempfile::tempdir().expect("tempdir");
    contest_package(dir.path(), "abc350");
    let bad = dir.path().join("abc350/cases/bad");
    fs::create_dir_all(&bad).expect("mkdir bad");
    fs::write(bad.join("problem.json"), "{oops").expect("write bad");
    let problems = list_problems(&dir.path().join("abc350")).expect("list problems");
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].label, "a");
    assert_eq!(problems[0].task(), "abc350_a");
    assert_eq!(problems[0].display(), "abc350/a");
}

#[test]
fn list_contests_finds_packages_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    contest_package(dir.path(), "abc350");
    contest_package(dir.path(), "abc351");
    fs::create_dir_all(dir.path().join("notes")).expect("mkdir notes");
    let names: Vec<String> = list_contests(&crate::state::WorkspaceRoot {
        root: dir.path().to_path_buf(),
        atc_dir: dir.path().join(".atc"),
    })
    .into_iter()
    .map(|c| c.name)
    .collect();
    assert_eq!(names, ["abc350", "abc351"]);
}

#[test]
fn safe_component_rejects_traversal_and_separators() {
    for ok in ["a", "abc350_a", "ex-1", "A_B-9"] {
        assert!(is_safe_component(ok), "{ok} must be safe");
    }
    for bad in [
        "",
        "..",
        "a/b",
        "a\\b",
        "a b",
        ".",
        "a.b",
        "問題",
        &"x".repeat(200),
    ] {
        assert!(!is_safe_component(bad), "{bad} must be rejected");
    }
}

#[test]
fn problem_info_validate_pins_official_identity() {
    let good = ProblemInfo {
        contest: "abc351".to_owned(),
        task: "abc351_a".to_owned(),
        url: canonical_problem_url("abc351", "abc351_a"),
        time_limit: None,
        memory_limit: None,
        score: None,
        samples: 0,
    };
    good.validate().expect("canonical identity");

    for (contest, task) in [
        ("../evil", "abc351_a"),
        ("abc351", "a/b"),
        ("", "abc351_a"),
        ("abc 351", "abc351_a"),
    ] {
        let info = ProblemInfo {
            contest: contest.to_owned(),
            task: task.to_owned(),
            url: canonical_problem_url(contest, task),
            ..good.clone()
        };
        assert!(info.validate().is_err(), "{contest}/{task} must fail");
    }
    // A url that does not match the canonical derivation is rejected
    // even when contest/task are safe — results files and submit
    // locks key off this identity.
    let mut spoofed = good.clone();
    spoofed.url = "https://atcoder.jp/contests/abc999/tasks/abc999_a".to_owned();
    assert!(spoofed.validate().is_err());
    spoofed.url = String::new();
    assert!(spoofed.validate().is_err());
}

#[test]
fn read_problem_rejects_invalid_metadata_and_unsafe_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Unsafe directory name: valid metadata, unsafe label.
    let weird = dir.path().join("cases/a b");
    write_problem(&weird, "abc351", "abc351_a");
    assert!(read_problem(&weird).is_err());

    // Safe name but metadata that fails validation.
    let bad = dir.path().join("cases/a");
    fs::create_dir_all(&bad).expect("mkdir");
    let info = ProblemInfo {
        contest: "abc351".to_owned(),
        task: "abc351_a".to_owned(),
        url: "https://evil.example/x".to_owned(),
        time_limit: None,
        memory_limit: None,
        score: None,
        samples: 0,
    };
    fs::write(
        bad.join("problem.json"),
        serde_json::to_string(&info).expect("json"),
    )
    .expect("write");
    assert!(read_problem(&bad).is_err());
}

#[test]
fn list_problems_rejects_mixed_contest_package() {
    let dir = tempfile::tempdir().expect("tempdir");
    contest_package(dir.path(), "abc350");
    let contest_dir = dir.path().join("abc350");
    // A foreign problem claiming another contest makes the package
    // identity ambiguous: refuse the whole listing instead of
    // guessing which contest the package "really" is.
    write_problem(&contest_dir.join("cases/b"), "abc999", "abc999_b");
    let error = list_problems(&contest_dir).expect_err("mixed package must fail");
    assert!(error.to_string().contains("multiple contests"), "{error}");
}

#[test]
fn list_problems_rejects_duplicate_task_claims() {
    let dir = tempfile::tempdir().expect("tempdir");
    contest_package(dir.path(), "abc350");
    let contest_dir = dir.path().join("abc350");
    // Two directories claiming the same official task is a collision;
    // atc never picks one by guess.
    write_problem(&contest_dir.join("cases/b"), "abc350", "abc350_a");
    let error = list_problems(&contest_dir).expect_err("duplicate claim must fail");
    assert!(error.to_string().contains("both claiming"), "{error}");
}

#[cfg(unix)]
#[test]
fn symlinked_entries_are_never_workspace_content() {
    let dir = tempfile::tempdir().expect("tempdir");
    contest_package(dir.path(), "abc350");
    let outside = dir.path().join("outside");
    write_problem(&outside, "abc999", "abc999_a");
    let link = dir.path().join("abc350").join("cases").join("link");
    std::os::unix::fs::symlink(&outside, &link).expect("symlink");
    assert!(!is_problem_dir(&link));
    assert_eq!(
        list_problems(&dir.path().join("abc350"))
            .expect("list problems")
            .len(),
        1
    );
}

#[test]
fn list_problems_refuses_previous_layout_package() {
    let dir = tempfile::tempdir().expect("tempdir");
    contest_package(dir.path(), "abc350");
    let contest_dir = dir.path().join("abc350");
    // A top-level `<label>/` problem directory is the replaced
    // v2.0.0 layout: detected (so the package stays visible) but
    // refused with migration guidance — never silently skipped or
    // mixed with `cases/<label>/`.
    write_problem(&contest_dir.join("old"), "abc350", "abc350_old");
    fs::create_dir_all(contest_dir.join("old/cases")).expect("mkdir old/cases");
    fs::write(contest_dir.join("old/main.rs"), "fn main() {}\n").expect("main.rs");
    let error = list_problems(&contest_dir).expect_err("previous layout must fail");
    assert!(
        error.to_string().contains("replaced v2.0.0 layout"),
        "{error}"
    );
}

#[test]
fn list_all_problems_refuses_cross_package_identity_collision() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Two contest packages claiming the same official (contest, task)
    // — e.g. a copied package — is ambiguous; atc refuses rather than
    // deduplicating by directory order.
    for name in ["pkg-a", "pkg-b"] {
        let pkg = dir.path().join(name);
        fs::create_dir_all(&pkg).expect("mkdir package");
        fs::write(
            pkg.join("Cargo.toml"),
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .expect("write manifest");
        write_problem(&pkg.join("cases/a"), "abc351", "abc351_a");
    }
    let atc_dir = dir.path().join(".atc");
    fs::create_dir_all(&atc_dir).expect("mkdir .atc");
    let root = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        atc_dir,
    };
    let error = list_all_problems(&root).expect_err("identity collision must fail");
    assert!(error.to_string().contains("both claim"), "{error}");
}

fn fixture_problem(root: &Path, label: &str) -> ProblemRef {
    read_problem(&root.join("abc350/cases").join(label)).expect("read problem")
}

#[test]
fn verify_files_accepts_a_clean_problem() {
    let dir = tempfile::tempdir().expect("tempdir");
    contest_package(dir.path(), "abc350");
    let problem = fixture_problem(dir.path(), "a");
    problem.verify_files().expect("clean problem");
}

#[cfg(unix)]
#[test]
fn verify_files_rejects_every_linked_entry() {
    let dir = tempfile::tempdir().expect("tempdir");
    contest_package(dir.path(), "abc350");
    let package = dir.path().join("abc350");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&outside).expect("mkdir outside");
    fs::write(outside.join("sentinel.rs"), "fn main() {}\n").expect("sentinel");

    // Linked solution source.
    fs::create_dir_all(package.join("src")).expect("mkdir src");
    std::os::unix::fs::symlink(outside.join("sentinel.rs"), package.join("src/a.rs"))
        .expect("symlink src");
    let problem = fixture_problem(dir.path(), "a");
    let err = problem.verify_files().expect_err("linked source");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
    fs::remove_file(package.join("src/a.rs")).expect("rm link");

    // Linked case input inside the problem dir.
    std::os::unix::fs::symlink(
        outside.join("sentinel.rs"),
        package.join("cases/a/sample_1.in"),
    )
    .expect("symlink case");
    let err = problem.verify_files().expect_err("linked case file");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
    fs::remove_file(package.join("cases/a/sample_1.in")).expect("rm link");

    // Linked manifest.
    let manifest = package.join("Cargo.toml");
    let real = dir.path().join("real-manifest.toml");
    fs::rename(&manifest, &real).expect("move manifest");
    std::os::unix::fs::symlink(&real, &manifest).expect("symlink manifest");
    let err = problem.verify_files().expect_err("linked manifest");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
}

#[cfg(unix)]
#[test]
fn read_problem_rejects_linked_metadata() {
    let dir = tempfile::tempdir().expect("tempdir");
    contest_package(dir.path(), "abc350");
    let package = dir.path().join("abc350");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&outside).expect("mkdir outside");
    write_problem(&outside, "abc999", "abc999_a");
    let case_dir = package.join("cases/b");
    fs::create_dir_all(&case_dir).expect("mkdir b");
    std::os::unix::fs::symlink(outside.join("problem.json"), case_dir.join("problem.json"))
        .expect("symlink json");
    let err = read_problem(&case_dir).expect_err("linked metadata");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
}
