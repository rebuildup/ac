//! Fail-closed manifest contract tests (#801): adoptability
//! requires the atc manifest shape even for recognized contest
//! packages, and name-only `[[bin]]` targets resolve through
//! Cargo's own path inference — valid helpers are preserved,
//! uninferable or ambiguous ones fail closed.

use super::*;

#[test]
fn adoptable_rejects_virtual_manifest_contest_package() {
    // `[workspace]`-only virtual manifest + a valid `problem.json`
    // satisfies `is_contest_package`, but it cannot host the `[[bin]]`
    // targets atc registers — Cargo rejects bins in a virtual
    // manifest. The atc manifest shape is still required.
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

    // The same package with the atc manifest shape is adoptable.
    fs::write(
        pkg.join("Cargo.toml"),
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("package manifest");
    ensure_adoptable(&pkg).expect("atc-shaped contest package is adoptable");
}

/// A package holding problem `a` (explicit `path`) plus a name-only
/// `[[bin]]` helper whose source lives at `helper_src`.
fn package_with_name_only_helper(helper_src: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/a.rs"), "fn main() {}\n").expect("src/a.rs");
    let helper = dir.path().join(helper_src);
    fs::create_dir_all(helper.parent().expect("parent")).expect("mkdir helper");
    fs::write(&helper, "fn main() {}\n").expect("helper source");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"a\"\npath = \"src/a.rs\"\n\n[[bin]]\nname = \"helper\"\n",
    )
    .expect("manifest");
    dir
}

#[test]
fn name_only_bins_resolve_through_cargo_inference() {
    // Every inference form Cargo accepts must leave the helper
    // untouched: `check_bins`/`ensure_bins`/`resolve_bin` all see
    // the explicit problem target and never rewrite the name-only
    // entry.
    for helper_src in ["src/bin/helper.rs", "src/bin/helper/main.rs"] {
        let dir = package_with_name_only_helper(helper_src);
        let manifest = dir.path().join("Cargo.toml");
        let before = fs::read_to_string(&manifest).expect("read");

        check_bins(dir.path(), &["a"]).expect("check_bins");
        assert_eq!(ensure_bins(dir.path(), &["a"]).expect("ensure_bins"), ["a"]);
        assert_eq!(resolve_bin(dir.path(), "a").expect("resolve"), "a");

        // The name-only entry is preserved byte-for-byte — atc adds
        // no `path` and does not mistake `src/bin/helper.rs` for a
        // problem source.
        let after = fs::read_to_string(&manifest).expect("read");
        assert_eq!(after, before, "helper_src {helper_src}");
        assert!(after.contains("name = \"helper\"\n"));
    }
}

#[test]
fn name_only_bin_matching_package_name_uses_src_main_rs() {
    // `[[bin]] name = "<package>"` without `path` infers
    // `src/main.rs` — the third Cargo inference form.
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/a.rs"), "fn main() {}\n").expect("src/a.rs");
    fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").expect("src/main.rs");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"a\"\npath = \"src/a.rs\"\n\n[[bin]]\nname = \"abc350\"\n",
    )
    .expect("manifest");
    check_bins(dir.path(), &["a"]).expect("check_bins");
    assert_eq!(ensure_bins(dir.path(), &["a"]).expect("ensure_bins"), ["a"]);
    assert_eq!(resolve_bin(dir.path(), "a").expect("resolve"), "a");
}

#[test]
fn uninferable_name_only_bin_fails_closed() {
    // No `src/bin/<name>.rs`, no `src/bin/<name>/main.rs`, and the
    // name does not match the package — Cargo itself cannot build
    // this manifest, and atc refuses rather than guessing.
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/a.rs"), "fn main() {}\n").expect("src/a.rs");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"a\"\npath = \"src/a.rs\"\n\n[[bin]]\nname = \"ghost\"\n",
    )
    .expect("manifest");
    for err in [
        check_bins(dir.path(), &["a"]).expect_err("check_bins must fail closed"),
        ensure_bins(dir.path(), &["a"]).expect_err("ensure_bins must fail closed"),
        resolve_bin(dir.path(), "a").expect_err("resolve_bin must fail closed"),
    ] {
        assert!(err.to_string().contains("cannot infer"), "{err}");
    }
}

#[test]
fn ambiguous_name_only_bin_fails_closed() {
    // Two inference candidates exist — Cargo reports "cannot infer
    // path" and so does atc.
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    fs::create_dir_all(dir.path().join("src/bin/helper")).expect("mkdir");
    fs::write(dir.path().join("src/bin/helper.rs"), "fn main() {}\n").expect("flat");
    fs::write(dir.path().join("src/bin/helper/main.rs"), "fn main() {}\n").expect("dir form");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"helper\"\n",
    )
    .expect("manifest");
    let err = check_bins(dir.path(), &["a"]).expect_err("ambiguous must fail closed");
    assert!(err.to_string().contains("unambiguously"), "{err}");
}

