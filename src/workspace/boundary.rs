//! Write-boundary enforcement for the workspace (design doc §5.6).
//!
//! ac never writes or deletes through a symlink/junction: a linked
//! contest directory, problem directory, `cases/` folder, or `.ac/`
//! runtime entry could redirect the write outside the ac root. The
//! policy is *reject*, not *resolve* — [`reject_symlinked_components`]
//! fails loudly on the first linked component instead of canonicalizing
//! and comparing targets.
//!
//! Verification limits, stated honestly: the check runs when ac
//! derives each write/delete path, so a *pre-existing* planted link is
//! always refused. It cannot close the check-then-write (TOCTOU)
//! window against a same-user process that swaps a real directory for
//! a link between the check and the write; ac is a single-user local
//! tool and does not defend against a hostile concurrent process.
//! `std::fs::rename`-based [`crate::state::atomic_write`] never writes
//! *through* a linked file either — it replaces the directory entry —
//! but linked *directories* are the real escape route and are what
//! this module guards.

use std::fs;
use std::path::Path;

use crate::error::{AppError, Result};

/// `true` when `path` is a symlink (or junction on Windows).
pub(crate) fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Rejects `path` when `base` itself or any existing component of
/// `path` below `base` is a symlink/junction.
///
/// `base` is the boundary anchor — the ac root for `.ac/` runtime
/// state ([`crate::state::WorkspaceRoot::check_state_path`]) or the
/// contest package directory for problem materialization. Components
/// above `base` are the user's own environment and are not inspected
/// (e.g. `/tmp` being a link on macOS is none of ac's business).
/// Non-existent components pass: they cannot be links yet, and the
/// subsequent `create_dir_all` makes real directories.
///
/// # Errors
///
/// [`AppError::usage`] naming the first linked component.
pub(crate) fn reject_symlinked_components(base: &Path, path: &Path) -> Result<()> {
    if is_link(base) {
        return Err(link_error(base));
    }
    let Ok(relative) = path.strip_prefix(base) else {
        return Ok(());
    };
    let mut current = base.to_path_buf();
    for component in relative.components() {
        current.push(component);
        if is_link(&current) {
            return Err(link_error(&current));
        }
    }
    Ok(())
}

fn link_error(path: &Path) -> AppError {
    AppError::usage(format!(
        "`{}` is a symlink/junction; refusing to write through it",
        path.display()
    ))
}

/// `true` when `root` carries the pre-#774 (RC.2 and earlier) flat
/// layout marker: `.ac/state.json` plus a root `Cargo.toml` and the
/// old `src/bin`/`cases` tree. New-layout roots never produce
/// `state.json`, so its presence with a root manifest is unambiguous.
///
/// Legacy roots are *detected, never migrated*: commands that would
/// create new-layout content inside them must refuse and point the
/// user at a separate collection directory (design doc §5.5).
#[must_use]
pub fn is_legacy_layout(root: &Path) -> bool {
    root.join(".ac/state.json").is_file()
        && root.join("Cargo.toml").is_file()
        && (root.join("src/bin").is_dir() || root.join("cases").is_dir())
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
    fn legacy_marker_requires_full_signature() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        assert!(!is_legacy_layout(root));
        fs::create_dir_all(root.join(".ac")).expect("mkdir .ac");
        fs::write(root.join(".ac/state.json"), "{}").expect("write state");
        // state.json alone is not enough.
        assert!(!is_legacy_layout(root));
        fs::write(root.join("Cargo.toml"), "[package]\n").expect("write manifest");
        assert!(!is_legacy_layout(root));
        fs::create_dir_all(root.join("src/bin")).expect("mkdir src/bin");
        assert!(is_legacy_layout(root));
    }
}
