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

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

use crate::error::{AppError, Result, io};
use crate::state::atomic_write;

use super::{CONTEST_GITIGNORE, ContestProject, is_symlink};

mod adoptable;
pub use adoptable::ensure_adoptable;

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

/// How a manifest `path` relates to the canonical target
/// `src/<label>.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BinPathClass {
    /// Exactly `src/<label>.rs` under the platform's own `Path`
    /// semantics — the file Cargo will actually build.
    Target,
    /// Differs from the target only by ASCII case: the same file on
    /// case-insensitive filesystems, a collision worth refusing.
    CaseVariant,
    /// Anything else: absolute/root/prefix paths, `..` components,
    /// trailing whitespace, or a genuinely different file. Never
    /// folded into the target — `src\a.rs` is a different file on
    /// Unix and the same file on Windows, exactly as Cargo resolves
    /// it.
    Foreign,
}

/// The component list a `[[bin]]` `path` must equal to name the
/// problem's source file.
fn target_components(label: &str) -> [String; 2] {
    ["src".to_owned(), format!("{label}.rs")]
}

/// Classifies `path` against `want` using `std::path::Components` —
/// the same interpretation Cargo applies. `.` components are the
/// same file everywhere and fold away; absolute paths, prefixes,
/// roots, and `..` never match; every other spelling must equal the
/// target component-for-component.
fn classify_bin_path(path: &str, want: &[String]) -> BinPathClass {
    let p = Path::new(path);
    if p.is_absolute() {
        return BinPathClass::Foreign;
    }
    let mut comps = Vec::with_capacity(want.len());
    for component in p.components() {
        match component {
            std::path::Component::Normal(part) => {
                comps.push(part.to_string_lossy().into_owned());
            }
            std::path::Component::CurDir => {}
            _ => return BinPathClass::Foreign,
        }
    }
    if comps.len() != want.len() {
        return BinPathClass::Foreign;
    }
    if comps.iter().zip(want).all(|(a, b)| a == b) {
        BinPathClass::Target
    } else if comps
        .iter()
        .zip(want)
        .all(|(a, b)| a.eq_ignore_ascii_case(b))
    {
        BinPathClass::CaseVariant
    } else {
        BinPathClass::Foreign
    }
}

/// Parses manifest text as TOML. Invalid TOML is an error — ac
/// never edits a manifest it cannot fully understand.
pub(super) fn parse_manifest(text: &str) -> Result<DocumentMut> {
    text.parse::<DocumentMut>()
        .map_err(|e| AppError::usage(format!("contest manifest is not valid TOML: {e}")))
}

/// `[[bin]]` entries with both `name` and `path` string values.
/// A `bin` key of any other shape — a plain table, a string, or a
/// `[[bin]]` missing either field — is malformed: silently dropping
/// it would hide a target collision, so it fails closed.
fn bin_entries(doc: &DocumentMut) -> Result<Vec<BinEntry>> {
    let Some(item) = doc.get("bin") else {
        return Ok(Vec::new());
    };
    let aot = item.as_array_of_tables().ok_or_else(|| {
        AppError::usage("`bin` in contest manifest is not a [[bin]] array".to_owned())
    })?;
    aot.iter()
        .map(|table| {
            let name = table
                .get("name")
                .and_then(Item::as_str)
                .ok_or_else(|| malformed_bin(table))?;
            let path = table
                .get("path")
                .and_then(Item::as_str)
                .ok_or_else(|| malformed_bin(table))?;
            Ok(BinEntry {
                name: name.to_owned(),
                path: path.to_owned(),
            })
        })
        .collect()
}

fn malformed_bin(table: &Table) -> AppError {
    AppError::usage(format!(
        "`[[bin]]` target `{}` in contest manifest lacks a string `name` or `path`",
        table
            .get("name")
            .and_then(Item::as_str)
            .unwrap_or("<unnamed>")
    ))
}

/// Cargo target names accept ASCII alphanumerics plus `-`/`_`.
fn check_bin_name(name: &str) -> Result<()> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(AppError::usage(format!(
            "`{name}` is not a valid Cargo target name"
        )));
    }
    Ok(())
}

