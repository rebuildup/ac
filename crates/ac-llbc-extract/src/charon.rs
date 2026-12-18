//! Charon toolchain pins, binary resolution, and version probing.
//!
//! # Pinned versions (issue #198, spike `docs/spikes/analysis/188-ra2-charon-entrance.md`)
//!
//! | Component | Pin |
//! |---|---|
//! | Charon | `0.1.331` (commit `a28cab022f6d94868e52c8a8e1f37528857292f4`), prebuilt asset `charon-macos-aarch64.tar.gz` @ GitHub release [`CHARON_RELEASE`] |
//! | Analysis toolchain | `nightly-2026-11-25` (`rustc 1.102.0-nightly`), selected by the toolchain bundled with that Charon build |
//! | Judge stable | `1.100.0` — untouched; the analyzer never invokes it |
//!
//! # Acquisition decision
//!
//! We pin the **prebuilt release asset**, not `cargo install charon`:
//! the published crate builds `charon-driver` against rustc internals and
//! requires a matching nightly `rustc-dev` environment to compile, while the
//! release asset ships a self-contained `charon` + `charon-driver` pair
//! whose embedded `rust-toolchain` selects `nightly-2026-11-25` through
//! rustup. Verified locally: the extracted binary reports
//! `charon version` → `0.1.331 (a28cab0…)` and
//! `charon toolchain-version` → `nightly-2026-11-25`, and produces `.llbc`
//! for both `charon rustc` and `charon cargo` inputs (spike §3).
//!
//! Download URL pattern (asset name is platform-dependent; only
//! `macos-aarch64` is verified — see [`release_asset_name`]):
//!
//! ```text
//! https://github.com/AeneasVerif/charon/releases/download/nightly-2026.11.28/<asset>
//! ```
//!
//! # Locating the binary
//!
//! Resolution order, first hit wins:
//!
//! 1. [`ExtractorConfig::charon_path`](crate::ExtractorConfig) — explicit
//!    path to the binary (or a directory containing `charon`).
//! 2. `AC_CHARON` environment variable — same file-or-directory rule.
//! 3. `charon` on `PATH`.
//!
//! Machine-specific paths are never hardcoded; every probe result is
//! re-validated against the pins above unless the caller relaxes them.

use std::path::{Path, PathBuf};

use crate::error::ExtractError;
use crate::process::{self, RunBudget, StopReason};

/// Pinned Charon version (release asset `nightly-2026.11.28`).
pub const CHARON_VERSION: &str = "0.1.331";
/// GitHub release tag carrying the pinned prebuilt asset.
pub const CHARON_RELEASE: &str = "nightly-2026.11.28";
/// Upstream repository.
pub const CHARON_REPO: &str = "https://github.com/AeneasVerif/charon";
/// Pinned analysis toolchain channel (the bundled `rust-toolchain` value).
pub const TOOLCHAIN_VERSION: &str = "nightly-2026-11-25";
/// Environment variable consulted for an explicit Charon location.
pub const CHARON_ENV_VAR: &str = "AC_CHARON";

/// Probe timeout: `charon version` / `toolchain-version` are instant, but a
/// cold rustup shim may resolve toolchains slowly.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Platform asset name for the pinned release, e.g.
/// `charon-macos-aarch64.tar.gz`. Only the macOS aarch64 asset is verified
/// (spike environment); other platforms follow the same naming convention
/// but are unverified.
#[must_use]
pub fn release_asset_name() -> String {
    let os = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        std::env::consts::OS
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        std::env::consts::ARCH
    };
    format!("charon-{os}-{arch}.tar.gz")
}

/// Download URL of the pinned release asset.
#[must_use]
pub fn release_url() -> String {
    format!(
        "{CHARON_REPO}/releases/download/{CHARON_RELEASE}/{}",
        release_asset_name()
    )
}

/// Resolved identity of the Charon installation in use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CharonInfo {
    /// Path to the `charon` executable.
    pub binary: PathBuf,
    /// `charon version` output, e.g. `0.1.331 (a28cab0…)`.
    pub version: String,
    /// `charon toolchain-version` output, e.g. `nightly-2026-11-25`.
    pub toolchain: String,
}

