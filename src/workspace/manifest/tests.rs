use super::*;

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
        bin_entries(&doc),
        vec![
            BinEntry {
                name: "a".to_owned(),
                path: "src/a.rs".to_owned()
            },
            BinEntry {
                name: "custom".to_owned(),
                path: "src/custom.rs".to_owned()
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
        bin_entries(&doc),
        vec![BinEntry {
            name: "a".to_owned(),
            path: "src/a.rs".to_owned()
        }]
    );
    // A `[bin]` *table* (not `[[bin]]`) is not a bin array — cargo
    // would reject the manifest shape, but ac must not read bins
    // out of it either.
    let doc = parse_manifest("[bin]\nname = \"weird\"\n").expect("toml");
    assert_eq!(bin_entries(&doc), Vec::new());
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
    assert!(err.to_string().contains("ac join"));
}

#[test]
fn adoptable_accepts_empty_skeleton_and_package() {
    let dir = tempfile::tempdir().expect("tempdir");
    let empty = dir.path().join("empty");
    fs::create_dir_all(&empty).expect("mkdir");
    ensure_adoptable(&empty).expect("empty dir");

    // ac skeleton: manifest with [workspace], no problems yet.
    let skeleton = dir.path().join("abc350");
    ensure_package(&skeleton, "abc350").expect("package");
    ensure_adoptable(&skeleton).expect("skeleton");

    // Foreign: unrelated files.
    let foreign = dir.path().join("foreign");
    fs::create_dir_all(foreign.join("src")).expect("mkdir src");
    fs::write(foreign.join("Cargo.toml"), "[package]\nname=\"x\"\n").expect("write");
    fs::write(foreign.join("src/main.rs"), "fn main() {}\n").expect("write");
    assert!(ensure_adoptable(&foreign).is_err());

    // Foreign: manifest without [workspace] (not ac-generated).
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
