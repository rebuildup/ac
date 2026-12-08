//! Per-user data directory resolution for persistent state.
//!
//! Mirrors the conventions of `ac_daemon::endpoint` (spike #14 §5.2) but
//! targets durable state rather than the runtime endpoint: the endpoint
//! lives under `$XDG_RUNTIME_DIR` because sockets are ephemeral, while the
//! database and file artifacts must survive reboots. Resolution order is
//! `$XDG_STATE_HOME/ac`, then `~/.local/state/ac`.
//!
//! Layout under the resolved directory:
//!
//! ```text
//! <data-dir>/
//!   state.db        SQLite metadata (WAL: state.db-wal, state.db-shm)
//!   files/          file source-of-truth artifacts referenced by the DB
//! ```

use std::io;
use std::path::{Path, PathBuf};

/// Filesystem locations of the persistent data store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataPaths {
    /// Root data directory. Must be owner-only (0700).
    pub dir: PathBuf,
    /// SQLite database file inside `dir`.
    pub database: PathBuf,
    /// Directory holding file source-of-truth artifacts.
    pub files: PathBuf,
}

impl DataPaths {
    /// Builds paths under an explicit base directory. Pure; used by tests
    /// and by callers that already resolved the base.
    #[must_use]
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        Self {
            database: dir.join("state.db"),
            files: dir.join("files"),
            dir,
        }
    }

    /// Resolves the data directory for the current user from the
    /// environment.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::NotFound`] when neither `XDG_STATE_HOME` nor
    /// a home directory is available.
    pub fn for_current_user() -> io::Result<Self> {
        Self::resolve(
            std::env::var_os("XDG_STATE_HOME").map(PathBuf::from),
            dirs::home_dir(),
        )
    }

    /// Resolves paths from explicit candidates, in priority order:
    /// state home, then `~/.local/state`.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::NotFound`] when no base directory is
    /// available.
    pub fn resolve(state_home: Option<PathBuf>, home_dir: Option<PathBuf>) -> io::Result<Self> {
        let base = match state_home.filter(|dir| !dir.as_os_str().is_empty()) {
            Some(dir) => dir.join("ac"),
            None => home_dir
                .map(|home| home.join(".local").join("state").join("ac"))
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "no XDG_STATE_HOME or home directory for the data directory",
                    )
                })?,
        };
        // Store paths cross process boundaries (job `cwd`, spawned
        // toolchains); a relative `XDG_STATE_HOME` must not leak a
        // cwd-dependent root into them. Rooted paths are already anchored
        // and are left untouched (see `ac_daemon::endpoint`).
        let base = if base.has_root() {
            base
        } else {
            std::path::absolute(base)?
        };
        Ok(Self::in_dir(base))
    }

    /// Creates the data and files directories with owner-only permissions
    /// and returns the resolved paths.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when a directory cannot be
    /// created.
    pub fn ensure_dir(&self) -> io::Result<()> {
        create_private_dir(&self.dir)?;
        create_private_dir(&self.files)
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
    fn in_dir_places_database_and_files_inside() {
        let paths = DataPaths::in_dir("/tmp/ac-data");
        assert_eq!(paths.dir, PathBuf::from("/tmp/ac-data"));
        assert_eq!(paths.database, PathBuf::from("/tmp/ac-data/state.db"));
        assert_eq!(paths.files, PathBuf::from("/tmp/ac-data/files"));
    }

    #[test]
    fn resolve_prefers_state_home() {
        let paths = DataPaths::resolve(
            Some(PathBuf::from("/state")),
            Some(PathBuf::from("/home/alice")),
        )
        .expect("resolve");
        assert_eq!(paths.dir, PathBuf::from("/state/ac"));
    }

    #[test]
    fn resolve_falls_back_to_local_state() {
        let paths = DataPaths::resolve(None, Some(PathBuf::from("/home/alice"))).expect("resolve");
        assert_eq!(paths.dir, PathBuf::from("/home/alice/.local/state/ac"));
    }

    #[test]
    fn resolve_absolutizes_relative_state_home() {
        let paths = DataPaths::resolve(Some(PathBuf::from("relative-ac")), None).expect("resolve");
        assert!(paths.dir.is_absolute());
        assert!(paths.dir.ends_with("relative-ac/ac"));
    }

    #[test]
    fn resolve_fails_without_any_base() {
        let err = DataPaths::resolve(None, None).expect_err("must fail");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn ensure_dir_creates_owner_only_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = DataPaths::in_dir(dir.path().join("nested").join("ac"));
        paths.ensure_dir().expect("ensure_dir");
        assert!(paths.database.parent().expect("parent").is_dir());
        assert!(paths.files.is_dir());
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