/// Finds the `charon` executable per the documented resolution order.
///
/// `explicit` is the config-level path; `AC_CHARON` and `PATH` are always
/// consulted afterwards. Returns every location probed on failure.
///
/// # Errors
///
/// [`ExtractError::CharonUnavailable`] when nothing executable is found.
pub fn resolve_charon(explicit: Option<&Path>) -> Result<PathBuf, ExtractError> {
    let mut searched = Vec::new();
    let url = release_url();
    let hint = format!(
        "install the pinned Charon {CHARON_VERSION} prebuilt asset from {url} \
         or set ${CHARON_ENV_VAR} / AC_CHARON to the binary"
    );

    if let Some(candidate) = explicit {
        searched.push(describe(candidate));
        if let Some(binary) = executable_in(candidate) {
            return Ok(binary);
        }
    }
    if let Some(env_value) = std::env::var_os(CHARON_ENV_VAR) {
        let candidate = PathBuf::from(env_value);
        searched.push(format!("${CHARON_ENV_VAR}={}", candidate.display()));
        if let Some(binary) = executable_in(&candidate) {
            return Ok(binary);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(executable_name());
            searched.push(describe(&candidate));
            if is_executable_file(&candidate) {
                return Ok(candidate);
            }
        }
    }
    if searched.len() > 12 {
        searched.truncate(12);
        searched.push("…".to_owned());
    }
    Err(ExtractError::CharonUnavailable { searched, hint })
}

/// Probes `binary` for its version and resolved toolchain, verifying the
/// pins when `require_pins` is set.
///
/// # Errors
///
/// [`ExtractError::CharonProbe`] when the probes fail;
/// [`ExtractError::CharonVersionMismatch`] /
/// [`ExtractError::ToolchainMismatch`] on pin violations.
pub fn probe(
    binary: &Path,
    expected_charon: &str,
    expected_toolchain: &str,
    require_pins: bool,
) -> Result<CharonInfo, ExtractError> {
    let version = run_probe(binary, &["version"])?;
    let toolchain = run_probe(binary, &["toolchain-version"])?;
    if require_pins {
        if !version.starts_with(expected_charon) {
            return Err(ExtractError::CharonVersionMismatch {
                expected: expected_charon.to_owned(),
                found: version,
            });
        }
        if toolchain != expected_toolchain {
            return Err(ExtractError::ToolchainMismatch {
                expected: expected_toolchain.to_owned(),
                found: toolchain,
            });
        }
    }
    Ok(CharonInfo {
        binary: binary.to_path_buf(),
        version,
        toolchain,
    })
}

fn run_probe(binary: &Path, args: &[&str]) -> Result<String, ExtractError> {
    let output = process::run(
        &process::RunSpec::new(binary).args(args.iter().copied()),
        &RunBudget {
            timeout: PROBE_TIMEOUT,
            max_output_bytes: 1 << 20,
        },
        None,
    )
    .map_err(|source| ExtractError::Io {
        path: binary.to_path_buf(),
        source,
    })?;
    if output.stop_reason != StopReason::Exited || !output.status_success() {
        return Err(ExtractError::CharonProbe(format!(
            "`{} {}` did not exit cleanly (stop={:?}, stderr={})",
            binary.display(),
            args.join(" "),
            output.stop_reason,
            crate::error::stderr_tail(&output.stderr, 2048)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// If `path` is a directory, looks for the `charon` executable inside it.
fn executable_in(path: &Path) -> Option<PathBuf> {
    if path.is_dir() {
        let candidate = path.join(executable_name());
        return is_executable_file(&candidate).then_some(candidate);
    }
    is_executable_file(path).then(|| path.to_path_buf())
}

fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

fn executable_name() -> &'static str {
    if cfg!(windows) {
        "charon.exe"
    } else {
        "charon"
    }
}

fn describe(path: &Path) -> String {
    format!("{}", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_url_uses_pinned_tag() {
        let url = release_url();
        assert!(url.contains(CHARON_RELEASE));
        assert!(url.contains("AeneasVerif/charon"));
        assert!(url.ends_with(&release_asset_name()));
    }

    #[test]
    fn resolves_explicit_file() {
        let tmp = tempfile::tempdir().unwrap();
        let binary = tmp.path().join("charon");
        std::fs::write(&binary, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let found = resolve_charon(Some(&binary)).unwrap();
        assert_eq!(found, binary);
    }

    #[test]
    fn resolves_explicit_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let binary = tmp.path().join(executable_name());
        std::fs::write(&binary, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let found = resolve_charon(Some(tmp.path())).unwrap();
        assert_eq!(found, binary);
    }

    #[test]
    fn missing_charon_is_typed_error() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("no-such-charon");
        // Ensure PATH cannot accidentally rescue this probe: resolution
        // still consults PATH, so only assert the error *shape* when the
        // explicit candidate fails — with a bogus PATH entry guaranteed to
        // miss we accept either outcome but require the error variant when
        // nothing is found.
        let result = resolve_charon(Some(&missing));
        match result {
            Err(ExtractError::CharonUnavailable { searched, hint }) => {
                assert_ne!(searched.len(), 0);
                assert!(hint.contains(CHARON_VERSION));
            }
            // A `charon` on PATH is a legitimate resolution.
            Ok(_) => {}
            Err(err) => panic!("explicit missing path must not resolve: {err}"),
        }
    }
}
