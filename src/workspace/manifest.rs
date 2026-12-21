//! Contest-package `Cargo.toml` management (design doc §5.1).
//!
//! ac owns only the `[[bin]]` entries that map problem labels to
//! `<label>/main.rs`. Manifest edits are append-only and idempotent:
//! user dependencies, comments, settings, and custom targets are
//! preserved byte-for-byte, and uninterpretable collisions (a
//! different target already named `label`, duplicate names) fail
//! loudly instead of guessing. Targets are also resolved *back* from
//! `path = "<label>/main.rs"`, so a user-renamed bin keeps working.
//!
//! The TOML surface ac touches is deliberately tiny — `[[bin]]`
//! table headers plus `name`/`path` string keys — so a small scanner
//! replaces a TOML dependency.

use std::fs;
use std::path::Path;

use crate::error::{AppError, Result, io};

use super::{CONTEST_GITIGNORE, ContestProject};

/// One `[[bin]]` table's `name`/`path` pair.
#[derive(Clone, Debug, PartialEq, Eq)]
struct BinEntry {
    name: String,
    path: String,
}

/// Ensures `dir` is a standalone contest package: creates the
/// directory, a generated `Cargo.toml` when absent (with an empty
/// `[workspace]` table so ancestor workspaces cannot absorb the
/// package), and `.gitignore` for `/target`. Existing manifests and
/// ignore files are never modified.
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
        fs::write(&manifest, text).map_err(|e| io(&manifest, e))?;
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
    format!("{label}/main.rs")
}

/// Normalizes a manifest `path` value for comparison: backslashes to
/// `/`, leading `./` stripped.
fn normalize_path(path: &str) -> String {
    let path = path.trim().replace('\\', "/");
    path.trim_start_matches("./").to_owned()
}

/// Parses `[[bin]]` tables out of manifest text. Only `name`/`path`
/// string keys inside `[[bin]]` sections are read; every other table
/// is skipped.
fn parse_bins(text: &str) -> Vec<BinEntry> {
    let mut bins = Vec::new();
    let mut current: Option<BinEntry> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if let Some(entry) = current.take() {
                bins.push(entry);
            }
            current = is_bin_header(trimmed).then(|| BinEntry {
                name: String::new(),
                path: String::new(),
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let value = unquote(value.trim());
        match key.trim() {
            "name" => entry.name = value,
            "path" => entry.path = value,
            _ => {}
        }
    }
    if let Some(entry) = current {
        bins.push(entry);
    }
    bins.into_iter()
        .filter(|b| !b.name.is_empty() || !b.path.is_empty())
        .collect()
}

/// `true` for a `[[bin]]` (or `[[ bin ]]`) table header; `[dependencies]`
/// and friends return `false`.
fn is_bin_header(trimmed: &str) -> bool {
    trimmed
        .strip_prefix("[[")
        .and_then(|rest| rest.strip_suffix("]]"))
        .is_some_and(|inner| inner.trim() == "bin")
}

/// Strips one layer of `'…'` or `"…"` quoting; returns the inner text
/// (escape handling is unnecessary for target names/paths).
fn unquote(value: &str) -> String {
    if value.len() >= 2 {
        let bytes = value.as_bytes();
        let (first, last) = (bytes[0], bytes[value.len() - 1]);
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return value[1..value.len() - 1].to_owned();
        }
    }
    value.to_owned()
}

/// Reads `<dir>/Cargo.toml` and returns the bin target name whose
/// `path` is `<label>/main.rs`. `None` when the manifest is missing,
/// unreadable, or has no such target — callers treat that as "not
/// registered" rather than an error (derived state).
#[must_use]
pub fn find_bin(dir: &Path, label: &str) -> Option<String> {
    let text = fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    let want = target_path(label);
    parse_bins(&text)
        .into_iter()
        .find(|b| normalize_path(&b.path) == want)
        .map(|b| b.name)
}

