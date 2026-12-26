//! Explicit preparation shared by the CLI and TUI.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use serde::Serialize;

use crate::config::{cargo_profile, load_config};
use crate::error::{AppError, Result, io};
use crate::workspace::scope::{require_root, scope_here, select_problem};
use crate::workspace::{Scope, ScopeKind};

use super::build::{DependencyArtifacts, build_bin, build_problem, cargo_output};
use super::engine::millis;
use super::preparation_cache::{Destination, Preparation};

#[derive(Debug, Serialize)]
pub(crate) struct Prepared {
    pub target: String,
    pub profile: Option<String>,
    pub dependencies_only: bool,
    pub elapsed_ms: u64,
    artifacts: Option<DependencyArtifacts>,
    note: Option<String>,
}

impl std::fmt::Display for Prepared {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(profile) = &self.profile {
            if let Some(artifacts) = self.artifacts {
                write!(
                    out,
                    "prepared {} ({profile}) in {} ms · Cargo fresh {} · rebuilt {}",
                    self.target, self.elapsed_ms, artifacts.fresh, artifacts.rebuilt
                )?;
            } else {
                write!(
                    out,
                    "prepared {} ({profile}) in {} ms",
                    self.target, self.elapsed_ms
                )?;
            }
        } else {
            write!(
                out,
                "fetched dependencies for {} in {} ms",
                self.target, self.elapsed_ms
            )?;
        }
        if let Some(note) = &self.note {
            write!(out, " · {note}")?;
        }
        Ok(())
    }
}

pub(crate) fn run(selector: Option<&str>, dependencies_only: bool, json: bool) -> Result<()> {
    let root = require_root()?;
    let scope = scope_here(&root)?;
    let prepared = prepare(&scope, selector, dependencies_only)?;
    crate::commands::emit(json, &serde_json::json!(prepared), || {
        println!("{prepared}");
    });
    Ok(())
}

/// A selected solution uses the exact same Cargo build as a test.
/// Dependency preparation can also compile a dedicated Cargo template
/// before any contest has been joined.
pub(crate) fn prepare(
    scope: &Scope,
    selector: Option<&str>,
    dependencies_only: bool,
) -> Result<Prepared> {
    let started = Instant::now();
    let config = load_config(&scope.root);
    let profile = cargo_profile(&config.build_profile);
    if !dependencies_only {
        let problem = select_problem(scope, selector)?;
        let built = build_problem(&scope.root, &problem, profile)?;
        return Ok(Prepared {
            target: problem.display(),
            profile: Some(profile.to_owned()),
            dependencies_only,
            elapsed_ms: millis(started.elapsed()),
            artifacts: None,
            note: built.preparation_note,
        });
    }

    if selector.is_none() && matches!(scope.kind, ScopeKind::Collection) {
        return prepare_collection(&scope.root, profile, started);
    }

    let dir = if let Some(selector) = selector {
        select_problem(scope, Some(selector))?.package
    } else {
        match &scope.kind {
            ScopeKind::Collection => unreachable!("handled collection preparation"),
            ScopeKind::Contest(contest) | ScopeKind::Problem { contest, .. } => contest.dir.clone(),
        }
    };
    let manifest = dir.join("Cargo.toml");
    scope.root.check_state_path(&manifest)?;
    if !manifest.is_file() {
        return Err(AppError::usage(
            "no Cargo.toml here; specify a joined problem or run dependency preparation from the workspace root",
        ));
    }
    fetch(&dir, dir.display().to_string(), false, started, None)
}

fn prepare_collection(
    root: &crate::state::WorkspaceRoot,
    profile: &str,
    started: Instant,
) -> Result<Prepared> {
    let (env, description) = crate::rust_env::for_preparation(root)?;
    let cache = root.atc_dir().join("cache");
    root.check_state_path(&cache)?;
    fs::create_dir_all(&cache).map_err(|error| io(&cache, error))?;
    let staging = tempfile::Builder::new()
        .prefix("prepare-")
        .tempdir_in(&cache)
        .map_err(|error| io(&cache, error))?;
    let dir = staging.path().join("package");
    env.create(&dir)?;
    let src = dir.join("src");
    fs::create_dir(&src).map_err(|error| io(&src, error))?;
    let main = src.join("main.rs");
    fs::write(&main, b"fn main() {}\n").map_err(|error| io(&main, error))?;
    crate::commands::doctor::check_rust_override(&dir)?;
    let destination = Destination::inspect(root, &dir, true)?;
    if destination.outputs_into(staging.path()) {
        return fetch(
            &dir,
            description,
            true,
            started,
            Some("Cargo output is inside the temporary package; compilation would not survive preparation".to_owned()),
        );
    }
    let built = build_bin(
        root,
        &dir,
        profile,
        "atc-preparation",
        destination.target_override(),
        true,
    )?;
    Preparation::save(root, &dir, profile, destination)?;
    Ok(Prepared {
        target: format!("competition dependencies for {description}"),
        profile: Some(profile.to_owned()),
        dependencies_only: true,
        elapsed_ms: millis(started.elapsed()),
        artifacts: Some(built.dependencies),
        note: None,
    })
}

fn fetch(
    dir: &Path,
    target: String,
    locked: bool,
    started: Instant,
    note: Option<String>,
) -> Result<Prepared> {
    let mut command = Command::new("cargo");
    command.arg("fetch").current_dir(dir);
    if locked {
        command.arg("--locked");
    }
    let output = cargo_output(&mut command)?;
    if !output.status.success() {
        let diagnostic = super::report::cargo_diagnostic(&output.stdout, &output.stderr);
        return Err(AppError::env(format!(
            "cargo fetch failed for {}\n{diagnostic}",
            dir.display()
        )));
    }
    Ok(Prepared {
        target,
        profile: None,
        dependencies_only: true,
        elapsed_ms: millis(started.elapsed()),
        artifacts: None,
        note,
    })
}
