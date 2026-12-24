use super::targets::{BinEntry, bin_entries};
use super::*;

mod adopted_names;
mod contract;

#[test]
fn package_name_sanitizes_contest_ids() {
    assert_eq!(package_name("abc350"), "abc350");
    assert_eq!(package_name("AGC 001"), "agc-001");
    assert_eq!(package_name("2024"), "contest-2024");
    assert_eq!(package_name(""), "contest");
}

#[test]
fn parse_bins_reads_only_bin_tables() {
    let text = "[package]\nname = \"x\"\n\n[dependencies]\nserde = \"1\"\n\n[[bin]]\nname = \"a\"\npath = \"src/a.rs\"\n\n[profile.dev]\nopt-level = 1\n\n[[bin]]\nname = \"custom\"\npath = \"src/custom.rs\"\n";
    let doc = parse_manifest(text).expect("toml");
    assert_eq!(
        bin_entries(&doc).expect("bins"),
        vec![
            BinEntry {
                name: "a".to_owned(),
                path: Some("src/a.rs".to_owned())
            },
            BinEntry {
                name: "custom".to_owned(),
                path: Some("src/custom.rs".to_owned())
            },
        ]
    );
}

#[test]
fn parse_bins_handles_comments_and_quoting() {
    // Inline comments, quoted keys, and `[[ bin ]]` spacing are
    // all real TOML — the old line scanner misread several of
    // these shapes.
    let text = "[[bin]] # trailing comment\nname = \"a\" # the a problem\npath = 'src/a.rs'\n";
    let doc = parse_manifest(text).expect("toml");
    assert_eq!(
        bin_entries(&doc).expect("bins"),
        vec![BinEntry {
            name: "a".to_owned(),
            path: Some("src/a.rs".to_owned())
        }]
    );
    // A `[bin]` *table* (not `[[bin]]`) is not a bin array — cargo
    // would reject the manifest shape, and atc must not silently
    // read bins out of it either: malformed is an error.
    let doc = parse_manifest("[bin]\nname = \"weird\"\n").expect("toml");
    assert!(bin_entries(&doc).is_err());
}

#[test]
fn malformed_bin_targets_fail_closed() {
    // A `[[bin]]` missing `name`, or with a non-string `name`/`path`,
    // is malformed — it must error instead of being silently dropped
    // or misread. A missing `path` alone is *not* malformed: Cargo
    // accepts name-only bins and `bin_targets` resolves the
    // inference against the file tree.
    for text in [
        "[[bin]]\npath = \"src/a.rs\"\n",
        "[[bin]]\nname = 1\npath = \"src/a.rs\"\n",
        "[[bin]]\nname = \"a\"\npath = 1\n",
        "bin = \"src/a.rs\"\n",
    ] {
        let doc = parse_manifest(text).expect("toml");
        assert!(bin_entries(&doc).is_err(), "{text}");
    }
    // Name-only parses with `path: None`; extra cargo keys
    // (`test`, `doc`, …) are fine.
    let doc = parse_manifest("[[bin]]\nname = \"helper\"\n").expect("toml");
    assert_eq!(
        bin_entries(&doc).expect("bins"),
        vec![BinEntry {
            name: "helper".to_owned(),
            path: None
        }]
    );
    let doc = parse_manifest(
        "[[bin]]\nname = \"a\"\npath = \"src/a.rs\"\ntest = false\nrequired-features = [\"x\"]\n",
    )
    .expect("toml");
    assert_eq!(bin_entries(&doc).expect("bins").len(), 1);
}

#[test]
fn invalid_toml_fails_closed() {
    assert!(parse_manifest("[[bin]\nname = ").is_err());
    assert!(parse_manifest("not = [valid").is_err());
}

#[test]
fn ensure_bins_appends_and_is_idempotent() {
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    assert_eq!(ensure_bins(dir.path(), &["a"]).expect("bins"), ["a"]);
    assert_eq!(ensure_bins(dir.path(), &["a"]).expect("bins again"), ["a"]);
    let text = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read");
    assert_eq!(text.matches("[[bin]]").count(), 1);
    assert!(text.contains("[workspace]"));
    assert_eq!(resolve_bin(dir.path(), "a").expect("resolve"), "a");
}

