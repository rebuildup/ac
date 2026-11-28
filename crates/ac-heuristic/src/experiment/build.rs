//! Solver build identity (H-04, issue #31).
//!
//! A trial's score is only meaningful together with *which binary*
//! produced it. [`SolverBuild`] is the caller-supplied description of a
//! solver build (the evaluation wiring compiles candidates elsewhere);
//! [`build_identity`] turns it plus the pinned source hash into a
//! deterministic [`BuildId`] and a [`SolverBuildPin`] for the
//! reproducibility manifest.
//!
//! The build id is content-derived: `sha256` over the canonical
//! `{source_sha256, toolchain, profile, flags, target}` tuple. Two builds
//! of identical inputs on identical toolchains get the same id, so the
//! id doubles as a cache/compare key; the binary's own SHA-256 is
//! recorded separately because linker output is not guaranteed
//! bit-reproducible.

use std::path::PathBuf;
use std::time::SystemTime;

use ac_services::files::{self, fingerprint_bytes};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::evaluation::Error;
use crate::ids::BuildId;
use crate::toolset::ToolchainInfo;

/// How a solver binary is produced from its source. `Auto` is a
/// request-side choice only — pins always record the resolved mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SolverBuildMode {
    /// `cargo build` when a Cargo package contains the source, direct
    /// `rustc` otherwise.
    #[default]
    Auto,
    /// `rustc` single-file compilation.
    Rustc,
    /// `cargo build` inside the source's package/workspace.
    Cargo,
}

/// Caller-supplied description of how a solver binary was produced.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SolverBuild {
    /// Solver executable evaluation runs.
    pub program: PathBuf,
    /// Toolchain that built the solver, when known.
    pub toolchain: Option<ToolchainInfo>,
    /// Build profile (`release`, `debug`, contest-specific names).
    pub profile: String,
    /// Extra build flags recorded verbatim (e.g. `-C target-cpu=native`).
    pub flags: Vec<String>,
    /// Compile strategy that produced the binary, when known. `None`
    /// marks externally supplied binaries whose provenance is opaque.
    #[serde(default)]
    pub mode: Option<SolverBuildMode>,
    /// When the build finished, when known.
    pub built_at: Option<SystemTime>,
}

/// Build identity pinned inside an [`ExperimentManifest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SolverBuildPin {
    /// Content-derived build identifier.
    pub build_id: BuildId,
    /// Solver executable path recorded at definition time.
    pub program: PathBuf,
    /// SHA-256 of the solver binary bytes at pin time.
    pub program_sha256: String,
    /// Byte length of the solver binary.
    pub program_byte_length: u64,
    /// Toolchain that produced the binary.
    pub toolchain: Option<ToolchainInfo>,
    /// Build profile.
    pub profile: String,
    /// Build flags.
    pub flags: Vec<String>,
    /// Compile strategy that produced the binary, when known.
    #[serde(default)]
    pub mode: Option<SolverBuildMode>,
    /// Build finish time, when known.
    pub built_at: Option<SystemTime>,
}

/// Computes the deterministic [`BuildId`] for a build of `source_sha256`.
#[must_use]
pub fn compute_build_id(
    source_sha256: &str,
    toolchain: Option<&ToolchainInfo>,
    profile: &str,
    flags: &[String],
    mode: Option<SolverBuildMode>,
) -> BuildId {
    let canonical = json!({
        "source_sha256": source_sha256,
        "toolchain": toolchain,
        "profile": profile,
        "flags": flags,
        "mode": mode,
        "target": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
    });
    let fingerprint = fingerprint_bytes(canonical.to_string().as_bytes());
    BuildId::new(format!("build-{}", &fingerprint.sha256[..16]))
}

/// Pins `build` against the candidate's `source_sha256`: fingerprints
/// the solver binary and derives the build identity.
///
/// # Errors
///
/// Returns [`Error::Io`] when the solver binary cannot be read.
pub fn build_identity(build: &SolverBuild, source_sha256: &str) -> Result<SolverBuildPin, Error> {
    let fingerprint = files::fingerprint_file(&build.program)?;
    Ok(SolverBuildPin {
        build_id: compute_build_id(
            source_sha256,
            build.toolchain.as_ref(),
            &build.profile,
            &build.flags,
            build.mode,
        ),
        program: build.program.clone(),
        program_sha256: fingerprint.sha256,
        program_byte_length: fingerprint.byte_length,
        toolchain: build.toolchain.clone(),
        profile: build.profile.clone(),
        flags: build.flags.clone(),
        mode: build.mode,
        built_at: build.built_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_id_is_deterministic_and_input_sensitive() {
        let toolchain = ToolchainInfo {
            rustc_version: "rustc 1.0.0".to_owned(),
            cargo_version: "cargo 1.0.0".to_owned(),
        };
        let base = compute_build_id("aa", Some(&toolchain), "release", &[], None);
        let same = compute_build_id("aa", Some(&toolchain), "release", &[], None);
        let diff_source = compute_build_id("bb", Some(&toolchain), "release", &[], None);
        let diff_flags =
            compute_build_id("aa", Some(&toolchain), "release", &["-O".to_owned()], None);
        let diff_mode = compute_build_id(
            "aa",
            Some(&toolchain),
            "release",
            &[],
            Some(SolverBuildMode::Rustc),
        );
        assert_eq!(base, same);
        assert_ne!(base, diff_source);
        assert_ne!(base, diff_flags);
        assert_ne!(base, diff_mode);
        assert!(base.as_str().starts_with("build-"));
    }
}
