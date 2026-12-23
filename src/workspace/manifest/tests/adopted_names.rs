use super::*;

/// Manifest with `[[bin]] name="x" path="src/a.rs"` (the adopted
/// target for label `a`) plus a second entry reusing the real name
/// `x` for a different path — Cargo sees a duplicate target name
/// the path match cannot see.
fn adopted_name_collision_manifest(second_name: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/a.rs"), "fn main() {}\n").expect("src");
    fs::write(dir.path().join("src/other.rs"), "fn main() {}\n").expect("other");
    fs::write(
        dir.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"x\"\npath = \"src/a.rs\"\n\n[[bin]]\nname = \"{second_name}\"\npath = \"src/other.rs\"\n"
        ),
    )
    .expect("manifest");
    dir
}

#[test]
fn adopted_target_name_collision_fails_closed_everywhere() {
    for second_name in ["x", "X"] {
        let dir = adopted_name_collision_manifest(second_name);
        let manifest = dir.path().join("Cargo.toml");
        let before = fs::read_to_string(&manifest).expect("read");

        for err in [
            check_bins(dir.path(), &["a"]).expect_err("check_bins must refuse"),
            ensure_bins(dir.path(), &["a"]).expect_err("ensure_bins must refuse"),
            resolve_bin(dir.path(), "a").expect_err("resolve_bin must refuse"),
        ] {
            assert!(
                err.to_string().contains("target name"),
                "second name {second_name:?}: {err}"
            );
        }
        // Phase-1/Phase-2 never touch the manifest on refusal.
        assert_eq!(fs::read_to_string(&manifest).expect("read"), before);
    }
}

#[test]
fn single_renamed_target_still_resolves() {
    // The legitimate rename the contract protects: exactly one
    // `[[bin]]` maps `src/a.rs` under a non-label name, and no
    // other entry reuses that name.
    let dir = tempfile::tempdir().expect("tempdir");
    ensure_package(dir.path(), "abc350").expect("package");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/a.rs"), "fn main() {}\n").expect("src");
    fs::write(dir.path().join("src/other.rs"), "fn main() {}\n").expect("other");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"x\"\npath = \"src/a.rs\"\n\n[[bin]]\nname = \"helper\"\npath = \"src/other.rs\"\n",
    )
    .expect("manifest");
    assert_eq!(resolve_bin(dir.path(), "a").expect("resolve"), "x");
    assert_eq!(ensure_bins(dir.path(), &["a"]).expect("ensure"), ["x"]);
}