#[test]
fn ensure_bins_batch_writes_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    let names = ensure_bins(dir.path(), &["a", "b", "ex-1"]).expect("bins");
    assert_eq!(names, ["a", "b", "ex-1"]);
    let text = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read");
    assert_eq!(text.matches("[[bin]]").count(), 3);
    assert!(text.contains("path = \"src/ex-1.rs\""));
}

#[test]
fn ensure_bins_preserves_user_content() {
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    let manifest = dir.path().join("Cargo.toml");
    fs::write(
        &manifest,
        "[package]\nname = \"abc350\"\n# user comment\n\n[dependencies]\nanyhow = \"1\"\n",
    )
    .expect("write");
    ensure_bins(dir.path(), &["b"]).expect("bin b");
    let text = fs::read_to_string(&manifest).expect("read");
    assert!(text.contains("# user comment"));
    assert!(text.contains("anyhow = \"1\""));
    assert!(text.contains("name = \"b\""));
    assert!(text.contains("path = \"src/b.rs\""));
}

#[test]
fn resolve_bin_resolves_renamed_target_by_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    let manifest = dir.path().join("Cargo.toml");
    fs::write(
        &manifest,
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"my-a\"\npath = \"./src/a.rs\"\n",
    )
    .expect("write");
    assert_eq!(resolve_bin(dir.path(), "a").expect("resolve"), "my-a");
    // ensure_bins sees the existing path mapping and adds nothing.
    assert_eq!(
        ensure_bins(dir.path(), &["a"]).expect("idempotent"),
        ["my-a"]
    );
    let text = fs::read_to_string(&manifest).expect("read");
    assert_eq!(text.matches("[[bin]]").count(), 1);
}

#[test]
fn ensure_bins_fails_on_name_collision() {
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    let manifest = dir.path().join("Cargo.toml");
    fs::write(
        &manifest,
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"a\"\npath = \"src/other.rs\"\n",
    )
    .expect("write");
    let before = fs::read_to_string(&manifest).expect("read");
    let err = ensure_bins(dir.path(), &["a", "b"]).expect_err("collision");
    assert!(err.to_string().contains("already has [[bin]] `a`"));
    // The collision left the manifest untouched — even `b`, which
    // had no conflict, was not appended.
    assert_eq!(fs::read_to_string(&manifest).expect("read"), before);
    assert!(check_bins(dir.path(), &["a"]).is_err());
}

#[test]
fn check_bins_accepts_missing_manifest() {
    let dir = tempfile::tempdir().expect("tempdir");
    check_bins(dir.path(), &["a"]).expect("no manifest is fine");
}

#[test]
fn resolve_bin_fails_on_duplicate_path_targets() {
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    let manifest = dir.path().join("Cargo.toml");
    fs::write(
        &manifest,
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"one\"\npath = \"src/a.rs\"\n\n[[bin]]\nname = \"two\"\npath = \"./src/a.rs\"\n",
    )
    .expect("write");
    let err = resolve_bin(dir.path(), "a").expect_err("ambiguous");
    assert!(err.to_string().contains("2 [[bin]] targets"));
    let err = ensure_bins(dir.path(), &["a"]).expect_err("ambiguous plan");
    assert!(err.to_string().contains("2 [[bin]] targets"));
}

#[test]
fn resolve_bin_fails_closed_without_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    let err = resolve_bin(dir.path(), "a").expect_err("no target");
    assert!(err.to_string().contains("no [[bin]] target"));
    assert!(err.to_string().contains("atc join"));
}

