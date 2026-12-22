//! Contest-package `Cargo.toml` management (design doc §5.1).
//!
//! ac owns only the `[[bin]]` entries that map problem labels to
//! `src/<label>.rs`. Manifest edits go through `toml_edit`, so
//! comments, inline comments, quoting styles, and every unrelated
//! table survive byte-for-byte; unparseable TOML fails closed
//! instead of being scanned by guesswork. Targets are resolved
//! *back* from `path = "src/<label>.rs"`, so a user-renamed bin
//! keeps working, and duplicate path targets are an ambiguity
//! error — never a first-match guess.
//!
//! Cargo's own autodiscovery is respected: `src/main.rs`,
//! `src/lib.rs`, and `src/bin/<name>.rs` are targets cargo builds
//! without a `[[bin]]` entry, so labels that would collide with
//! them (`main`, `lib`, or a `src/bin/<label>.rs` already present)
//! are refused rather than renamed.
//!
//! Writes are atomic (sibling tmp + rename via
//! [`crate::state::atomic_write`]) and every mutation is planned
//! against the whole label set before anything is appended, so a
//! collision leaves the manifest untouched.

use std::fs;
use std::path::Path;

use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

use crate::error::{AppError, Result, io};
use crate::state::atomic_write;

use super::{CONTEST_GITIGNORE, ContestProject, is_contest_package, is_problem_dir, is_symlink};

/// One `[[bin]]` table's `name`/`path` pair.
#[derive(Clone, Debug, PartialEq, Eq)]
struct BinEntry {
    name: String,
    path: String,
}

/// A bin registration planned for one problem label.
#[derive(Clone, Debug)]
struct BinPlan {
    /// Problem label (`a`, `ex-1`, …).
    label: String,
    /// `cargo build --bin <name>` target name.
    name: String,
    /// `true` when an existing target already maps the path —
    /// nothing to append.
    registered: bool,
}

/// Ensures `dir` is a standalone contest package: creates the
/// directory, a generated `Cargo.toml` when absent (with an empty
/// `[workspace]` table so ancestor workspaces cannot absorb the
/// package), and `.gitignore` for `/target`. Existing manifests and
/// ignore files are never modified — callers must run
/// [`ensure_adoptable`] first so a foreign package is never adopted.
///
/// # Errors
///
/// I/O failures.
pub fn ensure_package(dir: &Path, contest: &str) -> Result<ContestProject> {
    fs::create_dir_all(dir).map_err(|e| io(dir, e))?;
    let manifest = dir.join("Cargo.toml");
    if !manifest.exists() {
        let package = package_name(contest);
        let text = format!(
            "[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n"
        );
        atomic_write(&manifest, text.as_bytes(), false)?;
    }
    let gitignore = dir.join(".gitignore");
    if !gitignore.exists() {
        fs::write(&gitignore, CONTEST_GITIGNORE).map_err(|e| io(&gitignore, e))?;
    }
    Ok(ContestProject {
        dir: dir.to_path_buf(),
        name: dir.file_name().map_or_else(
            || dir.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        ),
    })
}

/// Directory entries ac itself creates inside a contest package.
/// Anything else means the directory is a foreign project that must
/// not be adopted or modified.
fn is_ac_entry(path: &Path, file_type: fs::FileType) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    match name {
        // ac-managed files (a partial package may lack the manifest
        // or lockfile; both are fine to adopt).
        "Cargo.toml" | "Cargo.lock" | ".gitignore" => file_type.is_file(),
        // Cargo output and VCS metadata (worktrees use a `.git`
        // *file*, not a directory).
        "target" | ".git" => file_type.is_dir() || file_type.is_file(),
        // ac-managed source and case trees.
        "src" | "cases" => file_type.is_dir(),
        _ => is_problem_dir(path),
    }
}

/// Refuses to let `ac join` adopt `dir` when it exists, is non-empty,
/// and is not recognizably an ac contest package or ac skeleton.
///
/// Adoptable shapes:
///
/// - an existing contest package ([`is_contest_package`]);
/// - an empty directory;
/// - an ac skeleton: only `Cargo.toml`, `Cargo.lock`, `.gitignore`,
///   `target/`, `.git/`, and problem directories — and when a
///   `Cargo.toml` is present it must be valid TOML containing a
///   `[workspace]` table (the marker of an ac-generated package, so
///   an unrelated minimal Rust project is never absorbed).
///
/// # Errors
///
/// [`AppError::usage`] describing the foreign directory.
pub fn ensure_adoptable(dir: &Path) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    if is_contest_package(dir) {
        return Ok(());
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
        if !is_ac_entry(&path, entry.file_type().map_err(|e| io(&path, e))?) {
            return Err(foreign_package(dir));
        }
    }
    let manifest = dir.join("Cargo.toml");
    if manifest.is_file() {
        let text = fs::read_to_string(&manifest).map_err(|e| io(&manifest, e))?;
        let doc = parse_manifest(&text).map_err(|_| foreign_package(dir))?;
        if doc.get("workspace").is_none() {
            return Err(foreign_package(dir));
        }
    }
    Ok(())
}

