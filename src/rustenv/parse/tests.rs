//! Parser contract tests: real official fixtures plus synthetic
//! negatives. Every rejection must be fail-closed — an unknown
//! official change is an error, never a guessed match.

use super::super::lock::{attach_lock, lock_commit, parse_lock_packages};
use super::*;

const REAL_TOML: &str = include_str!("../../../tests/fixtures/rustenv/official-rustc.toml");
const REAL_LOCK: &str = include_str!("../../../tests/fixtures/rustenv/official-Cargo.lock");
const REAL_LIST: &str =
    include_str!("../../../tests/fixtures/rustenv/language-list.html");
const REAL_RULES: &str = include_str!("../../../tests/fixtures/rustenv/rules-links.html");

#[test]
fn rules_page_yields_dated_language_list_only() {
    let urls = parse_rules_language_list_urls(REAL_RULES);
    assert_eq!(
        urls,
        vec!["https://img.atcoder.jp/file/language-update/2025-10/language-list.html"]
    );
}

#[test]
fn rules_page_without_dated_link_yields_empty() {
    let html =
        r#"<a href="https://img.atcoder.jp/file/language-update/language-list.html">old</a>"#;
    assert_eq!(parse_rules_language_list_urls(html).len(), 0);
}

#[test]
fn language_list_finds_rust_install_toml() {
    let (url, display) = parse_language_list_rust(REAL_LIST).expect("rust section");
    assert_eq!(
        url,
        "https://img.atcoder.jp/file/language-update/2025-10/088-1-82-0_rustc.toml"
    );
    assert_eq!(display, "Rust (rustc 1.89.0)");
}

#[test]
fn language_list_without_rust_section_yields_none() {
    let html = r#"<details><summary><code>Python (3.12)</code></summary><a href="https://img.atcoder.jp/file/language-update/2025-10/001-x.toml">x</a></details>"#;
    assert!(parse_language_list_rust(html).is_none());
}

#[test]
fn real_official_toml_parses_full_env() {
    let parsed = parse_official_toml(REAL_TOML).expect("official TOML");
    let env = &parsed.env;
    assert_eq!(env.rustc_version, "1.89.0");
    assert_eq!(env.channel, "1.89.0");
    assert_eq!(env.edition, "2024");
    assert_eq!(env.release_lto, serde_json::json!(true));
    assert_eq!(env.rustflags, vec!["--cfg", "atcoder"]);
    assert_eq!(env.env.get("RUST_BACKTRACE").map(String::as_str), Some("0"));
    assert_eq!(env.object, "target/release/main");
    assert_eq!(env.execution, vec!["./target/release/main"]);
    assert!(env.compile.contains("cargo build"));
    // 68 direct deps per the issue's primary-source count.
    assert_eq!(env.deps.len(), 68);
    let proconio = env
        .deps
        .iter()
        .find(|d| d.name == "proconio")
        .expect("proconio");
    assert_eq!(proconio.version, "0.5.0");
    assert_eq!(proconio.features, vec!["derive"]);
    assert!(proconio.default_features);
    let itertools = env
        .deps
        .iter()
        .find(|d| d.name == "itertools")
        .expect("itertools");
    assert_eq!(itertools.version, "0.14.0");
    assert_eq!(itertools.features.len(), 0);
    assert_eq!(
        parsed.lock_url,
        "https://raw.githubusercontent.com/rust-lang-ja/atcoder-proposal/7a724cdf84202ce3bef84527676e2c398bca7b6e/Cargo.lock"
    );
}

#[test]
fn real_lock_attaches_and_covers_every_direct_dep() {
    let parsed = parse_official_toml(REAL_TOML).expect("toml");
    let env = attach_lock(parsed, REAL_LOCK).expect("lock attach");
    assert_eq!(env.lock.commit, "7a724cdf84202ce3bef84527676e2c398bca7b6e");
    assert_eq!(env.lock.sha256.len(), 64);
    let packages = parse_lock_packages(REAL_LOCK).expect("lock packages");
    let total: usize = packages.values().map(Vec::len).sum();
    assert!(total >= 180, "expected ~182 lock packages, got {total}");
    assert!(
        packages
            .get("ac-library-rs")
            .is_some_and(|v| v.contains(&"0.2.0".to_owned()))
    );
}

#[test]
fn lock_missing_direct_dep_is_rejected() {
    let parsed = parse_official_toml(REAL_TOML).expect("toml");
    // Lock with the direct proconio 0.5.0 package removed (0.4.5 is a
    // separate indirect entry and must stay).
    let mut lock = REAL_LOCK.to_owned();
    let needle = "name = \"proconio\"\nversion = \"0.5.0\"";
    let start = lock.find(needle).expect("proconio 0.5.0 in lock");
    let block_start = lock[..start].rfind("[[package]]").expect("block");
    let block_end = lock[start..]
        .find("[[package]]")
        .map_or(lock.len(), |i| start + i);
    lock.replace_range(block_start..block_end, "");
    let err = attach_lock(parsed, &lock).expect_err("missing dep must fail");
    assert!(err.to_string().contains("proconio"), "{err}");
}

