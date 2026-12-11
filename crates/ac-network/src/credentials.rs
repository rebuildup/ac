//! Credential storage for the `AtCoder` session cookie (ADR-0005
//! invariant 5, ADR-0019, spike #7 §「資格情報ストレージ設計」).
//!
//! The password is never stored — only the `REVEL_SESSION` cookie value
//! (plus auxiliary cookies) serialized by [`crate::cookie::CookieJar`].
//! The production backend is [`LocalCredentialStore`]: a private file
//! inside the owning project's `.ac/` directory. ac never touches the
//! OS credential store (Keychain / Credential Manager / Secret
//! Service); per-project isolation comes from the project-local path.
//! Tests use [`MemoryStore`]. Cookie values must never appear in logs,
//! errors, or the repository.

use std::path::{Path, PathBuf};

/// Backend that persists the serialized cookie jar.
pub trait CredentialStore: Send + Sync {
    /// Loads the serialized jar, or `None` when nothing is stored.
    ///
    /// # Errors
    ///
    /// Returns a description when the backend cannot be read.
    fn load(&self) -> Result<Option<String>, String>;

    /// Persists the serialized jar, replacing any previous value.
    ///
    /// # Errors
    ///
    /// Returns a description when the backend cannot be written.
    fn store(&self, serialized: &str) -> Result<(), String>;

    /// Removes the stored value, if any.
    ///
    /// # Errors
    ///
    /// Returns a description when the backend cannot be cleared.
    fn clear(&self) -> Result<(), String>;
}

/// Project-local file backend for the serialized cookie jar
/// (ADR-0019).
///
/// `path` names the credential file inside the project's `.ac/`
/// directory (for example `.ac/credentials/atcoder-session.json`). The
/// contract:
///
/// - the parent directory is created owner-only (`0700` on Unix) and
///   must not be a symlink;
/// - the file itself is written `0600` through a same-directory
///   temporary file + atomic rename, so readers never observe a
///   partial credential;
/// - a symlinked credential file or parent directory is rejected —
///   credentials must not escape the project through a link;
/// - on Unix a credential file readable by group/other is an error on
///   load, so an over-broad mode cannot silently persist;
/// - errors carry paths and reasons only, never credential material.
///
/// This store is synchronous local file I/O: it cannot block on an
/// external authorization prompt the way an OS credential store can,
/// so no worker thread or timeout wrapper is needed.
pub struct LocalCredentialStore {
    path: PathBuf,
}

impl LocalCredentialStore {
    /// Opens the store rooted at `path` (the credential file itself).
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

impl CredentialStore for LocalCredentialStore {
    fn load(&self) -> Result<Option<String>, String> {
        let meta = match std::fs::symlink_metadata(&self.path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(format!("cannot stat {}: {err}", self.path.display())),
        };
        if meta.file_type().is_symlink() {
            return Err(format!(
                "credential file must not be a symlink: {}",
                self.path.display()
            ));
        }
        if !meta.is_file() {
            return Err(format!(
                "credential path is not a regular file: {}",
                self.path.display()
            ));
        }
        check_private_file(&self.path, &meta)?;
        let serialized = std::fs::read_to_string(&self.path)
            .map_err(|err| format!("cannot read {}: {err}", self.path.display()))?;
        Ok(Some(serialized))
    }

    fn store(&self, serialized: &str) -> Result<(), String> {
        use std::io::Write;
        let parent = self.path.parent().ok_or_else(|| {
            format!(
                "credential path has no parent directory: {}",
                self.path.display()
            )
        })?;
        ensure_private_dir(parent)?;
        if let Ok(meta) = std::fs::symlink_metadata(&self.path) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "credential file must not be a symlink: {}",
                    self.path.display()
                ));
            }
        }
        // Unique temp name in the same directory keeps the rename
        // atomic; the pid suffix avoids collisions between the daemon's
        // gateway and problem-source clients writing concurrently.
        let temp = self.path.with_file_name(format!(
            ".{}.tmp-{}",
            self.path.file_name().map_or_else(
                || "credential".to_owned(),
                |name| name.to_string_lossy().into_owned(),
            ),
            std::process::id()
        ));
        let write = (|| -> std::io::Result<()> {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temp)?;
            file.write_all(serialized.as_bytes())?;
            file.sync_all()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600))?;
            }
            std::fs::rename(&temp, &self.path)?;
            Ok(())
        })();
        if let Err(err) = write {
            let _ = std::fs::remove_file(&temp);
            return Err(format!("cannot write {}: {err}", self.path.display()));
        }
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!("cannot remove {}: {err}", self.path.display())),
        }
    }
}

