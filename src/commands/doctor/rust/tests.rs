use super::*;

#[test]
fn requested_and_effective_releases_have_distinct_statuses() {
    let target = Path::new("contest");
    let pinned = |cargo: &str, rustc: &str| ToolResult {
        cargo: Some(cargo.to_owned()),
        rustc: Some(rustc.to_owned()),
        ..ToolResult::default()
    };
    assert!(
        pinned("1.89.0", "1.89.0")
            .check(target, Some("abc350"), "1.89.0", "1.89.0")
            .ok
    );
    let overridden = pinned("1.89.0", "1.90.0").check(target, Some("abc350"), "1.89.0", "1.89.0");
    assert!(!overridden.ok && !overridden.warn);
    assert!(
        overridden
            .detail
            .contains("effective Cargo 1.89.0, rustc 1.90.0")
    );
    let custom = pinned("1.85.0", "1.85.0").check(target, None, "1.85.0", "1.89.0");
    assert!(custom.warn);
    let mut missing = pinned("1.90.0", "1.90.0");
    missing.installed = Some(false);
    missing.failure = Some(
        "required Rust toolchain is unavailable; run rustup toolchain install 1.89.0".to_owned(),
    );
    let missing = missing.check(target, None, "1.89.0", "1.89.0");
    assert!(!missing.ok && !missing.warn);
    assert!(missing.detail.contains("rustup toolchain install 1.89.0"));
    let wrapped = ToolResult {
        cargo: Some("1.89.0".to_owned()),
        unverified: Some("Cargo compiler wrapper configured".to_owned()),
        ..ToolResult::default()
    };
    assert!(wrapped.check(target, None, "1.89.0", "1.89.0").warn);
}

#[test]
fn finds_exact_contest_pin_and_uses_legacy_precedence() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    assert_eq!(contest_pin(root).unwrap(), None);
    fs::write(
        root.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = '1.89.0'\n",
    )
    .unwrap();
    assert_eq!(contest_pin(root).unwrap().as_deref(), Some("1.89.0"));
    fs::write(root.join("rust-toolchain"), "1.85.0\n").unwrap();
    assert_eq!(contest_pin(root).unwrap().as_deref(), Some("1.85.0"));
}

#[cfg(unix)]
#[test]
fn compiler_probe_uses_same_contest_configured_executable_as_cargo_build() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::create_dir(root.join(".cargo")).unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(
        root.join(".cargo/config.toml"),
        "[build]\nrustc = './selected-rustc'\n",
    )
    .unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = 'diagnostic-fixture'\nversion = '0.1.0'\nedition = '2021'\n[workspace]\n").unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let executable = root.join("selected-rustc");
    fs::write(
        &executable,
        "#!/bin/sh\nprintf '%s\\n' \"$1\" >> invocations\nexec rustc \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();
    let configured = cargo_build_config(root).unwrap().rustc.unwrap();
    let version = probe(root, configured, &["--version"]).unwrap();
    assert!(release(&version, "rustc").is_some());
    let output = Command::new(env!("CARGO"))
        .args(["build", "--offline", "--quiet"])
        .env_remove("RUSTC")
        .env_remove("CARGO_BUILD_RUSTC")
        .env("RUSTC_WRAPPER", "")
        .env("RUSTC_WORKSPACE_WRAPPER", "")
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env("CARGO_TARGET_DIR", root.join("target"))
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let invocations = fs::read_to_string(root.join("invocations")).unwrap();
    assert!(invocations.lines().any(|line| line == "--version"));
    assert!(invocations.lines().any(|line| line == "--crate-name"));
}

#[test]
fn explicit_rustup_override_must_match_the_contest_pin() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.89.0\"\n",
    )
    .unwrap();
    assert!(check_explicit_override(temp.path(), None).is_ok());
    assert!(check_explicit_override(temp.path(), Some("1.89.0-x86_64-pc-windows-msvc")).is_ok());
    assert!(check_explicit_override(temp.path(), Some("missing-atc-test-alias")).is_err());
    let error = check_explicit_override(temp.path(), Some("1.100.0")).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("RUSTUP_TOOLCHAIN selects 1.100.0")
    );
}
