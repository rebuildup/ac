//! Match explicit dependency preparation to Cargo's active output directories.

use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use toml_edit::Item;

use crate::error::{AppError, Result, io};
use crate::state::{WorkspaceRoot, atomic_write};
use crate::workspace::cargo_config;

use super::build::{DependencyArtifacts, cargo_output};
use super::report::cargo_diagnostic;

const RECEIPT: &str = "cache/dependency-preparation.json";

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Preparation {
    profile: String,
    toolchain: Option<String>,
    destination: Destination,
}

impl Preparation {
    pub(super) fn read(root: &WorkspaceRoot) -> Result<Option<Self>> {
        let path = root.atc_dir().join(RECEIPT);
        root.check_state_path(&path)?;
        let invalid = || {
            AppError::usage("invalid dependency preparation record; rerun dependency preparation")
        };
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() && metadata.len() <= 16_384 => (),
            Ok(_) => return Err(invalid()),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(io(&path, err)),
        }
        let bytes = fs::read(&path).map_err(|err| io(&path, err))?;
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| invalid())
    }

    pub(super) fn save(
        root: &WorkspaceRoot,
        dir: &Path,
        profile: &str,
        destination: Destination,
    ) -> Result<()> {
        let path = root.atc_dir().join(RECEIPT);
        root.check_state_path(&path)?;
        let receipt = Self {
            profile: profile.to_owned(),
            toolchain: toolchain(dir),
            destination,
        };
        let bytes = serde_json::to_vec(&receipt)
            .map_err(|err| AppError::env(format!("cannot record dependency preparation: {err}")))?;
        atomic_write(&path, &bytes, false)
    }

    pub(super) fn for_test(&self, root: &WorkspaceRoot, dir: &Path) -> Result<Destination> {
        Destination::inspect(root, dir, self.destination.shared_default)
    }

    pub(super) fn mismatch(
        &self,
        dir: &Path,
        profile: &str,
        active: &Destination,
        artifacts: DependencyArtifacts,
    ) -> Option<String> {
        if profile != self.profile {
            return Some(format!(
                "prepared profile {}; Cargo selected {profile}",
                self.profile
            ));
        }
        if toolchain(dir) != self.toolchain {
            return Some(
                "the contest selects a different Rust toolchain than preparation".to_owned(),
            );
        }
        if !same_path(&active.target, &self.destination.target)
            || !same_path(&active.intermediates, &self.destination.intermediates)
        {
            return Some(
                "Cargo selected a different target or build directory than preparation".to_owned(),
            );
        }
        (artifacts.rebuilt > 0).then(|| {
            format!(
                "Cargo had no fresh artifact for {} dependency build unit(s) with the active compiler, target, features and lockfile",
                artifacts.rebuilt
            )
        })
    }
}

fn toolchain(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join("rust-toolchain.toml"))
        .ok()
        .map(|text| text.replace("\r\n", "\n"))
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Destination {
    target: PathBuf,
    intermediates: PathBuf,
    shared_default: bool,
}

#[derive(Deserialize)]
struct CargoMetadata {
    target_directory: PathBuf,
    build_directory: Option<PathBuf>,
}

impl Destination {
    pub(super) fn inspect(root: &WorkspaceRoot, dir: &Path, allow_shared: bool) -> Result<Self> {
        let output = cargo_output(
            Command::new("cargo")
                .args(["metadata", "--no-deps", "--format-version", "1"])
                .current_dir(dir),
        )?;
        if !output.status.success() {
            let diagnostic = cargo_diagnostic(&output.stdout, &output.stderr);
            return Err(AppError::env(format!(
                "cannot inspect Cargo output directories\n{diagnostic}"
            )));
        }
        let metadata: CargoMetadata = serde_json::from_slice(&output.stdout).map_err(|err| {
            AppError::env(format!(
                "Cargo metadata did not report output directories: {err}"
            ))
        })?;
        let target = metadata.target_directory;
        let defaults = allow_shared && same_path(&target, &dir.join("target"));
        let explicit = if defaults {
            explicit_directories(dir)?
        } else {
            ExplicitDirectories::default()
        };
        let shared_default = defaults && !explicit.target;
        let intermediate_follows_target = metadata.build_directory.is_none()
            || (!explicit.intermediates
                && metadata
                    .build_directory
                    .as_ref()
                    .is_some_and(|path| same_path(path, &target)));
        let target = if shared_default {
            let shared = root.atc_dir().join("cache/dependency-target");
            root.check_state_path(&shared)?;
            shared
        } else {
            target
        };
        let intermediates = if intermediate_follows_target {
            target.clone()
        } else {
            metadata.build_directory.unwrap_or_else(|| target.clone())
        };
        Ok(Self {
            target,
            intermediates,
            shared_default,
        })
    }

    pub(super) fn target_override(&self) -> Option<&Path> {
        self.shared_default.then_some(self.target.as_path())
    }

    pub(super) fn outputs_into(&self, staging: &Path) -> bool {
        self.target.starts_with(staging) || self.intermediates.starts_with(staging)
    }
}

#[derive(Default)]
struct ExplicitDirectories {
    target: bool,
    intermediates: bool,
}

fn explicit_directories(dir: &Path) -> Result<ExplicitDirectories> {
    let mut explicit = ExplicitDirectories {
        target: ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"]
            .into_iter()
            .any(|name| env::var_os(name).is_some()),
        intermediates: env::var_os("CARGO_BUILD_BUILD_DIR").is_some(),
    };
    cargo_config::visit(dir, |_, doc| {
        // Cargo already resolved includes in metadata. If an included
        // value happens to point to the package default, preserve it.
        if doc.get("include").is_some() {
            explicit.target = true;
            explicit.intermediates = true;
        }
        if let Some(build) = doc.get("build").and_then(Item::as_table_like) {
            explicit.target |= build.contains_key("target-dir");
            explicit.intermediates |= build.contains_key("build-dir");
        }
        Ok(())
    })?;
    Ok(explicit)
}

fn same_path(first: &Path, second: &Path) -> bool {
    first == second
        || first
            .canonicalize()
            .ok()
            .zip(second.canonicalize().ok())
            .is_some_and(|(first, second)| first == second)
}
