use super::*;

const NEW_LIST: &str = "https://img.atcoder.jp/file/language-update/2027-04/language-list.html";
const NEW_DEFINITION: &str = "https://img.atcoder.jp/file/language-update/2027-04/rust-2027.toml";

#[test]
fn bundle_pins_official_lock_and_direct_dependencies() {
    let snapshot = bundled();
    snapshot.validate().expect("verified bundle");
    let manifest = declaration::document(&snapshot.manifest, "fixture").unwrap();
    let direct = declaration::manifest_versions(&manifest).unwrap();
    assert_eq!(direct.len(), 68);
    assert_eq!(direct["proconio"], "0.5.0");
    let derive = manifest["dependencies"]["proconio"]["features"]
        .as_array()
        .unwrap();
    assert_eq!(derive.get(0).unwrap().as_str(), Some("derive"));
    assert!(!direct.contains_key("proconio-derive"));
}

#[test]
fn selected_dependencies_preserve_unoverridden_pins_and_validate_the_resolved_lock() {
    let snapshot = bundled();
    let settings = project::Settings::parse(
        "dependencies = ['itertools', 'proconio']\n\
         [dependency-overrides.itertools]\nversion = '0.13.0'\n\
         [dependency-overrides.proconio]\nfeatures = []\ndefault-features = false\n",
    )
    .unwrap();
    let fixture_lock = r#"version = 4

[[package]]
name = "trial"
version = "0.1.0"
dependencies = ["itertools", "proconio"]

[[package]]
name = "itertools"
version = "0.13.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

[[package]]
name = "proconio"
version = "0.5.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
"#;
    let env = ContestEnv::resolve(&snapshot, &settings, "trial", |files| {
        let deps = &files.manifest["dependencies"];
        assert_eq!(deps.as_table_like().unwrap().len(), 2);
        assert_eq!(deps["itertools"].as_str(), Some("=0.13.0"));
        assert_eq!(deps["proconio"]["version"].as_str(), Some("=0.5.0"));
        assert_eq!(deps["proconio"]["default-features"].as_bool(), Some(false));
        assert!(deps["proconio"]["features"].as_array().unwrap().is_empty());
        assert!(files.lockfile.contains("name = \"trial\""));
        assert!(files.lockfile.contains("name = \"proconio-derive\""));
        Ok(fixture_lock.to_owned())
    })
    .unwrap();
    assert_eq!(env.0.lockfile, fixture_lock);
    assert!(
        ContestEnv::resolve(&snapshot, &settings, "trial", |_| Ok(
            fixture_lock.replace("0.13.0", "0.14.0")
        ))
        .is_err()
    );

    let settings = project::Settings::parse("dependencies = ['proconio']").unwrap();
    let error = ContestEnv::resolve(&snapshot, &settings, "trial", |files| {
        let features = files.manifest["dependencies"]["proconio"]["features"]
            .as_array()
            .unwrap();
        assert_eq!(features.get(0).unwrap().as_str(), Some("derive"));
        Err(invalid("fixture registry unavailable"))
    })
    .err()
    .expect("registry failure must stop generation");
    assert!(error.to_string().contains("fixture registry unavailable"));
}

#[test]
fn invalid_selections_fail_before_cargo_is_called() {
    for text in [
        "dependencies = ['proconio', 'proconio']",
        "dependencies = ['proconio', 5]",
        "[dependency-overrides.proconio]\nversion = '^0.5'",
        "[dependency-overrides.proconio]\nfeatures = ['derive', 'derive']",
        "[dependency-overrides.proconio]\npath = '../proconio'",
    ] {
        assert!(project::Settings::parse(text).is_err(), "{text}");
    }
    for text in [
        "dependencies = ['imaginary-crate']",
        "dependencies = ['itertools']\n[dependency-overrides.proconio]\nfeatures = []",
    ] {
        let settings = project::Settings::parse(text).unwrap();
        assert!(
            ContestEnv::resolve(&bundled(), &settings, "trial", |_| panic!(
                "no Cargo resolution for invalid settings"
            ))
            .is_err(),
            "{text}"
        );
    }
}

fn definition(version: &str, manifest: &str) -> String {
    format!(
        "language = 'Rust'\ndisplay = 'Rust (rustc {version})'\ninstall = '''\n\
         rust_version={version}\nrust_channel={version}\n\
         cat > ./.cargo/config.toml << EOF\n[build]\nrustflags = [\"--cfg\", \"atcoder\"]\nEOF\n\
         cat > ./Cargo.toml << EOF\n{manifest}EOF\n\
         curl {BUNDLED_LOCK_URL} -fO\n'''\n"
    )
}

fn list(version: &str, snapshot: &Snapshot) -> String {
    let manifest = declaration::document(&snapshot.manifest, "fixture").unwrap();
    let versions = declaration::manifest_versions(&manifest).unwrap();
    let mut html = format!(
        "<details><summary>Rust (rustc {version})</summary><a href=\"rust-2027.toml\">definition</a><table><tr><th>ライブラリ</th><td><table>"
    );
    for (name, version) in official::library_labels(&versions) {
        write!(
            html,
            "<tr><td><code>{name}</code> = <code>{version}</code></td></tr>"
        )
        .unwrap();
    }
    html.push_str("</table></td></tr></table></details>");
    html
}

