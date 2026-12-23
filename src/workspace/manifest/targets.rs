//! `[[bin]]` target parsing, classification, and fail-closed
//! resolution for contest-package manifests.
//!
//! `path` values are interpreted with `std::path::Components` — the
//! same OS path semantics Cargo applies — so `src\a.rs` is a
//! different file on Unix and the same file on Windows. Names are
//! checked pairwise under ASCII case-fold because Cargo rejects
//! duplicate target names and artifact file names collide on
//! case-insensitive filesystems.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use toml_edit::{DocumentMut, Item, Table};

use crate::error::{AppError, Result, io};

use super::super::is_symlink;

/// One `[[bin]]` table's `name`/`path` pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BinEntry {
    pub name: String,
    pub path: String,
}

/// How a manifest `path` relates to the canonical target
/// `src/<label>.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BinPathClass {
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
pub(super) fn target_components(label: &str) -> [String; 2] {
    ["src".to_owned(), format!("{label}.rs")]
}

/// Classifies `path` against `want` using `std::path::Components` —
/// the same interpretation Cargo applies. `.` components are the
/// same file everywhere and fold away; absolute paths, prefixes,
/// roots, and `..` never match; every other spelling must equal the
/// target component-for-component.
pub(super) fn classify_bin_path(path: &str, want: &[String]) -> BinPathClass {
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
///
/// Contract: every `[[bin]]` in a contest manifest must carry an
/// explicit string `path`. Cargo accepts a name-only `[[bin]]` and
/// infers the source path (`src/bin/<name>.rs`, `src/main.rs`), but
/// ac does not reproduce that inference — silently skipping the
/// entry could hide a target collision, and guessing the inferred
/// path could misclassify it. Such manifests fail closed; restore
/// an explicit `path` (ac always writes one). A `bin` key of any
/// other shape — a plain table, a string — is malformed for the
/// same reason.
pub(super) fn bin_entries(doc: &DocumentMut) -> Result<Vec<BinEntry>> {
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
        "`[[bin]]` target `{}` in contest manifest lacks a string `name` or `path`; every bin target needs an explicit `path`",
        table
            .get("name")
            .and_then(Item::as_str)
            .unwrap_or("<unnamed>")
    ))
}

/// Cargo target names accept ASCII alphanumerics plus `-`/`_`.
pub(super) fn check_bin_name(name: &str) -> Result<()> {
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

/// Effective `[[bin]]` target names must be pairwise distinct under
/// ASCII case-fold across the whole manifest: Cargo rejects
/// duplicate target names outright, and artifact file names collide
/// on case-insensitive filesystems. `planned` carries names ac is
/// about to register that are not yet present in `bins`; names
/// already in `bins` — including user-renamed adopted targets — are
/// checked as-is, so a collision the per-label checks cannot see
/// (two entries sharing one real name) still fails closed.
pub(super) fn check_unique_target_names(bins: &[BinEntry], planned: &[&str]) -> Result<()> {
    let mut seen = HashSet::with_capacity(bins.len() + planned.len());
    for name in bins
        .iter()
        .map(|b| b.name.as_str())
        .chain(planned.iter().copied())
    {
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(AppError::usage(format!(
                "contest manifest has duplicate [[bin]] target name `{name}`; Cargo target names must be unique (case-insensitive)"
            )));
        }
    }
    Ok(())
}

/// Fail-closed bin resolution for execution: exactly one `[[bin]]`
/// target must map `src/<label>.rs`, and its real target name must
/// not collide (case-insensitively) with any other entry — the same
/// uniqueness rule `plan_bins` enforces on registration.
///
/// # Errors
///
/// Missing/unreadable/invalid manifest, no matching target
/// (re-run `ac join` to register), ambiguous duplicate targets, or
/// a duplicate effective target name.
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
    let entries = bin_entries(&doc)?;
    let matches: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, b)| classify_bin_path(&b.path, &want) == BinPathClass::Target)
        .map(|(i, _)| i)
        .collect();
    match matches.as_slice() {
        [i] => {
            // The resolved target's real name must be unique just
            // like in `plan_bins`: a second entry reusing it would
            // be a duplicate Cargo target the path match cannot see.
            let name = &entries[*i].name;
            if entries
                .iter()
                .enumerate()
                .any(|(j, b)| j != *i && b.name.eq_ignore_ascii_case(name))
            {
                return Err(AppError::usage(format!(
                    "contest manifest has another [[bin]] target named `{name}`; Cargo target names must be unique (case-insensitive)"
                )));
            }
            Ok(name.clone())
        }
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