fn foreign_package(dir: &Path) -> AppError {
    AppError::usage(format!(
        "`{}` exists and is not an ac contest package; move it aside or join from a different workspace root",
        dir.display()
    ))
}

/// Cargo package name for a contest id: `[a-z0-9_-]` kept, anything
/// else folded to `-`, leading non-letter prefixed with `contest-`.
fn package_name(contest: &str) -> String {
    let mut out = String::with_capacity(contest.len() + 8);
    for c in contest.trim().chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("contest");
    }
    if !out.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        out = format!("contest-{out}");
    }
    out
}

/// The `path` ac assigns to a problem label's solution target.
fn target_path(label: &str) -> String {
    format!("src/{label}.rs")
}

/// Labels cargo reserves through autodiscovery or target semantics:
/// `src/main.rs` is the package's default bin and `src/lib.rs` its
/// library root, so an explicit `[[bin]]` for either name/path pair
/// collides. ac refuses these labels instead of renaming.
fn check_reserved_label(label: &str) -> Result<()> {
    if matches!(label, "main" | "lib") {
        return Err(AppError::usage(format!(
            "problem label `{label}` collides with Cargo's `src/{label}.rs` convention; choose a different official label"
        )));
    }
    Ok(())
}

/// Filesystem autodiscovery collisions: `src/bin/<label>.rs` is a
/// bin cargo builds without any `[[bin]]` entry, so registering one
/// named `label` would produce a duplicate-target error at build
/// time. Checked against the real tree, not just the manifest.
fn check_autobin_collision(dir: &Path, label: &str) -> Result<()> {
    for autobin in [
        dir.join("src/bin").join(format!("{label}.rs")),
        dir.join("src/bin").join(label).join("main.rs"),
    ] {
        if autobin.is_file() {
            return Err(AppError::usage(format!(
                "`{}` is an autodiscovered Cargo bin; move or rename it before joining problem `{label}`",
                autobin.display()
            )));
        }
    }
    Ok(())
}

/// Normalizes a manifest `path` value for comparison: backslashes to
/// `/`, leading `./` stripped.
fn normalize_path(path: &str) -> String {
    let path = path.trim().replace('\\', "/");
    path.trim_start_matches("./").to_owned()
}

/// Parses manifest text as TOML. Invalid TOML is an error — ac
/// never edits a manifest it cannot fully understand.
fn parse_manifest(text: &str) -> Result<DocumentMut> {
    text.parse::<DocumentMut>()
        .map_err(|e| AppError::usage(format!("contest manifest is not valid TOML: {e}")))
}