fn sync_fixture(version: &str, definition: &str, rules_version: &str) -> Result<Snapshot> {
    let snapshot = bundled();
    official::synchronize(None, Some("abc490"), &|url| match url.as_str() {
        "https://atcoder.jp/important-posts?lang=ja" => Ok(format!(
            "<div class=\"blog-post\">[new definitions]({NEW_LIST})</div><div class=\"blog-post\">{BUNDLED_LIST_URL}</div>"
        )),
        NEW_LIST => Ok(list(version, &snapshot)),
        NEW_DEFINITION => Ok(definition.to_owned()),
        BUNDLED_LOCK_URL => Ok(snapshot.lockfile.clone()),
        "https://atcoder.jp/contests/abc490/rules?lang=en" => Ok(format!(
            "<table><tr><td>Rust (rustc {rules_version})</td></tr></table>"
        )),
        _ => Err(invalid("unexpected URL in fixture")),
    })
}

#[test]
fn finds_a_new_url_and_recognizes_same_release_feature_changes() {
    let manifest = bundled().manifest;
    let current = sync_fixture("1.89.0", &definition("1.89.0", &manifest), "1.89.0").unwrap();
    let feature = manifest.replace(
        "features = [\"derive\"]",
        "features = [\"derive\", \"extra\"]",
    );
    let changed = sync_fixture("1.89.0", &definition("1.89.0", &feature), "1.89.0").unwrap();
    assert_ne!(
        current.sources.definition_digest,
        changed.sources.definition_digest
    );
    assert!(changed.manifest.contains("\"derive\", \"extra\""));
    let next = sync_fixture("1.95.0", &definition("1.95.0", &manifest), "1.95.0").unwrap();
    assert_eq!(next.version, "1.95.0");
    assert_eq!(next.sources.list_url, NEW_LIST);
    assert_eq!(next.sources.definition_url, NEW_DEFINITION);
}

#[test]
fn rejects_missing_mismatched_or_unsupported_official_data() {
    let snapshot = bundled();
    let base = definition("1.89.0", &snapshot.manifest);
    assert!(sync_fixture("1.89.0", &base, "1.95.0").is_err());
    assert!(
        sync_fixture(
            "1.89.0",
            &base.replace("rust_channel=1.89.0", "rust_channel=1.82.0"),
            "1.89.0"
        )
        .is_err()
    );
    assert!(
        sync_fixture(
            "1.89.0",
            &base.replace("\"--cfg\"", "\"-Clinker=arbitrary\""),
            "1.89.0"
        )
        .is_err()
    );
    assert!(sync_fixture("1.89.0", &base.replace("-fO", ""), "1.89.0").is_err());
    assert!(
        sync_fixture(
            "1.89.0",
            &base.replace(
                "=0.5.0\", features",
                "=0.5.0\", path = \"../dep\", features"
            ),
            "1.89.0"
        )
        .is_err()
    );
    let mut untrusted = snapshot;
    untrusted.lockfile = untrusted.lockfile.replace(
        "registry+https://github.com/rust-lang/crates.io-index",
        "git+https://github.com/example/dep",
    );
    untrusted.sources.lock_digest = sha256(untrusted.lockfile.as_bytes());
    assert!(untrusted.validate().is_err());
    assert!(
        official::language_url(
            "https://img.atcoder.jp.example.com/file/language-update/new.html",
            "html"
        )
        .is_err()
    );
    assert!(
        official::pinned_lock_url(
            "https://raw.githubusercontent.com/rust-lang-ja/atcoder-proposal/main/Cargo.lock"
        )
        .is_err()
    );
}

#[test]
fn refresh_failure_retains_good_cache_and_distinguishes_first_offline_use() {
    let dir = tempfile::tempdir().unwrap();
    let root = WorkspaceRoot {
        root: dir.path().to_owned(),
        atc_dir: dir.path().join(".atc"),
    };
    fs::create_dir(&root.atc_dir).unwrap();
    let offline = || Err(invalid("timed out"));
    let first = refresh(&root, None, offline).unwrap();
    assert_eq!(first.selected().1, "bundled");
    assert!(first.verified.is_none());
    let mut good = refresh(&root, Some("abc490"), || Ok(bundled())).unwrap();
    assert!(good.failure.is_none());
    let checked = good.verified.as_ref().unwrap().checked_at;
    assert!(good.fresh(checked + REFRESH_AFTER_SECS - 1).is_some());
    assert!(good.fresh(checked + REFRESH_AFTER_SECS).is_none());
    let failed = refresh(&root, None, offline).unwrap();
    assert_eq!(failed.selected().1, "cache");
    assert!(failed.failure.is_some());
    assert!(failed.fresh(checked).is_none());
    let read_back = Cache::read(&root).unwrap();
    assert_eq!(read_back.verified.unwrap().checked_at, checked);
    good.verified.as_mut().unwrap().checked_at = checked + 60;
    good.save(&root).unwrap();
    let raced = refresh(&root, Some("abc491"), offline).unwrap();
    assert!(raced.failure.is_some());
    assert!(Cache::read(&root).unwrap().failure.is_none());
}

#[test]
fn doctor_reads_custom_dependency_expectations_without_resolving_a_lock() {
    let workspace = tempfile::tempdir().unwrap();
    let root = WorkspaceRoot {
        root: workspace.path().to_owned(),
        atc_dir: workspace.path().join(".atc"),
    };
    std::fs::create_dir(&root.atc_dir).unwrap();
    std::fs::write(
        root.atc_dir.join("rust.toml"),
        "snapshot = \"bundled\"\ndependencies = [\"proconio\"]\n",
    )
    .unwrap();

    let (manifest, lock) = expected_cargo_files(&root, "abc081").unwrap();
    assert!(manifest["dependencies"].get("proconio").is_some());
    assert!(manifest["dependencies"].get("itertools").is_none());
    assert!(lock.is_none());
}
