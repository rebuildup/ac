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
) -> BuildId {
    let canonical = json!({
        "source_sha256": source_sha256,
        "toolchain": toolchain,
        "profile": profile,
        "flags": flags,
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
        ),
        program: build.program.clone(),
        program_sha256: fingerprint.sha256,
        program_byte_length: fingerprint.byte_length,
        toolchain: build.toolchain.clone(),
        profile: build.profile.clone(),
        flags: build.flags.clone(),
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
        let a = compute_build_id("aa", Some(&toolchain), "release", &[]);
        let b = compute_build_id("aa", Some(&toolchain), "release", &[]);
        let c = compute_build_id("bb", Some(&toolchain), "release", &[]);
        let d = compute_build_id("aa", Some(&toolchain), "release", &["-O".to_owned()]);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
        assert!(a.as_str().starts_with("build-"));
    }
}
