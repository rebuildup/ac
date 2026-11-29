//! Filesystem path normalization for session identity.
//!
//! Workspace roots and hint paths (cwd, editing file) reach the daemon
//! through different spellings of the same directory — a client may pass
//! `/tmp/ws` while the OS reports `/private/tmp/ws` — so identity
//! comparisons must run on canonical paths. [`canonicalize`] exists
//! because plain [`std::fs::canonicalize`] rejects paths that do not
//! exist yet, which workspace roots and editing files may be.

use std::path::{Path, PathBuf};

/// Returns `path` in canonical form with symbolic links resolved.
///
/// Relative paths are first made absolute. When the full path does not
/// exist, the deepest existing ancestor is canonicalized and the missing
/// tail is re-appended, so `/tmp/new/dir` still normalizes to
/// `/private/tmp/new/dir` on macOS. When no ancestor can be canonicalized
/// the absolute path is returned unchanged.
#[must_use]
pub fn canonicalize(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut missing = Vec::new();
    let mut cursor = absolute.as_path();
    loop {
        if let Ok(mut resolved) = std::fs::canonicalize(cursor) {
            for component in missing.iter().rev() {
                resolved.push(component);
            }
            return resolved;
        }
        let (Some(name), Some(parent)) = (cursor.file_name(), cursor.parent()) else {
            return absolute;
        };
        missing.push(name.to_os_string());
        cursor = parent;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_path_resolves_symlinks() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let real = tmp.path().join("real");
        std::fs::create_dir_all(&real).expect("mkdir");
        let link = tmp.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&real, &link).expect("symlink");

        assert_eq!(
            canonicalize(&link),
            std::fs::canonicalize(&real).expect("canon")
        );
    }

    #[test]
    fn missing_tail_still_resolves_symlinked_ancestor() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let link = tmp.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(tmp.path(), &link).expect("symlink");
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(tmp.path(), &link).expect("symlink");

        let missing = link.join("not-created").join("file.rs");
        let expected = std::fs::canonicalize(tmp.path())
            .expect("canon")
            .join("not-created")
            .join("file.rs");
        assert_eq!(canonicalize(&missing), expected);
    }

    #[test]
    fn unresolvable_path_returns_absolute_input() {
        // A path with no existing ancestor still comes back absolute.
        let weird = Path::new("definitely-not-existing-ac-test").join("x");
        let resolved = canonicalize(&weird);
        assert!(resolved.is_absolute());
        assert!(resolved.ends_with("definitely-not-existing-ac-test/x") || resolved == weird);
    }
}