/// Plans bin registration for every `label`: existing path mappings
/// are reused (user-renamed bins keep working), missing ones are
/// planned as `name = label, path = "src/<label>.rs"`.
///
/// Fails before any write on: duplicate labels, a *different* target
/// already named `label` (case-insensitively — artifact names
/// collide on case-insensitive filesystems), duplicate existing
/// path targets for the same `src/<label>.rs`, a case-variant of
/// that path, or a label Cargo reserves (`main`/`lib`).
fn plan_bins(doc: &DocumentMut, labels: &[&str]) -> Result<Vec<BinPlan>> {
    let bins = bin_entries(doc)?;
    let mut seen = HashSet::with_capacity(labels.len());
    let mut plans = Vec::with_capacity(labels.len());
    for label in labels {
        check_reserved_label(label)?;
        check_bin_name(label)?;
        if !seen.insert(*label) {
            return Err(AppError::usage(format!(
                "problem label `{label}` is registered twice"
            )));
        }
        let want = target_components(label);
        let mut adopted: Option<usize> = None;
        let mut targets = 0usize;
        let mut case_variant = false;
        for (i, b) in bins.iter().enumerate() {
            match classify_bin_path(&b.path, &want) {
                BinPathClass::Target => {
                    targets += 1;
                    adopted = Some(i);
                }
                BinPathClass::CaseVariant => case_variant = true,
                BinPathClass::Foreign => {}
            }
        }
        if targets > 1 {
            return Err(AppError::usage(format!(
                "contest manifest has {targets} [[bin]] targets for `src/{label}.rs`; keep exactly one"
            )));
        }
        if case_variant {
            return Err(AppError::usage(format!(
                "contest manifest has a [[bin]] path differing from `src/{label}.rs` only by case; resolve the collision first"
            )));
        }
        // A *different* target already named `label` collides with
        // the adopted entry's artifact name — checked even when a
        // path match exists so the early adopt branch cannot miss it.
        if bins
            .iter()
            .enumerate()
            .any(|(i, b)| Some(i) != adopted && b.name.eq_ignore_ascii_case(label))
        {
            return Err(AppError::usage(format!(
                "contest manifest already has [[bin]] `{label}` for a different path; rename it or the problem label `{label}`"
            )));
        }
        match adopted {
            Some(i) => plans.push(BinPlan {
                label: (*label).to_owned(),
                name: bins[i].name.clone(),
                registered: true,
            }),
            None => plans.push(BinPlan {
                label: (*label).to_owned(),
                name: (*label).to_owned(),
                registered: false,
            }),
        }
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
    if is_symlink(&manifest) {
        return Err(AppError::usage(format!(
            "`{}` is a symlink/junction; refusing to read through it",
            manifest.display()
        )));
    }
    let text = fs::read_to_string(&manifest).map_err(|e| {
        io(
            &manifest,
            std::io::Error::new(e.kind(), format!("cannot read contest manifest: {e}")),
        )
    })?;
    let doc = parse_manifest(&text)?;
    let want = target_components(label);
    let matches: Vec<String> = bin_entries(&doc)?
        .into_iter()
        .filter(|b| classify_bin_path(&b.path, &want) == BinPathClass::Target)
        .map(|b| b.name)
        .collect();
    match matches.as_slice() {
        [name] => Ok(name.clone()),
        [] => Err(AppError::usage(format!(
            "no [[bin]] target for `src/{label}.rs` in {}; run `ac join` for this problem to register it",
            manifest.display()
        ))),
        _ => Err(AppError::usage(format!(
            "contest manifest has {} [[bin]] targets for `src/{label}.rs`; keep exactly one",
            matches.len()
        ))),
    }
}

/// Loads `dir/Cargo.toml`, distinguishing *absent* (`Ok(None)`)
/// from every failure (`Err`): unreadable, a non-file, a
/// symlink/junction, or invalid TOML. Phase-1 preflight must never
/// mistake a read error for a missing manifest.
fn load_manifest(dir: &Path) -> Result<Option<(PathBuf, DocumentMut)>> {
    let manifest = dir.join("Cargo.toml");
    let meta = match fs::symlink_metadata(&manifest) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io(&manifest, e)),
    };
    if is_symlink(&manifest) {
        return Err(AppError::usage(format!(
            "`{}` is a symlink/junction; refusing to read through it",
            manifest.display()
        )));
    }
    if !meta.is_file() {
        return Err(AppError::usage(format!(
            "`{}` is not a regular manifest file",
            manifest.display()
        )));
    }
    let text = fs::read_to_string(&manifest).map_err(|e| io(&manifest, e))?;
    Ok(Some((manifest, parse_manifest(&text)?)))
}

/// Read-only counterpart of [`ensure_bins`] for pre-write
/// validation: plans registration for every `label` against the
/// current manifest. Label checks (reserved names, autodiscovery
/// collisions, target-name validity) run even when the manifest is
/// absent — a fresh package must not defer a known conflict to
/// Phase 2. A missing manifest is fine (a fresh package has nothing
/// to collide with); unreadable, linked, non-file, unparseable, or
/// unwritable manifests and any collision are errors.
///
/// # Errors
///
/// Unreadable/invalid/unwritable manifest, name/path collisions.
pub fn check_bins(dir: &Path, labels: &[&str]) -> Result<()> {
    for label in labels {
        check_reserved_label(label)?;
        check_bin_name(label)?;
        check_autobin_collision(dir, label)?;
    }
    let Some((manifest, doc)) = load_manifest(dir)? else {
        return Ok(());
    };
    if fs::metadata(&manifest).map_or(true, |m| m.permissions().readonly()) {
        return Err(AppError::usage(format!(
            "contest manifest `{}` is not writable",
            manifest.display()
        )));
    }
    plan_bins(&doc, labels)?;
    Ok(())
}

/// Plans and appends every missing `[[bin]]`
/// target in one atomic manifest write. Returns the target names
/// parallel to `labels`.
///
/// # Errors
///
/// I/O failures, missing/unreadable/linked/unparseable manifest,
/// name/path collisions.
pub fn ensure_bins(dir: &Path, labels: &[&str]) -> Result<Vec<String>> {
    for label in labels {
        check_autobin_collision(dir, label)?;
    }
    let Some((manifest, mut doc)) = load_manifest(dir)? else {
        return Err(AppError::usage(format!(
            "contest manifest `{}` is missing; re-run `ac join`",
            dir.join("Cargo.toml").display()
        )));
    };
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
