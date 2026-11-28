//! Building official tools from the extracted Cargo project (spike #11
//! §8.4, ADR-0004).
//!
//! Official archives ship a pinned `Cargo.lock` and Rust sources; the
//! product runs `cargo build --release` inside the extracted crate. The
//! spawn reuses the job runner's environment scrub
//! ([`ac_services::jobs::apply_scrubbed_environment`]) so credential
//! material never reaches the build — builds are synchronous one-shot
//! admin operations, not daemon jobs, hence direct `std::process`
//! instead of `JobManager`.
//!
//! Unix-only in Phase 1 (ADR-0006): other platforms fail closed with
//! [`Error::UnsupportedPlatform`]. Prebuilt release binaries shipped in
//! the archive skip the build entirely.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::time::Duration;

use crate::toolset::{ArchiveLayout, Error, ToolKind, ToolchainInfo};

/// Stderr tail kept in a recorded build failure, in characters.
#[cfg(unix)]
const LOG_TAIL_CHARS: usize = 8 * 1024;

/// Result of preparing tool binaries under `crate_dir`.
#[derive(Clone, Debug)]
pub struct BuildOutcome {
    /// Toolchain versions captured at build time.
    pub toolchain: Option<ToolchainInfo>,
    /// Absolute path of each usable binary, keyed by tool kind.
    pub binaries: BTreeMap<ToolKind, PathBuf>,
    /// Whether `cargo build` actually ran (`false` = prebuilt binaries
    /// were already present).
    pub compiled: bool,
}

/// Ensures a runnable binary exists for every tool in `layout.tools`.
///
/// Binaries already under `target/release` (prebuilt archives) are used
/// as-is; otherwise `cargo build --release` runs once for the whole
/// crate. Build stdout/stderr is appended to `build_log`.
///
/// # Errors
///
/// Returns [`Error::UnsupportedPlatform`] off unix, [`Error::Build`]
/// when compilation fails or a binary is missing afterwards, and
/// [`Error::Io`] on filesystem failures.
pub fn build_tools(
    layout: &ArchiveLayout,
    build_log: &Path,
    rebuild: bool,
) -> Result<BuildOutcome, Error> {
    #[cfg(not(unix))]
    {
        let _ = (layout, build_log, rebuild);
        Err(Error::UnsupportedPlatform)
    }
    #[cfg(unix)]
    {
        build_tools_unix(layout, build_log, rebuild)
    }
}

#[cfg(unix)]
fn build_tools_unix(
    layout: &ArchiveLayout,
    build_log: &Path,
    rebuild: bool,
) -> Result<BuildOutcome, Error> {
    let release_dir = layout.crate_dir.join("target").join("release");
    let missing: Vec<ToolKind> = layout
        .tools
        .iter()
        .copied()
        .filter(|kind| rebuild || !release_dir.join(kind.binary_name()).is_file())
        .collect();

    let mut compiled = false;
    if !missing.is_empty() {
        ensure_standalone_workspace(&layout.crate_dir)?;
        run_cargo_build(&layout.crate_dir, build_log)?;
        compiled = true;
    }

    let binaries = layout
        .tools
        .iter()
        .copied()
        .map(|kind| {
            let path = release_dir.join(kind.binary_name());
            if path.is_file() {
                Ok((kind, path))
            } else {
                Err(Error::Build(format!(
                    "expected binary {} missing after build",
                    path.display()
                )))
            }
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;

    Ok(BuildOutcome {
        toolchain: if compiled {
            Some(toolchain_info()?)
        } else {
            None
        },
        binaries,
        compiled,
    })
}

/// Official tool manifests ship no `[workspace]` table, so cargo's
/// workspace auto-discovery walks up and fails with "current package
/// believes it's in a workspace" whenever the install root happens to
/// sit inside another Cargo workspace. Appending an empty `[workspace]`
/// table makes the extracted crate its own workspace root; it changes
/// no tool semantics (verified against real archives, see
/// `docs/verification/ahc-real-archive.md`).
#[cfg(unix)]
fn ensure_standalone_workspace(crate_dir: &Path) -> Result<(), Error> {
    let manifest = crate_dir.join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest)?;
    let has_workspace = text
        .lines()
        .any(|line| line.trim_start().starts_with("[workspace"));
    if !has_workspace {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new().append(true).open(&manifest)?;
        file.write_all(b"\n[workspace]\n")?;
    }
    Ok(())
}

/// `cargo build --release` in `crate_dir` with the scrubbed environment.
/// Output appends to `log_path` and is tail-captured for error detail.
#[cfg(unix)]
fn run_cargo_build(crate_dir: &Path, log_path: &Path) -> Result<(), Error> {
    use std::io::Write as _;

    let mut command = Command::new("cargo");
    command
        .args(["build", "--release"])
        .current_dir(crate_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    ac_services::jobs::apply_scrubbed_environment(&mut command, &BTreeMap::new());

    let output = command
        .output()
        .map_err(|err| Error::Build(format!("failed to spawn cargo: {err}")))?;
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)?;
    let _ = log.write_all(&output.stdout);
    let _ = log.write_all(&output.stderr);

    if !output.status.success() {
        let tail = String::from_utf8_lossy(&output.stderr);
        let tail: String = tail
            .chars()
            .rev()
            .take(LOG_TAIL_CHARS)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        return Err(Error::Build(format!(
            "cargo build --release exited {:?}: {}",
            output.status.code(),
            tail.trim()
        )));
    }
    Ok(())
}

/// Captures `rustc --version` / `cargo --version` for provenance.
///
/// # Errors
///
/// Returns [`Error::Build`] when either tool cannot be run.
#[cfg(unix)]
pub fn toolchain_info() -> Result<ToolchainInfo, Error> {
    Ok(ToolchainInfo {
        rustc_version: tool_version("rustc")?,
        cargo_version: tool_version("cargo")?,
    })
}

#[cfg(unix)]
fn tool_version(program: &str) -> Result<String, Error> {
    let mut command = Command::new(program);
    command
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    ac_services::jobs::apply_scrubbed_environment(&mut command, &BTreeMap::new());
    let output = command
        .output()
        .map_err(|err| Error::Build(format!("failed to run {program} --version: {err}")))?;
    if !output.status.success() {
        return Err(Error::Build(format!(
            "{program} --version exited {:?}",
            output.status.code()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Non-unix stub: builds are unsupported, matching [`build_tools`].
///
/// # Errors
///
/// Always returns [`Error::UnsupportedPlatform`].
#[cfg(not(unix))]
pub fn toolchain_info() -> Result<ToolchainInfo, Error> {
    Err(Error::UnsupportedPlatform)
}

/// Probe deadline per tool binary.
#[cfg(unix)]
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(all(test, not(unix)))]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn non_unix_fails_closed() {
        #[cfg(not(unix))]
        {
            let layout = ArchiveLayout {
                crate_dir: PathBuf::from("/nonexistent"),
                bin_dir: None,
                tools: BTreeSet::from([ToolKind::Generator]),
                seeds_file: None,
                samples_dir: None,
                prebuilt: BTreeSet::new(),
            };
            let dir = tempfile::tempdir().expect("tempdir");
            assert!(matches!(
                build_tools(&layout, &dir.path().join("build.log"), false),
                Err(Error::UnsupportedPlatform)
            ));
        }
    }
}