/// Rejects a credential file whose Unix mode grants group/other access.
#[cfg(unix)]
fn check_private_file(path: &Path, meta: &std::fs::Metadata) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(format!(
            "credential file permissions are too open (expected owner-only): {}",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_private_file(_path: &Path, _meta: &std::fs::Metadata) -> Result<(), String> {
    Ok(())
}

/// Creates `dir` owner-only when absent and rejects a symlinked
/// directory. An existing directory's mode is tightened to `0700` on
/// Unix — the directory is ac-owned, so enforcing the contract is a
/// repair, not a user-visible change.
fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(format!(
                "credential directory must be a real directory: {}",
                dir.display()
            ));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|err| format!("cannot secure {}: {err}", dir.display()))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
            .map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
    }
    Ok(())
}

/// In-memory store for tests and offline tooling.
#[derive(Debug, Default)]
pub struct MemoryStore {
    value: std::sync::Mutex<Option<String>>,
}

impl MemoryStore {
    /// Empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl CredentialStore for MemoryStore {
    fn load(&self) -> Result<Option<String>, String> {
        Ok(self
            .value
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone())
    }

    fn store(&self, serialized: &str) -> Result<(), String> {
        *self
            .value
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(serialized.to_owned());
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        *self
            .value
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    fn credential_path(dir: &Path) -> PathBuf {
        dir.join("credentials").join("atcoder-session.json")
    }

    #[test]
    fn local_store_roundtrips_through_file() {
        let dir = tempdir();
        let store = LocalCredentialStore::new(credential_path(dir.path()));
        assert_eq!(store.load().expect("load"), None);
        store.store("{\"REVEL_SESSION\":\"x\"}").expect("store");
        assert_eq!(
            store.load().expect("load").as_deref(),
            Some("{\"REVEL_SESSION\":\"x\"}")
        );
        store.clear().expect("clear");
        assert_eq!(store.load().expect("load"), None);
        // clear on an absent credential is a no-op.
        store.clear().expect("clear again");
    }

    #[test]
    fn local_store_creates_owner_only_dirs_and_file() {
        let dir = tempdir();
        let path = credential_path(dir.path());
        let store = LocalCredentialStore::new(&path);
        store.store("secret").expect("store");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700, "credential dir mode {dir_mode:o}");
            let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600, "credential file mode {file_mode:o}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn local_store_rejects_group_readable_file() {
        let dir = tempdir();
        let path = credential_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "secret").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let store = LocalCredentialStore::new(&path);
        let err = store.load().expect_err("load must reject open perms");
        assert!(err.contains("too open"), "unexpected error: {err}");
        // The secret bytes never appear in the error.
        assert!(!err.contains("secret"));
    }

    #[cfg(unix)]
    #[test]
    fn local_store_repairs_loose_directory_on_write() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir();
        let path = credential_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                path.parent().unwrap(),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        let store = LocalCredentialStore::new(&path);
        store.store("secret").expect("store");
        let mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn local_store_rejects_symlinked_credential_file() {
        let dir = tempdir();
        let path = credential_path(dir.path());
        let target = dir.path().join("elsewhere-secret");
        std::fs::write(&target, "secret").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let store = LocalCredentialStore::new(&path);
        assert!(store.load().is_err());
        assert!(store.store("x").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn local_store_rejects_symlinked_credential_dir() {
        let dir = tempdir();
        let real = dir.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, dir.path().join("credentials")).unwrap();
        let path = credential_path(dir.path());
        let store = LocalCredentialStore::new(&path);
        assert!(store.store("x").is_err());
    }

    #[test]
    fn local_store_survives_restart_and_corrupt_payload_is_store_level() {
        let dir = tempdir();
        let path = credential_path(dir.path());
        {
            let store = LocalCredentialStore::new(&path);
            store.store("first").expect("store");
        }
        // A fresh store instance reads what the previous one wrote.
        let store = LocalCredentialStore::new(&path);
        assert_eq!(store.load().expect("load").as_deref(), Some("first"));
        // Corrupt bytes are the caller's parse problem, not the store's.
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(store.load().expect("load").as_deref(), Some("not json"));
    }

    #[test]
    fn memory_store_roundtrips() {
        let store = MemoryStore::new();
        assert_eq!(store.load().expect("load"), None);
        store.store("jar").expect("store");
        assert_eq!(store.load().expect("load").as_deref(), Some("jar"));
        store.clear().expect("clear");
        assert_eq!(store.load().expect("load"), None);
    }
}