/// `[[bin]]` entries with both `name` and `path` string values.
fn bin_entries(doc: &DocumentMut) -> Vec<BinEntry> {
    doc.get("bin")
        .and_then(Item::as_array_of_tables)
        .map(|aot| {
            aot.iter()
                .filter_map(|table| {
                    let name = table.get("name")?.as_str()?.to_owned();
                    let path = table.get("path")?.as_str()?.to_owned();
                    Some(BinEntry { name, path })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Plans bin registration for every `label`: existing path mappings
/// are reused (user-renamed bins keep working), missing ones are
/// planned as `name = label, path = "src/<label>.rs"`.
///
/// Fails before any write on: a *different* target already named
/// `label`, duplicate labels in `labels`, duplicate existing path
/// targets for the same `src/<label>.rs`, or a label Cargo reserves
/// (`main`/`lib`).
fn plan_bins(doc: &DocumentMut, labels: &[&str]) -> Result<Vec<BinPlan>> {
    let bins = bin_entries(doc);
    let mut plans = Vec::with_capacity(labels.len());
    for label in labels {
        check_reserved_label(label)?;
        let want = target_path(label);
        let path_matches: Vec<&BinEntry> = bins
            .iter()
            .filter(|b| normalize_path(&b.path) == want)
            .collect();
        match path_matches.as_slice() {
            [existing] => {
                plans.push(BinPlan {
                    label: (*label).to_owned(),
                    name: existing.name.clone(),
                    registered: true,
                });
                continue;
            }
            [] => {}
            _ => {
                return Err(AppError::usage(format!(
                    "contest manifest has {} [[bin]] targets for `{want}`; keep exactly one",
                    path_matches.len()
                )));
            }
        }
        if plans.iter().any(|p: &BinPlan| p.name == *label) || bins.iter().any(|b| b.name == *label)
        {
            return Err(AppError::usage(format!(
                "contest manifest already has [[bin]] `{label}` for a different path; rename it or the problem label `{label}`"
            )));
        }
        plans.push(BinPlan {
            label: (*label).to_owned(),
            name: (*label).to_owned(),
            registered: false,
        });
    }
    Ok(plans)
}

/// Appends the unregistered plans to `doc`'s `[[bin]]` array.
fn append_bins(doc: &mut DocumentMut, plans: &[BinPlan]) -> Result<()> {
    let pending: Vec<&BinPlan> = plans.iter().filter(|p| !p.registered).collect();
    if pending.is_empty() {
        return Ok(());
    }
    if doc.get("bin").is_none() {
        doc["bin"] = Item::ArrayOfTables(ArrayOfTables::new());
    }
    let aot = doc["bin"].as_array_of_tables_mut().ok_or_else(|| {
        AppError::usage("`bin` in contest manifest is not a [[bin]] array".to_owned())
    })?;
    for plan in pending {
        let mut table = Table::new();
        table["name"] = value(plan.name.as_str());
        table["path"] = value(target_path(&plan.label));
        aot.push(table);
    }
    Ok(())
}

/// Fail-closed bin resolution for execution: exactly one `[[bin]]`
/// target must map `src/<label>.rs`.
///
/// # Errors
///
/// Missing/unreadable/invalid manifest, no matching target
/// (re-run `ac join` to register), or ambiguous duplicate targets.
pub fn resolve_bin(dir: &Path, label: &str) -> Result<String> {
    let manifest = dir.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).map_err(|e| {
        io(
            &manifest,
            std::io::Error::new(e.kind(), format!("cannot read contest manifest: {e}")),
        )
    })?;
    let doc = parse_manifest(&text)?;
    let want = target_path(label);
    let matches: Vec<String> = bin_entries(&doc)
        .into_iter()
        .filter(|b| normalize_path(&b.path) == want)
        .map(|b| b.name)
        .collect();
    match matches.as_slice() {
        [name] => Ok(name.clone()),
        [] => Err(AppError::usage(format!(
            "no [[bin]] target for `{want}` in {}; run `ac join` for this problem to register it",
            manifest.display()
        ))),
        _ => Err(AppError::usage(format!(
            "contest manifest has {} [[bin]] targets for `{want}`; keep exactly one",
            matches.len()
        ))),
    }
}

/// Read-only counterpart of [`ensure_bins`] for pre-write
/// validation: plans registration for every `label` against the
/// current manifest. A missing manifest is fine (a fresh package
/// has nothing to collide with); invalid TOML or any collision is
/// an error.
///
/// # Errors
///
/// Unparseable manifest, name/path collisions.
pub fn check_bins(dir: &Path, labels: &[&str]) -> Result<()> {
    for label in labels {
        check_autobin_collision(dir, label)?;
    }
    let manifest = dir.join("Cargo.toml");
    let Ok(text) = fs::read_to_string(&manifest) else {
        return Ok(());
    };
    let doc = parse_manifest(&text)?;
    plan_bins(&doc, labels)?;
    Ok(())
}

/// Plans and appends every missing `[[bin]]`
/// target in one atomic manifest write. Returns the target names
/// parallel to `labels`.
///
/// # Errors
///
/// I/O failures, missing/unparseable manifest, name/path collisions.
pub fn ensure_bins(dir: &Path, labels: &[&str]) -> Result<Vec<String>> {
    for label in labels {
        check_autobin_collision(dir, label)?;
    }
    let manifest = dir.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).map_err(|e| {
        io(
            &manifest,
            std::io::Error::new(e.kind(), format!("cannot read contest manifest: {e}")),
        )
    })?;
    let mut doc = parse_manifest(&text)?;
    let plans = plan_bins(&doc, labels)?;
    let names: Vec<String> = plans.iter().map(|p| p.name.clone()).collect();
    append_bins(&mut doc, &plans)?;
    if plans.iter().any(|p| !p.registered) {
        atomic_write(&manifest, doc.to_string().as_bytes(), false)?;
    }
    Ok(names)
}

#[cfg(test)]
mod tests;
