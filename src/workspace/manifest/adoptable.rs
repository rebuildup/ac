//! Contest-package adoptability checks (design doc §5.6): decides
//! whether an existing directory may receive joined problems.
//!
//! Split from `manifest/mod.rs` for the 500-line cap. The rule is
//! fail-closed: a recognized contest package, an empty directory,
//! or an atc skeleton whose `src/`/`cases/` trees contain only
//! verified counterparts of recognized problems. Anything else —
//! foreign projects, workspaces with members, unverified source or
//! case files — is refused rather than silently adopted.

use std::fs;
use std::path::Path;

use toml_edit::Item;

use crate::error::{AppError, Result, io};

use crate::workspace::{is_contest_package, is_problem_dir, is_symlink, read_problem};

use super::parse_manifest;

/// Directory entries atc itself creates inside a contest package.
/// Anything else means the directory is a foreign project that must
/// not be adopted or modified. `src/` and `cases/` are verified
/// recursively: only `.rs` sources paired with a recognized
/// `cases/<label>/problem.json`, recognized problem directories,
/// and *empty* case slots may exist — an unverified counterpart is
/// never silently bound to an official task.
fn is_atc_entry(dir: &Path, path: &Path, file_type: fs::FileType) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    match name {
        // atc-managed files (a partial package may lack the manifest
        // or lockfile; both are fine to adopt).
        "Cargo.toml" | "Cargo.lock" | ".gitignore" => file_type.is_file(),
        // Cargo output and VCS metadata (worktrees use a `.git`
        // *file*, not a directory).
        "target" | ".git" => file_type.is_dir() || file_type.is_file(),
        // atc-managed source and case trees.
        "src" => file_type.is_dir() && src_tree_is_atc_owned(dir),
        "cases" => file_type.is_dir() && cases_tree_is_atc_owned(dir),
        _ => is_problem_dir(path),
    }
}

/// `cases/<label>/` is recognized when it holds a valid
/// `problem.json`; anything else is an unverified slot.
fn recognized_problem(case_dir: &Path) -> bool {
    is_problem_dir(case_dir) && read_problem(case_dir).is_ok()
}

/// Every `src/` entry must be a `<label>.rs` file whose label pairs
/// with a recognized problem — a lone solution file has no official
/// identity and must not be adopted.
fn src_tree_is_atc_owned(package: &Path) -> bool {
    let Ok(entries) = fs::read_dir(package.join("src")) else {
        return false;
    };
    entries.flatten().all(|entry| {
        let path = entry.path();
        if is_symlink(&path) {
            return false;
        }
        let Ok(file_type) = entry.file_type() else {
            return false;
        };
        if !file_type.is_file() {
            return false;
        }
        path.file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".rs"))
            .filter(|stem| !stem.is_empty() && !stem.contains('.'))
            .is_some_and(|stem| recognized_problem(&package.join("cases").join(stem)))
    })
}

/// Every `cases/` entry must be a recognized problem directory or
/// an empty slot atc may fill — pre-existing case content without
/// official metadata is unverified and refused.
fn cases_tree_is_atc_owned(package: &Path) -> bool {
    let Ok(entries) = fs::read_dir(package.join("cases")) else {
        return false;
    };
    entries.flatten().all(|entry| {
        let path = entry.path();
        if is_symlink(&path) {
            return false;
        }
        let Ok(file_type) = entry.file_type() else {
            return false;
        };
        if !file_type.is_dir() {
            return false;
        }
        if recognized_problem(&path) {
            return true;
        }
        fs::read_dir(&path).is_ok_and(|mut d| d.next().is_none())
    })
}

/// Manifest shape every adoptable package must carry: valid TOML
/// with a `[package]` table and a memberless `[workspace]` table —
/// the marker of an atc-generated package, so an unrelated project
/// or workspace is never absorbed. A recognized contest package is
/// checked too: a `[workspace]`-only virtual manifest plus a stray
/// `problem.json` satisfies `is_contest_package` but cannot host
/// the `[[bin]]` targets atc registers — Cargo rejects bins in a
/// virtual manifest.
fn check_atc_manifest(dir: &Path) -> Result<()> {
    let manifest = dir.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).map_err(|e| io(&manifest, e))?;
    let doc = parse_manifest(&text).map_err(|_| foreign_package(dir))?;
    if doc.get("package").and_then(Item::as_table_like).is_none() {
        return Err(foreign_package(dir));
    }
    let Some(workspace) = doc.get("workspace").and_then(Item::as_table_like) else {
        return Err(foreign_package(dir));
    };
    for key in ["members", "default-members"] {
        let occupied = workspace
            .get(key)
            .is_some_and(|item| item.as_array().is_none_or(|a| !a.is_empty()));
        if occupied {
            return Err(foreign_package(dir));
        }
    }
    Ok(())
}

/// Refuses to let `atc join` adopt `dir` when it exists, is non-empty,
/// and is not recognizably an atc contest package or atc skeleton.
///
/// Adoptable shapes:
///
/// - an existing contest package ([`is_contest_package`]) whose
///   manifest still carries the atc shape;
/// - an empty directory;
/// - an atc skeleton: only `Cargo.toml`, `Cargo.lock`, `.gitignore`,
///   `target/`, `.git/`, verified `src/`/`cases/` trees, and
///   recognized problem directories — and when a `Cargo.toml` is
///   present it must be valid TOML containing `[package]` plus a
///   `[workspace]` table with no members (the marker of an
///   atc-generated package, so an unrelated project or workspace is
///   never absorbed).
///
/// # Errors
///
/// [`AppError::usage`] describing the foreign directory.
pub fn ensure_adoptable(dir: &Path) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    if is_contest_package(dir) {
        return check_atc_manifest(dir);
    }
    let entries = fs::read_dir(dir)
        .map_err(|e| io(dir, e))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| io(dir, e))?;
    if entries.is_empty() {
        return Ok(());
    }
    for entry in &entries {
        let path = entry.path();
        // Never adopt or write through symlinked entries.
        if is_symlink(&path) {
            return Err(AppError::usage(format!(
                "`{}` is a symlink; refusing to adopt `{}`",
                path.display(),
                dir.display()
            )));
        }
        if !is_atc_entry(dir, &path, entry.file_type().map_err(|e| io(&path, e))?) {
            return Err(foreign_package(dir));
        }
    }
    if dir.join("Cargo.toml").is_file() {
        check_atc_manifest(dir)?;
    }
    Ok(())
}

fn foreign_package(dir: &Path) -> AppError {
    AppError::usage(format!(
        "`{}` exists and is not an atc contest package; move it aside or join from a different workspace root",
        dir.display()
    ))
}
