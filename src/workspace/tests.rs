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
    write_problem(&dir.join("a"), name, &format!("{name}_a"));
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
fn init_creates_only_ac_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("collection");
    let outcome = init_project(&target).expect("init");
    assert!(outcome.created);
    assert!(target.join(".ac/.gitignore").is_file());
    assert!(!target.join("Cargo.toml").exists());
    assert!(!target.join("src").exists());
    // Idempotent.
    assert!(!init_project(&target).expect("re-init").created);
}

#[test]
fn init_rejects_inside_existing_workspace() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("collection");
    init_project(&root).expect("init");
    let nested = root.join("abc350");
    let err = init_project(&nested).expect_err("must reject");
    assert!(err.to_string().contains("existing ac workspace"));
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
    let bad = dir.path().join("abc350/bad");
    fs::create_dir_all(&bad).expect("mkdir bad");
    fs::write(bad.join("problem.json"), "{oops").expect("write bad");
    let problems = list_problems(&dir.path().join("abc350"));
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
        ac_dir: dir.path().join(".ac"),
    })
    .into_iter()
    .map(|c| c.name)
    .collect();
    assert_eq!(names, ["abc350", "abc351"]);
}