/// Ensures `<dir>/Cargo.toml` contains a `[[bin]]` building
/// `<label>/main.rs`, appending one when missing. Returns the target
/// name `cargo build --bin <name>` expects.
///
/// Idempotent: an existing target already pointing at
/// `<label>/main.rs` is returned unchanged (covers user-renamed
/// bins). A *different* target already named `label` is a collision
/// and fails — ac never silently picks a side.
///
/// # Errors
///
/// I/O failures, missing manifest, name collisions.
pub fn ensure_bin(dir: &Path, label: &str) -> Result<String> {
    let manifest = dir.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).map_err(|e| {
        io(
            &manifest,
            std::io::Error::new(e.kind(), format!("cannot read contest manifest: {e}")),
        )
    })?;
    let bins = parse_bins(&text);
    let want = target_path(label);
    if let Some(existing) = bins.iter().find(|b| normalize_path(&b.path) == want) {
        return Ok(existing.name.clone());
    }
    if let Some(clash) = bins.iter().find(|b| b.name == label) {
        return Err(AppError::usage(format!(
            "contest manifest {} already has [[bin]] `{label}` pointing at `{}`; rename it or the problem label `{label}`",
            manifest.display(),
            clash.path
        )));
    }
    let mut updated = text;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    if !updated.ends_with("\n\n") && !updated.is_empty() {
        updated.push('\n');
    }
    updated.push_str(&format!("[[bin]]\nname = \"{label}\"\npath = \"{want}\"\n"));
    fs::write(&manifest, updated).map_err(|e| io(&manifest, e))?;
    Ok(label.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_name_sanitizes_contest_ids() {
        assert_eq!(package_name("abc350"), "abc350");
        assert_eq!(package_name("AGC 001"), "agc-001");
        assert_eq!(package_name("2024"), "contest-2024");
        assert_eq!(package_name(""), "contest");
    }

    #[test]
    fn parse_bins_reads_only_bin_tables() {
        let text = "[package]\nname = \"x\"\n\n[dependencies]\nserde = \"1\"\n\n[[bin]]\nname = \"a\"\npath = \"a/main.rs\"\n\n[profile.dev]\nopt-level = 1\n\n[[bin]]\nname = \"custom\"\npath = \"src/custom.rs\"\n";
        let bins = parse_bins(text);
        assert_eq!(
            bins,
            vec![
                BinEntry {
                    name: "a".to_owned(),
                    path: "a/main.rs".to_owned()
                },
                BinEntry {
                    name: "custom".to_owned(),
                    path: "src/custom.rs".to_owned()
                },
            ]
        );
    }

    #[test]
    fn ensure_bin_appends_and_is_idempotent() {
        let dir = tempfile::tempdir().expect("tempdir");
        ensure_package(dir.path(), "abc350").expect("package");
        assert_eq!(ensure_bin(dir.path(), "a").expect("bin a"), "a");
        assert_eq!(ensure_bin(dir.path(), "a").expect("bin a again"), "a");
        let text = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read");
        assert_eq!(text.matches("[[bin]]").count(), 1);
        assert!(text.contains("[workspace]"));
        assert_eq!(find_bin(dir.path(), "a").as_deref(), Some("a"));
    }

    #[test]
    fn ensure_bin_preserves_user_content() {
        let dir = tempfile::tempdir().expect("tempdir");
        ensure_package(dir.path(), "abc350").expect("package");
        let manifest = dir.path().join("Cargo.toml");
        fs::write(
            &manifest,
            "[package]\nname = \"abc350\"\n# user comment\n\n[dependencies]\nanyhow = \"1\"\n",
        )
        .expect("write");
        ensure_bin(dir.path(), "b").expect("bin b");
        let text = fs::read_to_string(&manifest).expect("read");
        assert!(text.contains("# user comment"));
        assert!(text.contains("anyhow = \"1\""));
        assert!(text.contains("name = \"b\""));
        assert!(text.contains("path = \"b/main.rs\""));
    }

    #[test]
    fn find_bin_resolves_renamed_target_by_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        ensure_package(dir.path(), "abc350").expect("package");
        let manifest = dir.path().join("Cargo.toml");
        fs::write(
            &manifest,
            "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"my-a\"\npath = \"./a/main.rs\"\n",
        )
        .expect("write");
        assert_eq!(find_bin(dir.path(), "a").as_deref(), Some("my-a"));
        // ensure_bin sees the existing path mapping and adds nothing.
        assert_eq!(ensure_bin(dir.path(), "a").expect("idempotent"), "my-a");
        let text = fs::read_to_string(&manifest).expect("read");
        assert_eq!(text.matches("[[bin]]").count(), 1);
    }

    #[test]
    fn ensure_bin_fails_on_name_collision() {
        let dir = tempfile::tempdir().expect("tempdir");
        ensure_package(dir.path(), "abc350").expect("package");
        let manifest = dir.path().join("Cargo.toml");
        fs::write(
            &manifest,
            "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[[bin]]\nname = \"a\"\npath = \"src/other.rs\"\n",
        )
        .expect("write");
        let err = ensure_bin(dir.path(), "a").expect_err("collision");
        assert!(err.to_string().contains("already has [[bin]] `a`"));
    }
}
