//! Per-project endpoint location for the daemon socket and lockfile.
//!
//! The endpoint lives inside the owning project's `.ac` directory
//! (`<project>/.ac/ac.sock` + `<project>/.ac/ac.lock`), so single-instance
//! and IPC identity are scoped to the project root (issue #480). Callers
//! resolve the project through `ac_services::paths::ProjectPaths` and then
//! build endpoint paths with [`EndpointPaths::in_dir`].
//!
//! Unix socket path length is bounded by the OS (`sun_path`); projects whose
//! canonical `.ac` path exceeds that limit fail endpoint creation instead of
//! falling back to a user-global location. See ADR-0003 / ADR-0006.
//!
//! Windows named-pipe transport is a Phase 2 concern (ADR-0006); the path
//! types here are transport-neutral and the IPC layer decides how they map
//! onto each OS.

use std::io;
use std::path::{Path, PathBuf};

/// Filesystem locations the daemon endpoint and its lockfile live under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointPaths {
    /// Directory containing the endpoint files. Must be owner-only (0700).
    pub dir: PathBuf,
    /// Socket (or pipe-equivalent) path clients connect to.
    pub socket: PathBuf,
    /// Auxiliary single-instance lockfile path.
    pub lockfile: PathBuf,
}

impl EndpointPaths {
    /// Builds paths under an explicit base directory. Pure; used by tests
    /// and by callers that already resolved the project `.ac` directory.
    #[must_use]
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        Self {
            socket: dir.join("ac.sock"),
            lockfile: dir.join("ac.lock"),
            dir,
        }
    }

    /// Creates the endpoint directory with owner-only permissions and
    /// returns the resolved paths.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when the directory cannot be
    /// created.
    pub fn ensure_dir(&self) -> io::Result<()> {
        create_private_dir(&self.dir)
    }
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_dir_places_socket_and_lockfile_inside() {
        let paths = EndpointPaths::in_dir("/tmp/ac-test");
        assert_eq!(paths.dir, PathBuf::from("/tmp/ac-test"));
        assert_eq!(paths.socket, PathBuf::from("/tmp/ac-test/ac.sock"));
        assert_eq!(paths.lockfile, PathBuf::from("/tmp/ac-test/ac.lock"));
    }

    #[test]
    fn project_scopes_endpoints_by_ac_dir() {
        let first = EndpointPaths::in_dir("/work/first/.ac");
        let second = EndpointPaths::in_dir("/work/second/.ac");
        assert_ne!(first.socket, second.socket);
        assert_ne!(first.lockfile, second.lockfile);
    }

    #[test]
    fn ensure_dir_creates_owner_only_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = EndpointPaths::in_dir(dir.path().join("nested").join("ac"));
        paths.ensure_dir().expect("ensure_dir");
        assert!(paths.dir.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&paths.dir)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700);
        }
    }
}
