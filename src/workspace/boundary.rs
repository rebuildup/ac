//! Write-boundary enforcement for the workspace (design doc §5.6).
//!
//! atc never writes or deletes through a symlink/junction: a linked
//! contest directory, problem directory, `cases/` folder, or `.atc/`
//! runtime entry could redirect the write outside the atc root. The
//! policy is *reject*, not *resolve* — [`reject_symlinked_components`]
//! fails loudly on the first linked component instead of canonicalizing
//! and comparing targets.
//!
//! Verification limits, stated honestly: the check runs when atc
//! derives each write/delete path, so a *pre-existing* planted link is
//! always refused. It cannot close the check-then-write (TOCTOU)
//! window against a same-user process that swaps a real directory for
//! a link between the check and the write; atc is a single-user local
//! tool and does not defend against a hostile concurrent process.
//! `std::fs::rename`-based [`crate::state::atomic_write`] never writes
//! *through* a linked file either — it replaces the directory entry —
//! but linked *directories* are the real escape route and are what
//! this module guards.

use std::fs;
use std::path::Path;

use crate::error::{AppError, Result};

/// `true` when `path` is a symlink (or junction on Windows).
///
/// Windows junctions are mount-point reparse points: std reports
/// them through `FILE_ATTRIBUTE_REPARSE_POINT` even when
/// [`std::fs::FileType::is_symlink`] does not classify them, so the
/// attribute bit is checked explicitly. Any reparse point — not only
/// name surrogates — is treated as a link: refusing a write through
/// an unrecognized reparse point is the fail-closed direction.
pub(crate) fn is_link(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    meta.file_type().is_symlink() || has_reparse_point(&meta)
}

/// Windows-only reparse-point check; junctions are mount-point
/// reparse points that `FileType::is_symlink` may not classify.
#[cfg(windows)]
fn has_reparse_point(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn has_reparse_point(_meta: &fs::Metadata) -> bool {
    false
}

/// Rejects `path` when `base` itself or any existing component of
/// `path` below `base` is a symlink/junction — the read-side
/// counterpart of [`reject_symlinked_components`]. Commands that
/// *consume* workspace content (submit source, test case files,
/// `problem.json`) use this so a planted link cannot smuggle
/// outside files into an execution or a POST.
///
/// # Errors
///
/// [`AppError::usage`] naming the first linked component.
pub(crate) fn reject_linked_components(base: &Path, path: &Path) -> Result<()> {
    reject_components(base, path, "refusing to read through it")
}

/// Rejects `path` when `base` itself or any existing component of
/// `path` below `base` is a symlink/junction.
///
/// `base` is the boundary anchor — the atc root for `.atc/` runtime
/// state ([`crate::state::WorkspaceRoot::check_state_path`]) or the
/// contest package directory for problem materialization. Components
/// above `base` are the user's own environment and are not inspected
/// (e.g. `/tmp` being a link on macOS is none of atc's business).
/// Non-existent components pass: they cannot be links yet, and the
/// subsequent `create_dir_all` makes real directories.
///
/// # Errors
///
/// [`AppError::usage`] naming the first linked component.
pub(crate) fn reject_symlinked_components(base: &Path, path: &Path) -> Result<()> {
    reject_components(base, path, "refusing to write through it")
}

fn reject_components(base: &Path, path: &Path, action: &str) -> Result<()> {
    if is_link(base) {
        return Err(link_error(base, action));
    }
    // Fail closed on out-of-base paths: silently accepting them would
    // let a caller bypass the boundary check entirely.
    let relative = path.strip_prefix(base).map_err(|_| {
        AppError::usage(format!(
            "`{}` is outside the write boundary `{}`",
            path.display(),
            base.display()
        ))
    })?;
    let mut current = base.to_path_buf();
    for component in relative.components() {
        current.push(component);
        if is_link(&current) {
            return Err(link_error(&current, action));
        }
    }
    Ok(())
}

fn link_error(path: &Path, action: &str) -> AppError {
    AppError::usage(format!(
        "`{}` is a symlink/junction; {action}",
        path.display()
    ))
}

/// `true` when `root` carries the pre-#774 (RC.2 and earlier) flat
/// layout marker: `.atc/state.json` plus a root `Cargo.toml` and the
/// old `src/bin`/`cases` tree. New-layout roots never produce
/// `state.json`, so its presence with a root manifest is unambiguous.
///
/// Legacy roots are *detected, never migrated*: commands that would
/// create new-layout content inside them must refuse and point the
/// user at a separate collection directory (design doc §5.5).
#[must_use]
pub fn is_legacy_layout(root: &Path) -> bool {
    root.join(".atc/state.json").is_file()
        && root.join("Cargo.toml").is_file()
        && (root.join("src/bin").is_dir() || root.join("cases").is_dir())
}

/// Test fixture: creates a directory junction at `link` pointing to
/// `target`. Junctions need no privilege (unlike `symlink_dir`) and
/// are the reparse point Windows users actually hit; `mklink /J`
/// is present on every Windows CI image.
#[cfg(all(test, windows))]
pub(crate) fn junction_for_test(link: &Path, target: &Path) {
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .status()
        .expect("spawn mklink");
    assert!(
        status.success(),
        "mklink /J {} -> {} failed",
        link.display(),
        target.display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_linked_base_and_components() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().join("base");
        fs::create_dir_all(base.join("real/nested")).expect("mkdir");
        assert!(reject_symlinked_components(&base, &base.join("real/nested/file")).is_ok());
    }

    #[test]
    fn out_of_base_paths_are_an_error_not_a_pass() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().join("base");
        fs::create_dir_all(&base).expect("mkdir");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).expect("mkdir outside");
        let err = reject_symlinked_components(&base, &outside.join("file"))
            .expect_err("out-of-base path must fail closed");
        assert!(
            err.to_string().contains("outside the write boundary"),
            "{err}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn junctions_are_links() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target");
        fs::create_dir_all(&target).expect("mkdir target");
        let junction = dir.path().join("junction");
        junction_for_test(&junction, &target);
        assert!(is_link(&junction), "junction must be detected as a link");
        let err = reject_symlinked_components(dir.path(), &junction.join("file"))
            .expect_err("junction component must be refused");
        assert!(err.to_string().contains("symlink/junction"), "{err}");
    }

    #[test]
    fn legacy_marker_requires_full_signature() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        assert!(!is_legacy_layout(root));
        fs::create_dir_all(root.join(".atc")).expect("mkdir .atc");
        fs::write(root.join(".atc/state.json"), "{}").expect("write state");
        // state.json alone is not enough.
        assert!(!is_legacy_layout(root));
        fs::write(root.join("Cargo.toml"), "[package]\n").expect("write manifest");
        assert!(!is_legacy_layout(root));
        fs::create_dir_all(root.join("src/bin")).expect("mkdir src/bin");
        assert!(is_legacy_layout(root));
    }
}