#[test]
fn adoptable_accepts_empty_skeleton_and_package() {
    let dir = tempfile::tempdir().expect("tempdir");
    let empty = dir.path().join("empty");
    fs::create_dir_all(&empty).expect("mkdir");
    ensure_adoptable(&empty).expect("empty dir");

    // atc skeleton: manifest with [workspace], no problems yet.
    let skeleton = dir.path().join("abc350");
    ensure_package(&skeleton, "abc350").expect("package");
    ensure_adoptable(&skeleton).expect("skeleton");

    // Foreign: unrelated files.
    let foreign = dir.path().join("foreign");
    fs::create_dir_all(foreign.join("src")).expect("mkdir src");
    fs::write(foreign.join("Cargo.toml"), "[package]\nname=\"x\"\n").expect("write");
    fs::write(foreign.join("src/main.rs"), "fn main() {}\n").expect("write");
    assert!(ensure_adoptable(&foreign).is_err());

    // Foreign: manifest without [workspace] (not atc-generated).
    let bare = dir.path().join("bare");
    fs::create_dir_all(&bare).expect("mkdir");
    fs::write(bare.join("Cargo.toml"), "[package]\nname=\"x\"\n").expect("write");
    assert!(ensure_adoptable(&bare).is_err());

    // Foreign: invalid TOML manifest.
    let broken = dir.path().join("broken");
    fs::create_dir_all(&broken).expect("mkdir");
    fs::write(broken.join("Cargo.toml"), "[[[not toml").expect("write");
    assert!(ensure_adoptable(&broken).is_err());
}

#[test]
fn ensure_bins_refuses_reserved_and_autobin_labels() {
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    // `src/main.rs`/`src/lib.rs` are Cargo's own roots: an explicit
    // `[[bin]]` for either label collides and is refused, not renamed.
    for label in ["main", "lib"] {
        let err = ensure_bins(dir.path(), &[label]).expect_err("reserved label");
        assert!(err.to_string().contains("collides"), "{err}");
    }
    // `src/bin/<label>.rs` and `src/bin/<label>/main.rs` are bins
    // cargo autodiscovers — registering `[[bin]]` for the same label
    // would duplicate the target at build time.
    fs::create_dir_all(dir.path().join("src/bin")).expect("mkdir src/bin");
    fs::write(dir.path().join("src/bin/a.rs"), "fn main() {}\n").expect("autobin");
    let err = ensure_bins(dir.path(), &["a"]).expect_err("autobin collision");
    assert!(err.to_string().contains("autodiscovered"), "{err}");
    assert!(check_bins(dir.path(), &["a"]).is_err());
    fs::remove_file(dir.path().join("src/bin/a.rs")).expect("rm autobin");
    fs::create_dir_all(dir.path().join("src/bin/a")).expect("mkdir src/bin/a");
    fs::write(dir.path().join("src/bin/a/main.rs"), "fn main() {}\n").expect("autobin dir");
    assert!(check_bins(dir.path(), &["a"]).is_err());
}

#[test]
fn check_bins_validates_labels_even_without_manifest() {
    let dir = tempfile::tempdir().expect("tempdir");
    // No Cargo.toml at all: reserved labels and autodiscovery
    // collisions must still fail in Phase 1 — they used to be
    // skipped for fresh packages and only surfaced in Phase 2.
    for label in ["main", "lib"] {
        assert!(check_bins(dir.path(), &[label]).is_err(), "{label}");
    }
    fs::create_dir_all(dir.path().join("src/bin")).expect("mkdir src/bin");
    fs::write(dir.path().join("src/bin/a.rs"), "fn main() {}\n").expect("autobin");
    assert!(check_bins(dir.path(), &["a"]).is_err());
    fs::remove_file(dir.path().join("src/bin/a.rs")).expect("rm");
    assert!(check_bins(dir.path(), &["a"]).is_ok());
}