#[test]
fn name_only_bin_with_dotted_name_uses_cargo_inference() {
    // Cargo accepts target names the *label* rules reject —
    // `helper.dot` + `src/bin/helper.dot.rs` is a valid inferred
    // bin. The inferable-name guard must stay looser than
    // `check_bin_name` or valid user targets break every command.
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    fs::create_dir_all(dir.path().join("src/bin")).expect("mkdir src/bin");
    fs::write(dir.path().join("src/a.rs"), "fn main() {}\n").expect("src/a.rs");
    fs::write(dir.path().join("src/bin/helper.dot.rs"), "fn main() {}\n").expect("helper.dot.rs");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"a\"\npath = \"src/a.rs\"\n\n[[bin]]\nname = \"helper.dot\"\n",
    )
    .expect("manifest");
    check_bins(dir.path(), &["a"]).expect("check_bins");
    assert_eq!(ensure_bins(dir.path(), &["a"]).expect("ensure_bins"), ["a"]);
    assert_eq!(resolve_bin(dir.path(), "a").expect("resolve"), "a");
}

#[test]
fn name_only_bin_with_unsafe_name_fails_closed() {
    // `/`, `\\`, `.`, `..`, or an empty name could escape `src/bin/`
    // or alias another slot — Cargo rejects these, and so does atc,
    // on every entry point.
    for name in ["../a", "a/b", "a\\b", ".", ".."] {
        let dir = tempfile::tempdir().expect("tempdir");
        ensure_package(dir.path(), "abc350").expect("package");
        fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
        fs::write(dir.path().join("src/a.rs"), "fn main() {}\n").expect("src/a.rs");
        // Put a candidate where a naive join would find it, so the
        // guard — not mere absence — is what fails closed.
        if name == "../a" {
            fs::create_dir_all(dir.path().join("src/bin")).expect("mkdir src/bin");
        }
        fs::write(
            dir.path().join("Cargo.toml"),
            format!(
                "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"a\"\npath = \"src/a.rs\"\n\n[[bin]]\nname = '{}'\n",
                name.replace('\\', "\\\\")
            ),
        )
        .expect("manifest");
        for err in [
            check_bins(dir.path(), &["a"]).expect_err("check_bins must fail closed"),
            ensure_bins(dir.path(), &["a"]).expect_err("ensure_bins must fail closed"),
            resolve_bin(dir.path(), "a").expect_err("resolve_bin must fail closed"),
        ] {
            assert!(
                err.to_string().contains("cannot name an inferred"),
                "name {name:?}: {err}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn linked_src_bin_name_dir_is_not_an_inference_candidate() {
    // `src/bin/<name>` as a symlink to a real directory is not a
    // Cargo inference candidate — Cargo reports "can't find" —
    // so atc must not accept it either.
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    fs::create_dir_all(dir.path().join("src/bin")).expect("mkdir src/bin");
    fs::create_dir_all(dir.path().join("realhelper")).expect("mkdir realhelper");
    fs::write(dir.path().join("realhelper/main.rs"), "fn main() {}\n").expect("main.rs");
    std::os::unix::fs::symlink(
        dir.path().join("realhelper"),
        dir.path().join("src/bin/helper"),
    )
    .expect("symlink");
    fs::write(dir.path().join("src/a.rs"), "fn main() {}\n").expect("src/a.rs");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"a\"\npath = \"src/a.rs\"\n\n[[bin]]\nname = \"helper\"\n",
    )
    .expect("manifest");
    let err = check_bins(dir.path(), &["a"]).expect_err("linked dir must fail closed");
    assert!(err.to_string().contains("cannot infer"), "{err}");
}

#[test]
fn name_only_bin_colliding_with_problem_label_fails_closed() {
    // A name-only `[[bin]]` named `a` whose inference lands on
    // `src/main.rs` (package named `a`) is a *different* target
    // than problem `a`'s `src/a.rs` — the name collision must fail
    // closed, never adopt the wrong source.
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "a").expect("package");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/a.rs"), "fn main() {}\n").expect("src/a.rs");
    fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").expect("src/main.rs");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"a\"\n",
    )
    .expect("manifest");
    for err in [
        check_bins(dir.path(), &["a"]).expect_err("check_bins must fail closed"),
        ensure_bins(dir.path(), &["a"]).expect_err("ensure_bins must fail closed"),
    ] {
        assert!(err.to_string().contains("already has [[bin]]"), "{err}");
    }
    // `resolve_bin` still finds no target mapping `src/a.rs` — the
    // name-only entry resolves to `src/main.rs`, a different file.
    let err = resolve_bin(dir.path(), "a").expect_err("no target for src/a.rs");
    assert!(err.to_string().contains("no [[bin]] target"), "{err}");
}
