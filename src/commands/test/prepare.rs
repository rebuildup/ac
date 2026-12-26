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

use super::build::{build_bin, build_problem, cargo_output};
use super::engine::millis;

#[derive(Debug, Serialize)]
pub(crate) struct Prepared {
    pub target: String,
    pub profile: Option<String>,
    pub dependencies_only: bool,
    pub elapsed_ms: u64,
}

impl std::fmt::Display for Prepared {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(profile) = &self.profile {
            let target = if self.dependencies_only {
                "competition dependencies"
            } else {
                &self.target
            };
            write!(
                out,
                "prepared {} ({profile}) in {} ms",
                target, self.elapsed_ms
            )
        } else {
            write!(
                out,
                "fetched dependencies for {} in {} ms",
                self.target, self.elapsed_ms
            )
        }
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
        build_problem(&scope.root, &problem, profile)?;
        return Ok(Prepared {
            target: problem.display(),
            profile: Some(profile.to_owned()),
            dependencies_only,
            elapsed_ms: millis(started.elapsed()),
        });
    }

    let template = scope.root.atc_dir().join("prepare");
    let template_manifest = template.join("Cargo.toml");
    if selector.is_none() && matches!(scope.kind, ScopeKind::Collection) {
        scope.root.check_state_path(&template_manifest)?;
        if template_manifest.is_file() {
            build_bin(&scope.root, &template, profile, "atc-prepare")?;
            return Ok(Prepared {
                target: template.display().to_string(),
                profile: Some(profile.to_owned()),
                dependencies_only,
                elapsed_ms: millis(started.elapsed()),
            });
        }
    }

    let dir = if let Some(selector) = selector {
        select_problem(scope, Some(selector))?.package
    } else {
        match &scope.kind {
            ScopeKind::Collection => scope.root.root.clone(),
            ScopeKind::Contest(contest) | ScopeKind::Problem { contest, .. } => contest.dir.clone(),
        }
    };
    let manifest = dir.join("Cargo.toml");
    scope.root.check_state_path(&manifest)?;
    if !manifest.is_file() {
        if selector.is_none() && matches!(scope.kind, ScopeKind::Collection) {
            return fetch_official(&scope.root, started);
        }
        return Err(AppError::usage(
            "no Cargo.toml here; specify a joined problem or run dependency preparation from the workspace root",
        ));
    }
    fetch(&dir, dir.display().to_string(), false, started)
}

fn fetch_official(root: &crate::state::WorkspaceRoot, started: Instant) -> Result<Prepared> {
    let (env, description) = crate::rust_env::for_preparation(root)?;
    let cache = root.atc_dir().join("cache");
    root.check_state_path(&cache)?;
    fs::create_dir_all(&cache).map_err(|error| io(&cache, error))?;
    let staging = tempfile::Builder::new()
        .prefix("prepare-")
        .tempdir_in(&cache)
        .map_err(|error| io(&cache, error))?;
    let dir = staging.path().join("package");
    env.create(&dir, "atc-preparation")?;
    let src = dir.join("src");
    fs::create_dir(&src).map_err(|error| io(&src, error))?;
    let main = src.join("main.rs");
    fs::write(&main, b"fn main() {}\n").map_err(|error| io(&main, error))?;
    fetch(&dir, description, true, started)
}

fn fetch(dir: &Path, target: String, locked: bool, started: Instant) -> Result<Prepared> {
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
    })
}