#[test]
fn plan_rejects_case_variant_name_and_path_collisions() {
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    let manifest = dir.path().join("Cargo.toml");
    // A bin *name* differing only by case collides in artifact
    // output on case-insensitive filesystems.
    fs::write(
        &manifest,
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"A\"\npath = \"src/other.rs\"\n",
    )
    .expect("write");
    let before = fs::read_to_string(&manifest).expect("read");
    let err = ensure_bins(dir.path(), &["a"]).expect_err("case-variant name");
    assert!(err.to_string().contains("already has [[bin]]"), "{err}");
    assert_eq!(fs::read_to_string(&manifest).expect("read"), before);

    // A bin *path* differing only by case is ambiguous on
    // case-insensitive volumes — fail closed, never guess.
    fs::write(
        &manifest,
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"other\"\npath = \"src/A.rs\"\n",
    )
    .expect("write");
    let err = ensure_bins(dir.path(), &["a"]).expect_err("case-variant path");
    assert!(err.to_string().contains("only by case"), "{err}");
}

#[test]
fn check_bins_rejects_unwritable_manifest() {
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    let manifest = dir.path().join("Cargo.toml");
    let mut perms = fs::metadata(&manifest).expect("meta").permissions();
    perms.set_readonly(true);
    fs::set_permissions(&manifest, perms).expect("chmod");
    assert!(check_bins(dir.path(), &["a"]).is_err());
    let mut perms = fs::metadata(&manifest).expect("meta").permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    fs::set_permissions(&manifest, perms).expect("chmod back");
}

#[test]
fn adoptable_rejects_unverified_src_and_cases_trees() {
    let dir = tempfile::tempdir().expect("tempdir");
    // `src/<label>.rs` without a recognized `cases/<label>/`
    // problem.json is an unverified counterpart — refused.
    let lonely = dir.path().join("lonely");
    fs::create_dir_all(lonely.join("src")).expect("mkdir src");
    fs::write(lonely.join("src/a.rs"), "fn main() {}\n").expect("src");
    assert!(ensure_adoptable(&lonely).is_err());

    // Same source paired with an *empty* (unrecognized) case dir.
    let unpaired = dir.path().join("unpaired");
    fs::create_dir_all(unpaired.join("src")).expect("mkdir src");
    fs::create_dir_all(unpaired.join("cases/a")).expect("mkdir cases/a");
    fs::write(unpaired.join("src/a.rs"), "fn main() {}\n").expect("src");
    assert!(ensure_adoptable(&unpaired).is_err());

    // Non-empty `cases/<label>/` without valid problem.json.
    let foreign_cases = dir.path().join("foreign-cases");
    fs::create_dir_all(foreign_cases.join("cases/a")).expect("mkdir");
    fs::write(foreign_cases.join("cases/a/x.in"), "1\n").expect("case");
    assert!(ensure_adoptable(&foreign_cases).is_err());

    // A real workspace manifest ([workspace] with members) is a
    // foreign project even with an atc-looking skeleton around it.
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(workspace.join("member")).expect("mkdir member");
    fs::write(
        workspace.join("Cargo.toml"),
        "[workspace]\nmembers = [\"member\"]\n",
    )
    .expect("manifest");
    assert!(ensure_adoptable(&workspace).is_err());

    // A virtual manifest ([workspace] only, no [package]) cannot
    // host `[[bin]]` targets — refused.
    let virtual_ws = dir.path().join("virtual");
    fs::create_dir_all(&virtual_ws).expect("mkdir");
    fs::write(virtual_ws.join("Cargo.toml"), "[workspace]\n").expect("manifest");
    assert!(ensure_adoptable(&virtual_ws).is_err());
}

#[test]
fn adoptable_accepts_verified_manual_migration() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pkg = dir.path().join("abc350");
    fs::create_dir_all(pkg.join("src")).expect("mkdir src");
    fs::create_dir_all(pkg.join("cases/a")).expect("mkdir cases/a");
    fs::write(pkg.join("src/a.rs"), "fn main() {}\n").expect("src");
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
    // No Cargo.toml: this exercises the deep skeleton scan (a
    // manifest plus a problem would shortcut via
    // `is_contest_package`). The verified `src/a.rs` ↔
    // `cases/a/problem.json` pair is the only content allowed.
    ensure_adoptable(&pkg).expect("verified migration is adoptable");
}

