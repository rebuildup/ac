//! Fixed per-user endpoint location for the daemon socket and lockfile.
//!
//! Resolution follows `docs/spikes/platform/14-multi-os-boundary.md` §5.2: a socket
//! under the per-user runtime directory when available (tmpfs, cleared on
//! reboot), otherwise under `~/.local/state`. The containing directory is
//! created with owner-only permissions so other users cannot reach the
//! endpoint.
//!
//! Windows named-pipe transport is a Phase 2 concern (ADR-0006); the path
//! types here are transport-neutral and the IPC layer in issue #16 decides
//! how they map onto each OS.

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
    /// and by callers that already resolved the base.
    #[must_use]
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        Self {
            socket: dir.join("ac.sock"),
            lockfile: dir.join("ac.lock"),
            dir,
        }
    }

    /// Resolves the endpoint for the current user from the environment.
    ///
    /// `$XDG_RUNTIME_DIR/ac` wins when set; otherwise
    /// `~/.local/state/ac` is used. Returns an error when no home directory
    /// can be determined.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::NotFound`] when neither `XDG_RUNTIME_DIR`
    /// nor a home directory is available.
    pub fn for_current_user() -> io::Result<Self> {
        Self::resolve(
            std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
            dirs::home_dir(),
        )
    }

    /// Resolves paths from explicit candidates, in priority order:
    /// runtime dir, then `~/.local/state`.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::NotFound`] when no base directory is
    /// available.
    pub fn resolve(runtime_dir: Option<PathBuf>, home_dir: Option<PathBuf>) -> io::Result<Self> {
        let base = match runtime_dir.filter(|dir| !dir.as_os_str().is_empty()) {
            Some(dir) => dir.join("ac"),
            None => home_dir
                .map(|home| home.join(".local").join("state").join("ac"))
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "no XDG_RUNTIME_DIR or home directory for the daemon endpoint",
                    )
                })?,
        };
        // The socket path is bound once at daemon spawn; keep it absolute
        // so a relative `XDG_RUNTIME_DIR` cannot produce a cwd-dependent
        // endpoint that clients resolve differently. Rooted paths are
        // already anchored (on Windows a prefix-less `\foo` is still
        // drive-relative, but absolutizing it would rewrite foreign
        // absolute paths such as `/run/user/1000` used by tests).
        let base = if base.has_root() {
            base
        } else {
            std::path::absolute(base)?
        };
        Ok(Self::in_dir(base))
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
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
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
    fn resolve_prefers_runtime_dir() {
        let paths = EndpointPaths::resolve(
            Some(PathBuf::from("/run/user/1000")),
            Some(PathBuf::from("/home/alice")),
        )
        .expect("resolve");
        assert_eq!(paths.dir, PathBuf::from("/run/user/1000/ac"));
    }

    #[test]
    fn resolve_falls_back_to_local_state() {
        let paths =
            EndpointPaths::resolve(None, Some(PathBuf::from("/home/alice"))).expect("resolve");
        assert_eq!(paths.dir, PathBuf::from("/home/alice/.local/state/ac"));
    }

    #[test]
    fn resolve_ignores_empty_runtime_dir() {
        let paths =
            EndpointPaths::resolve(Some(PathBuf::new()), Some(PathBuf::from("/home/alice")))
                .expect("resolve");
        assert_eq!(paths.dir, PathBuf::from("/home/alice/.local/state/ac"));
    }

    #[test]
    fn resolve_absolutizes_relative_runtime_dir() {
        let paths =
            EndpointPaths::resolve(Some(PathBuf::from("relative-ac")), None).expect("resolve");
        assert!(paths.dir.is_absolute());
        assert!(paths.dir.ends_with("relative-ac/ac"));
    }

    #[test]
    fn resolve_fails_without_any_base() {
        let err = EndpointPaths::resolve(None, None).expect_err("must fail");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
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
