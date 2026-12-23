//! Fail-closed manifest contract tests (#801): adoptability
//! requires the ac manifest shape even for recognized contest
//! packages, and every `[[bin]]` needs an explicit `path`.

use super::*;

#[test]
fn adoptable_rejects_virtual_manifest_contest_package() {
    // `[workspace]`-only virtual manifest + a valid `problem.json`
    // satisfies `is_contest_package`, but it cannot host the `[[bin]]`
    // targets ac registers — Cargo rejects bins in a virtual
    // manifest. The ac manifest shape is still required.
    let dir = tempfile::tempdir().expect("tempdir");
    let pkg = dir.path().join("abc350");
    fs::create_dir_all(pkg.join("cases/a")).expect("mkdir cases/a");
    fs::write(pkg.join("Cargo.toml"), "[workspace]\n").expect("virtual manifest");
    let info = crate::workspace::ProblemInfo {
        contest: "abc350".to_owned(),
        task: "abc350_a".to_owned(),
        url: "https://atcoder.jp/contests/abc350/tasks/abc350_a".to_owned(),
        time_limit: None,
        memory_limit: None,
        score: None,
        samples: 0,
    };
    fs::write(
        pkg.join("cases/a/problem.json"),
        serde_json::to_string(&info).expect("json"),
    )
    .expect("problem.json");
    assert!(crate::workspace::is_contest_package(&pkg));
    assert!(ensure_adoptable(&pkg).is_err());

    // The same package with the ac manifest shape is adoptable.
    fs::write(
        pkg.join("Cargo.toml"),
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("package manifest");
    ensure_adoptable(&pkg).expect("ac-shaped contest package is adoptable");
}

#[test]
fn name_only_bin_target_fails_closed() {
    // Cargo accepts `[[bin]]` without `path` and infers the source
    // (`src/bin/<name>.rs`, `src/main.rs`); ac does not reproduce
    // that inference, so the contract is explicit `path` on every
    // bin — fail closed on every entry point.
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/a.rs"), "fn main() {}\n").expect("src");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"a\"\n",
    )
    .expect("manifest");
    for err in [
        check_bins(dir.path(), &["a"]).expect_err("check_bins must fail closed"),
        ensure_bins(dir.path(), &["a"]).expect_err("ensure_bins must fail closed"),
        resolve_bin(dir.path(), "a").expect_err("resolve_bin must fail closed"),
    ] {
        assert!(err.to_string().contains("explicit `path`"), "{err}");
    }
}