/// Writes a manifest with a single `[[bin]]` and returns the dir.
fn manifest_with_bin(path_spelling: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/a.rs"), "fn main() {}\n").expect("src");
    fs::write(
        dir.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"my-a\"\npath = '{path_spelling}'\n"
        ),
    )
    .expect("manifest");
    dir
}

#[test]
fn bin_path_spellings_that_mean_src_a_rs_are_accepted() {
    // Every spelling Cargo resolves to `src/a.rs` under OS path
    // semantics must adopt the same target — and the adopted file is
    // provably `dir/src/a.rs`, the path `verify_files` checks.
    for spelling in ["src/a.rs", "./src/a.rs", "src//a.rs", "src/./a.rs"] {
        let dir = manifest_with_bin(spelling);
        assert_eq!(
            resolve_bin(dir.path(), "a").expect("resolve"),
            "my-a",
            "spelling {spelling:?} must resolve"
        );
        assert!(dir.path().join("src/a.rs").is_file());
    }
}

#[test]
fn bin_paths_naming_other_files_are_never_adopted() {
    // Absolute, parent-referencing, whitespace-suffixed, or nested
    // spellings are different files — `resolve_bin` must not return
    // a target Cargo would build from somewhere else.
    for spelling in [
        "/src/a.rs",
        "../src/a.rs",
        "src/../src/a.rs",
        "src/a.rs ",
        " sub/src/a.rs",
        "sub/src/a.rs",
        "src/sub/../a.rs",
    ] {
        let dir = manifest_with_bin(spelling);
        let err = resolve_bin(dir.path(), "a")
            .expect_err(&format!("spelling {spelling:?} must not resolve"));
        assert!(err.to_string().contains("no [[bin]] target"), "{err}");
    }
}

#[cfg(unix)]
#[test]
fn unix_backslash_bin_path_is_a_different_file() {
    // On Unix `\` is a literal filename character, not a separator:
    // `src\a.rs` names a file in the package root, not `src/a.rs`.
    let dir = manifest_with_bin("src\\a.rs");
    assert!(resolve_bin(dir.path(), "a").is_err());
}

#[cfg(windows)]
#[test]
fn windows_backslash_bin_path_is_the_same_file() {
    // On Windows `\` is a separator — Cargo builds `src/a.rs` — so
    // the same spelling must resolve, matching OS semantics exactly.
    let dir = manifest_with_bin("src\\a.rs");
    assert_eq!(resolve_bin(dir.path(), "a").expect("resolve"), "my-a");
}

#[test]
fn adopted_path_does_not_hide_a_name_collision() {
    // `x` already maps `src/a.rs` while `a` names a *different*
    // target: the adopt branch must still surface the name clash
    // instead of returning early with `x`.
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/a.rs"), "fn main() {}\n").expect("src");
    fs::write(dir.path().join("src/other.rs"), "fn main() {}\n").expect("other");
    let manifest = dir.path().join("Cargo.toml");
    fs::write(
        &manifest,
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"a\"\npath = \"src/other.rs\"\n\n[[bin]]\nname = \"x\"\npath = \"src/a.rs\"\n",
    )
    .expect("manifest");
    let before = fs::read_to_string(&manifest).expect("read");
    let src_before = fs::read(dir.path().join("src/a.rs")).expect("src bytes");

    for err in [
        check_bins(dir.path(), &["a"]).expect_err("name collision must fail closed"),
        ensure_bins(dir.path(), &["a"]).expect_err("name collision must fail closed"),
    ] {
        assert!(err.to_string().contains("already has [[bin]]"), "{err}");
    }

    // Path resolution itself is unaffected — the contract is
    // single: exactly one target maps `src/a.rs`.
    assert_eq!(resolve_bin(dir.path(), "a").expect("resolve"), "x");
    // Neither the manifest nor the sources were touched.
    assert_eq!(fs::read_to_string(&manifest).expect("read"), before);
    assert_eq!(
        fs::read(dir.path().join("src/a.rs")).expect("src"),
        src_before
    );
}