#[test]
fn lock_with_wrong_dep_version_is_rejected() {
    let parsed = parse_official_toml(REAL_TOML).expect("toml");
    let mut lock = REAL_LOCK.to_owned();
    lock = lock.replacen(
        "name = \"proconio\"\nversion = \"0.5.0\"",
        "name = \"proconio\"\nversion = \"0.4.0\"",
        1,
    );
    let err = attach_lock(parsed, &lock).expect_err("version mismatch must fail");
    assert!(err.to_string().contains("proconio"), "{err}");
}

#[test]
fn non_exact_dep_requirement_is_rejected() {
    let toml = synthetic_toml(r#"itertools = "0.14""#);
    let err = parse_official_toml(&toml).expect_err("non-exact req must fail");
    assert!(err.to_string().contains("exact"), "{err}");
}

#[test]
fn git_dependency_is_rejected() {
    let toml = synthetic_toml(r#"foo = { git = "https://example.com/x.git" }"#);
    let err = parse_official_toml(&toml).expect_err("git dep must fail");
    assert!(err.to_string().contains("git"), "{err}");
}

#[test]
fn display_script_version_contradiction_is_rejected() {
    // display says 1.89.0, install script pins 1.90.0.
    let toml = REAL_TOML.replacen("rust_version=1.89.0", "rust_version=1.90.0", 1);
    let err = parse_official_toml(&toml).expect_err("contradiction must fail");
    assert!(err.to_string().contains("contradict"), "{err}");
}

#[test]
fn missing_install_script_is_rejected() {
    let toml = REAL_TOML.replace("install = '''", "install_x = '''");
    assert!(parse_official_toml(&toml).is_err());
}

#[test]
fn malformed_toml_is_rejected() {
    assert!(parse_official_toml("this is not = [toml").is_err());
}

#[test]
fn feature_change_is_detected_between_snapshots() {
    // Same version, different features — the "same-version dep
    // change" case from the issue must surface as different data.
    let base = synthetic_toml(r#"proconio = { version = "=0.5.0", features = ["derive"] }"#);
    let changed =
        synthetic_toml(r#"proconio = { version = "=0.5.0", features = ["derive", "std"] }"#);
    let a = parse_official_toml(&base).expect("base");
    let b = parse_official_toml(&changed).expect("changed");
    assert_ne!(a.env.deps, b.env.deps);
    assert_eq!(a.env.deps[0].features, vec!["derive"]);
    assert_eq!(b.env.deps[0].features, vec!["derive", "std"]);
}

#[test]
fn version_change_across_url_switch_is_detected() {
    // "別版へ URL が切り替わる" — a new official version parses to
    // different declared values, never silently equated.
    let old = synthetic_toml_version("1.89.0", "0.5.0");
    let new = synthetic_toml_version("1.90.0", "0.6.0");
    let a = parse_official_toml(&old).expect("old");
    let b = parse_official_toml(&new).expect("new");
    assert_eq!(a.env.rustc_version, "1.89.0");
    assert_eq!(b.env.rustc_version, "1.90.0");
    assert_ne!(a.env.deps[0].version, b.env.deps[0].version);
}

/// Minimal valid official TOML with one dep; `dep_line` is the raw
/// `[dependencies]` entry.
fn synthetic_toml(dep_line: &str) -> String {
    synthetic_toml_version_dep("1.89.0", dep_line)
}

fn synthetic_toml_version(version: &str, dep_version: &str) -> String {
    synthetic_toml_version_dep(version, &format!("proconio = \"={dep_version}\""))
}

fn synthetic_toml_version_dep(version: &str, dep_line: &str) -> String {
    let lock_url = format!(
        "https://raw.githubusercontent.com/rust-lang-ja/atcoder-proposal/{:040x}/Cargo.lock",
        1u64
    );
    format!(
        r#"language = 'Rust'
display = 'Rust (rustc {version})'
install = '''
rust_version={version}
rust_channel={version}
mkdir ./.cargo ./src
cat > ./.cargo/config.toml << EOF
[build]
rustflags = [
    "--cfg", "atcoder",
]
EOF
cat > ./Cargo.toml << EOF
[profile.release]
lto = true

[package]
name = "main"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
{dep_line}
EOF
curl {lock_url} -fO
'''
compile = 'cargo build --release --quiet --offline'
object = 'target/release/main'
environment.RUST_BACKTRACE = '0'
execution = [ './target/release/main' ]
"#
    )
}

#[test]
fn lock_commit_requires_cargo_lock_tail() {
    assert_eq!(
        lock_commit(
            "https://raw.githubusercontent.com/o/r/7a724cdf84202ce3bef84527676e2c398bca7b6e/Cargo.lock"
        ),
        Some("7a724cdf84202ce3bef84527676e2c398bca7b6e".to_owned())
    );
    assert!(lock_commit("https://example.com/Cargo.lock").is_none());
    assert!(lock_commit("https://example.com/other.txt").is_none());
}
