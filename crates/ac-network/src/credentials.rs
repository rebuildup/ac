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

// `Path` is used by the Unix backend and by unit tests on every OS.
#[cfg(any(unix, test))]
use std::path::Path;
use std::path::PathBuf;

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

/// Advisory lock serializing [`CredentialStore::store`] and
/// [`CredentialStore::clear`] on the local backend. The lock file lives
/// inside the owner-only credentials directory; a contender spins with
/// a bounded budget and fails rather than writing unserialized.
#[cfg(unix)]
struct StoreLock {
    // The kernel releases this lock automatically if ac exits or crashes.
    // The small `.lock` file itself remains in the private credentials dir.
    _file: std::fs::File,
}

#[cfg(unix)]
impl StoreLock {
    /// Acquire `.lock` inside `dir`, waiting briefly for a concurrent
    /// mutation to finish. A leftover lock file is harmless: the lock is
    /// kernel-owned and is released when its process exits.
    fn acquire(dir: &Path) -> Result<Self, String> {
        use fs4::fs_std::FileExt;
        use nix::fcntl::OFlag;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

        const ATTEMPTS: u32 = 200;
        let path = dir.join(".lock");
        let mut options = std::fs::OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(OFlag::O_NOFOLLOW.bits());
        let file = options.open(&path).map_err(|err| {
            format!(
                "cannot open credential store lock {}: {err}",
                path.display()
            )
        })?;
        let metadata = file.metadata().map_err(|err| {
            format!(
                "cannot inspect credential store lock {}: {err}",
                path.display()
            )
        })?;
        if !metadata.is_file() || metadata.uid() != effective_uid() {
            return Err(format!(
                "credential store lock must be a regular file owned by this user: {}",
                path.display()
            ));
        }
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|err| {
                format!(
                    "cannot secure credential store lock {}: {err}",
                    path.display()
                )
            })?;

        for attempt in 0..ATTEMPTS {
            match FileExt::try_lock_exclusive(&file) {
                Ok(true) => return Ok(Self { _file: file }),
                Ok(false) => {
                    if attempt + 1 == ATTEMPTS {
                        return Err(format!(
                            "timed out waiting for the credential store lock: {}",
                            path.display()
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(err) => {
                    return Err(format!(
                        "cannot lock credential store {}: {err}",
                        path.display()
                    ));
                }
            }
        }
        unreachable!("lock acquisition loop always returns")
    }
}

/// Project-local file backend for the serialized cookie jar
/// (ADR-0019).
///
/// `path` names the credential file inside the project's `.ac/`
/// directory (for example `.ac/credentials/atcoder-session.json`). The
/// contract:
///
/// - each operation validates the exact project-local path, canonical
///   project boundary, and real `.ac/` and `credentials/` directories;
///   managed directories and credential files must belong to the current
///   user and remain private on Unix;
/// - credential paths already tracked by git are refused for load, store,
///   and clear — `.gitignore` only covers untracked files;
/// - the file is written `0600` through an exclusively created same-directory
///   temporary file + atomic rename, so readers never observe a partial
///   credential and concurrent writers cannot share or truncate each
///   other's temporary file;
/// - `store` and `clear` are serialized by an OS advisory lock; its persistent
///   lock file is harmless after process exit because the kernel releases the
///   lock automatically;
/// - symlinked managed directories and credential files are rejected, so
///   credentials cannot escape the project through a link;
/// - directory and file permissions are rejected when group/other access is
///   present; this backend never repairs an existing directory's mode;
/// - on non-Unix platforms there is no owner-only mode to enforce, so
///   the store fails closed: `store` errors while `load`/`clear`
///   behave as empty, keeping anonymous use working without ever
///   persisting a secret under unverifiable permissions;
/// - errors carry paths and reasons only, never credential material.
///
/// This store is synchronous local file I/O: it cannot block on an
/// external authorization prompt the way an OS credential store can,
/// so no worker thread or timeout wrapper is needed.
pub struct LocalCredentialStore {
    // Read only by the Unix backend; non-Unix builds fail closed
    // without touching the filesystem (ADR-0019).
    #[cfg_attr(not(unix), allow(dead_code))]
    path: PathBuf,
}

impl LocalCredentialStore {
    /// Opens the store rooted at `path` (the credential file itself).
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Canonical project root, `.ac` directory, and credential directory
    /// for the only supported credential path layout.
    #[cfg(unix)]
    fn managed_dirs(&self) -> Result<(PathBuf, PathBuf, PathBuf), String> {
        let invalid = || {
            format!(
                "credential path must be <project>/.ac/credentials/atcoder-session.json: {}",
                self.path.display()
            )
        };
        if self.path.file_name().and_then(|name| name.to_str()) != Some("atcoder-session.json") {
            return Err(invalid());
        }
        let credentials = self.path.parent().ok_or_else(invalid)?.to_path_buf();
        if credentials.file_name().and_then(|name| name.to_str()) != Some("credentials") {
            return Err(invalid());
        }
        let ac_dir = credentials.parent().ok_or_else(invalid)?.to_path_buf();
        if ac_dir.file_name().and_then(|name| name.to_str()) != Some(".ac") {
            return Err(invalid());
        }
        let project_root = ac_dir.parent().ok_or_else(invalid)?.to_path_buf();
        Ok((project_root, ac_dir, credentials))
    }

    #[cfg(unix)]
    fn load_unix(&self) -> Result<Option<String>, String> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;

        self.managed_dirs()?;
        ensure_not_git_tracked(&self.path)?;
        if !self.verify_managed_dirs(false)? {
            return Ok(None);
        }
        match std::fs::symlink_metadata(&self.path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "credential file must not be a symlink: {}",
                    self.path.display()
                ));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(format!("cannot stat {}: {err}", self.path.display())),
        }
        let mut options = std::fs::OpenOptions::new();
        options
            .read(true)
            .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits());
        let mut file = options
            .open(&self.path)
            .map_err(|err| format!("cannot open {}: {err}", self.path.display()))?;
        let meta = file
            .metadata()
            .map_err(|err| format!("cannot inspect {}: {err}", self.path.display()))?;
        check_private_file(&self.path, &meta)?;
        let mut serialized = String::new();
        file.read_to_string(&mut serialized)
            .map_err(|err| format!("cannot read {}: {err}", self.path.display()))?;
        Ok(Some(serialized))
    }

    #[cfg(unix)]
    fn store_unix(&self, serialized: &str) -> Result<(), String> {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let parent = self.path.parent().ok_or_else(|| {
            format!(
                "credential path has no parent directory: {}",
                self.path.display()
            )
        })?;
        self.managed_dirs()?;
        ensure_not_git_tracked(&self.path)?;
        self.prepare_managed_dirs()?;
        let _lock = StoreLock::acquire(parent)?;
        self.prepare_managed_dirs()?;
        ensure_not_git_tracked(&self.path)?;
        match std::fs::symlink_metadata(&self.path) {
            Ok(meta) => check_private_file(&self.path, &meta)?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("cannot stat {}: {err}", self.path.display())),
        }
        remove_stale_temps(parent, self.temp_prefix_name().as_str());
        // Exclusive temp creation: `create_new` fails on any existing
        // name, so a stale or concurrent writer's temp can never be
        // truncated or renamed by this writer.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let mut attempt = 0_u32;
        let (temp, mut file) = loop {
            let candidate = self.path.with_file_name(format!(
                ".{}.tmp-{}-{nanos}-{attempt}",
                self.temp_prefix_name(),
                std::process::id()
            ));
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true).mode(0o600);
            match options.open(&candidate) {
                Ok(file) => break (candidate, file),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    attempt += 1;
                    if attempt > 100 {
                        return Err(format!(
                            "cannot allocate a unique credential temp file in {}",
                            parent.display()
                        ));
                    }
                }
                Err(err) => {
                    return Err(format!("cannot write {}: {err}", self.path.display()));
                }
            }
        };
        let write = (|| -> std::io::Result<()> {
            file.write_all(serialized.as_bytes())?;
            file.sync_all()?;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            std::fs::rename(&temp, &self.path)?;
            std::fs::File::open(parent)?.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write {
            let _ = std::fs::remove_file(&temp);
            return Err(format!("cannot write {}: {err}", self.path.display()));
        }
        Ok(())
    }

    #[cfg(unix)]
    fn clear_unix(&self) -> Result<(), String> {
        self.managed_dirs()?;
        ensure_not_git_tracked(&self.path)?;
        if !self.verify_managed_dirs(false)? {
            return Ok(());
        }
        let parent = self.path.parent().ok_or_else(|| {
            format!(
                "credential path has no parent directory: {}",
                self.path.display()
            )
        })?;
        let _lock = StoreLock::acquire(parent)?;
        if !self.verify_managed_dirs(false)? {
            return Ok(());
        }
        ensure_not_git_tracked(&self.path)?;
        match std::fs::symlink_metadata(&self.path) {
            Ok(meta) => check_private_file(&self.path, &meta)?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                remove_stale_temps(parent, self.temp_prefix_name().as_str());
                return Ok(());
            }
            Err(err) => return Err(format!("cannot stat {}: {err}", self.path.display())),
        }
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!("cannot remove {}: {err}", self.path.display()));
            }
        }
        std::fs::File::open(parent)
            .and_then(|dir| dir.sync_all())
            .map_err(|err| {
                format!(
                    "cannot sync credential directory {}: {err}",
                    parent.display()
                )
            })?;
        remove_stale_temps(parent, self.temp_prefix_name().as_str());
        Ok(())
    }

    /// File name used for temp-file prefixes.
    #[cfg(unix)]
    fn temp_prefix_name(&self) -> String {
        self.path.file_name().map_or_else(
            || "credential".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        )
    }

    /// Validates the canonical project boundary and managed directories.
    /// `create_credentials` creates only `.ac/credentials`; `ac project init`
    /// owns creation of `.ac/`. Returns `false` when an initialized project
    /// has no credential directory yet.
    #[cfg(unix)]
    fn verify_managed_dirs(&self, create_credentials: bool) -> Result<bool, String> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        let (project_root, ac_dir, credentials) = self.managed_dirs()?;
        let root_meta = match std::fs::symlink_metadata(&project_root) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound && !create_credentials => {
                return Ok(false);
            }
            Err(err) => {
                return Err(format!(
                    "cannot inspect project root {}: {err}",
                    project_root.display()
                ));
            }
        };
        if !root_meta.is_dir() {
            return Err(format!(
                "project root is not a directory: {}",
                project_root.display()
            ));
        }
        let canonical_root = std::fs::canonicalize(&project_root).map_err(|err| {
            format!(
                "cannot resolve project root {}: {err}",
                project_root.display()
            )
        })?;

        let ac_meta = match std::fs::symlink_metadata(&ac_dir) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound && !create_credentials => {
                return Ok(false);
            }
            Err(err) => {
                return Err(format!(
                    "cannot inspect ac data directory {}: {err}",
                    ac_dir.display()
                ));
            }
        };
        check_managed_dir(&ac_dir, "ac data directory", &ac_meta)?;
        let canonical_ac = std::fs::canonicalize(&ac_dir).map_err(|err| {
            format!(
                "cannot resolve ac data directory {}: {err}",
                ac_dir.display()
            )
        })?;
        if canonical_ac != canonical_root.join(".ac") {
            return Err(format!(
                "ac data directory escapes the project root: {}",
                ac_dir.display()
            ));
        }

        if create_credentials {
            let created = match std::fs::DirBuilder::new().mode(0o700).create(&credentials) {
                Ok(()) => true,
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => false,
                Err(err) => {
                    return Err(format!(
                        "cannot create credential directory {}: {err}",
                        credentials.display()
                    ));
                }
            };
            if created {
                std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o700))
                    .map_err(|err| {
                        format!(
                            "cannot secure credential directory {}: {err}",
                            credentials.display()
                        )
                    })?;
            }
        }
        let credentials_meta = match std::fs::symlink_metadata(&credentials) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => {
                return Err(format!(
                    "cannot inspect credential directory {}: {err}",
                    credentials.display()
                ));
            }
        };
        check_managed_dir(&credentials, "credential directory", &credentials_meta)?;
        let canonical_credentials = std::fs::canonicalize(&credentials).map_err(|err| {
            format!(
                "cannot resolve credential directory {}: {err}",
                credentials.display()
            )
        })?;
        if canonical_credentials != canonical_ac.join("credentials") {
            return Err(format!(
                "credential directory escapes the project root: {}",
                credentials.display()
            ));
        }
        Ok(true)
    }

    /// Creates the credential directory, if needed, then verifies the full
    /// project-local path chain. It never creates `.ac/`.
    #[cfg(unix)]
    fn prepare_managed_dirs(&self) -> Result<(), String> {
        self.verify_managed_dirs(true).map(|_| ())
    }
}

/// Effective user id used to reject private-looking directories owned by
/// another principal.
#[cfg(unix)]
fn effective_uid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

/// Verifies one managed directory on Unix: it must exist as a real
/// directory — never a symlink — and be owner-only, so group/other
/// principals cannot reach or swap the credential chain.
#[cfg(unix)]
fn check_managed_dir(dir: &Path, label: &str, meta: &std::fs::Metadata) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "{label} must be a real directory inside the project: {}",
            dir.display()
        ));
    }
    if meta.uid() != effective_uid() {
        return Err(format!(
            "{label} is not owned by the current user: {}",
            dir.display()
        ));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(format!(
            "{label} permissions are too open (expected owner-only): {}",
            dir.display()
        ));
    }
    Ok(())
}

/// Rejects persisting a credential file that git already tracks:
/// `.gitignore` never covers tracked paths, so a tracked secret would
/// silently enter version control. Walks ancestors for a `.git`
/// entry (worktree file or directory) and asks git itself.
#[cfg(unix)]
fn ensure_not_git_tracked(path: &Path) -> Result<(), String> {
    let Some(root) = path
        .ancestors()
        .skip(1)
        .find(|ancestor| ancestor.join(".git").exists())
    else {
        return Ok(());
    };
    let Ok(relative) = path.strip_prefix(root) else {
        return Ok(());
    };
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(relative)
        .output();
    match output {
        Ok(out) if out.status.success() => Err(format!(
            "refusing to store credentials at a git-tracked path: {}",
            path.display()
        )),
        Ok(out) if out.status.code() == Some(1) => Ok(()),
        Ok(out) => Err(format!(
            "cannot verify git tracking for {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )),
        Err(err) => Err(format!(
            "cannot verify git tracking for {}: {err}",
            path.display()
        )),
    }
}

/// Removes leftover `.<name>.tmp-*` files from interrupted writes.
/// Callers hold the store lock, so no live writer's temp is removed.
#[cfg(unix)]
fn remove_stale_temps(dir: &Path, file_name: &str) {
    let prefix = format!(".{file_name}.tmp-");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(&prefix) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Rejects a credential file whose Unix mode grants group/other access.
#[cfg(unix)]
fn check_private_file(path: &Path, meta: &std::fs::Metadata) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if !meta.is_file() || meta.uid() != effective_uid() {
        return Err(format!(
            "credential path is not a regular file owned by the current user: {}",
            path.display()
        ));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(format!(
            "credential file permissions are too open (expected owner-only): {}",
            path.display()
        ));
    }
    Ok(())
}

impl CredentialStore for LocalCredentialStore {
    fn load(&self) -> Result<Option<String>, String> {
        #[cfg(unix)]
        {
            self.load_unix()
        }
        #[cfg(not(unix))]
        {
            // No owner-only mode exists to enforce; fail closed by
            // behaving as an empty store so anonymous use continues
            // and no secret is ever persisted or read under
            // unverifiable permissions (ADR-0019).
            let _ = self;
            Ok(None)
        }
    }

    fn store(&self, serialized: &str) -> Result<(), String> {
        #[cfg(unix)]
        {
            self.store_unix(serialized)
        }
        #[cfg(not(unix))]
        {
            let _ = (self, serialized);
            Err("credential storage requires owner-only file permissions, \
                 which this platform cannot enforce; sign-in persistence is \
                 unavailable here (anonymous use is unaffected)"
                .to_owned())
        }
    }

    fn clear(&self) -> Result<(), String> {
        #[cfg(unix)]
        {
            self.clear_unix()
        }
        #[cfg(not(unix))]
        {
            let _ = self;
            Ok(())
        }
    }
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

    /// Tempdir whose root is tightened to `0700` so it satisfies the
    /// same owner-only contract the `.ac` directory has in production.
    #[cfg(unix)]
    fn tempdir() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("chmod tempdir");
        dir
    }

    #[cfg(not(unix))]
    fn tempdir() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    fn credential_path(dir: &Path) -> PathBuf {
        let ac_dir = dir.join(".ac");
        std::fs::create_dir_all(&ac_dir).expect("create project .ac directory");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&ac_dir, std::fs::Permissions::from_mode(0o700))
                .expect("secure project .ac directory");
        }
        ac_dir.join("credentials").join("atcoder-session.json")
    }

    #[cfg(unix)]
    fn unix_mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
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
    #[cfg(not(unix))]
    fn local_store_fails_closed_off_unix() {
        let dir = tempdir();
        let store = LocalCredentialStore::new(credential_path(dir.path()));
        // Anonymous use is preserved: load reads as empty and clear is
        // a no-op, but no secret can be persisted under permissions
        // this platform cannot enforce.
        assert_eq!(store.load().expect("load"), None);
        store.clear().expect("clear");
        let err = store.store("secret").expect_err("store must fail closed");
        assert!(err.contains("owner-only"), "unexpected error: {err}");
        assert!(!err.contains("secret"));
    }

    #[test]
    #[cfg(unix)]
    fn local_store_creates_owner_only_dirs_and_file() {
        let dir = tempdir();
        let path = credential_path(dir.path());
        let store = LocalCredentialStore::new(&path);
        store.store("secret").expect("store");
        assert_eq!(unix_mode(path.parent().unwrap()), 0o700);
        assert_eq!(unix_mode(&path), 0o600);
        // The grandparent (`.ac`-shaped) is created owner-only too.
        assert_eq!(unix_mode(path.parent().unwrap().parent().unwrap()), 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn local_store_rejects_group_readable_file() {
        let dir = tempdir();
        let path = credential_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                path.parent().unwrap(),
                std::fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }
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
    fn local_store_rejects_loose_managed_dirs_on_every_operation() {
        let dir = tempdir();
        let path = credential_path(dir.path());
        let store = LocalCredentialStore::new(&path);
        store.store("secret").expect("store");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                path.parent().unwrap(),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        assert!(store.load().is_err(), "load must reject loose dir");
        assert!(store.clear().is_err(), "clear must reject loose dir");
        assert!(
            store.store("new-value").is_err(),
            "store must reject loose dir"
        );
        assert_eq!(unix_mode(path.parent().unwrap()), 0o755);
        assert!(
            store
                .load()
                .expect_err("credential remains protected")
                .contains("too open")
        );
    }

    #[cfg(unix)]
    #[test]
    fn local_store_fails_closed_on_loose_directory_on_write() {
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
        assert!(store.store("secret").is_err());
        assert_eq!(unix_mode(path.parent().unwrap()), 0o755);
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
    fn local_store_rejects_symlinked_credentials_dir_on_every_op() {
        let dir = tempdir();
        let ac_dir = dir.path().join(".ac");
        let real = dir.path().join("real");
        std::fs::create_dir_all(real.join("credentials")).unwrap();
        std::fs::create_dir_all(&ac_dir).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            for d in [&real, &ac_dir, &real.join("credentials")] {
                std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        // `ac/credentials` is a symlink escaping the managed tree.
        std::os::unix::fs::symlink(real.join("credentials"), ac_dir.join("credentials")).unwrap();
        let path = ac_dir.join("credentials").join("atcoder-session.json");
        let store = LocalCredentialStore::new(&path);
        assert!(store.load().is_err());
        assert!(store.store("x").is_err());
        assert!(store.clear().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn local_store_rejects_symlinked_ac_dir() {
        let dir = tempdir();
        let outside = dir.path().join("outside-ac");
        std::fs::create_dir_all(outside.join("credentials")).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            for d in [&outside, &outside.join("credentials")] {
                std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        std::os::unix::fs::symlink(&outside, dir.path().join(".ac")).unwrap();
        let path = dir
            .path()
            .join(".ac")
            .join("credentials")
            .join("atcoder-session.json");
        let store = LocalCredentialStore::new(&path);
        assert!(store.load().is_err());
        assert!(store.store("x").is_err());
        assert!(store.clear().is_err());
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
    #[test]
    fn local_store_cleans_preexisting_stale_temp() {
        let dir = tempdir();
        let path = credential_path(dir.path());
        let store = LocalCredentialStore::new(&path);
        store.store("secret").expect("store");
        // A leftover temp from an interrupted write — even one whose
        // name collides with the old pid-only scheme — must be removed
        // under the writer lock before the next complete value is stored.
        let stale = path.with_file_name(".atcoder-session.json.tmp-1");
        std::fs::write(&stale, "partial").unwrap();
        store.store("second").expect("store over stale temp");
        assert!(!stale.exists(), "stale temp is cleaned up");
        assert_eq!(store.load().expect("load").as_deref(), Some("second"));
    }

    #[cfg(unix)]
    #[test]
    fn local_store_recovers_from_a_stale_lock_file_after_process_exit() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir();
        let path = credential_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).expect("credentials dir");
        std::fs::set_permissions(
            path.parent().unwrap(),
            std::fs::Permissions::from_mode(0o700),
        )
        .expect("secure credentials dir");
        let lock_path = path.parent().unwrap().join(".lock");
        std::fs::write(&lock_path, "stale lock metadata from an exited process")
            .expect("write stale lock file");
        std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o600))
            .expect("secure stale lock file");

        let store = LocalCredentialStore::new(&path);
        store
            .store("value")
            .expect("stale lock file is not a held lock");
        assert_eq!(store.load().expect("load").as_deref(), Some("value"));
    }

    #[cfg(unix)]
    #[test]
    fn local_store_rejects_a_symlinked_lock_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir();
        let path = credential_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).expect("credentials dir");
        std::fs::set_permissions(
            path.parent().unwrap(),
            std::fs::Permissions::from_mode(0o700),
        )
        .expect("secure credentials dir");
        let outside = dir.path().join("outside-lock");
        std::fs::write(&outside, "lock metadata").expect("write outside file");
        std::os::unix::fs::symlink(&outside, path.parent().unwrap().join(".lock"))
            .expect("link lock file");

        let store = LocalCredentialStore::new(&path);
        assert!(store.store("value").is_err());
        assert_eq!(
            std::fs::read_to_string(outside).expect("outside file"),
            "lock metadata"
        );
    }

    #[cfg(unix)]
    #[test]
    fn local_store_serializes_concurrent_store_and_clear() {
        let dir = tempdir();
        let path = credential_path(dir.path());
        let store = std::sync::Arc::new(LocalCredentialStore::new(&path));
        let mut handles = Vec::new();
        for i in 0..8 {
            let store = store.clone();
            handles.push(std::thread::spawn(move || {
                for _ in 0..20 {
                    if i % 2 == 0 {
                        store.store("value").expect("store");
                    } else {
                        store.clear().expect("clear");
                    }
                }
            }));
        }
        for handle in handles {
            handle.join().expect("worker");
        }
        // The file is always a complete value or absent — never a
        // torn write or a stale temp.
        let loaded = store.load().expect("load");
        assert!(loaded.is_none() || loaded.as_deref() == Some("value"));
    }

    #[cfg(unix)]
    #[test]
    fn local_store_refuses_git_tracked_credential_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::set_permissions(&project, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&project)
                .status()
                .expect("git init")
                .success()
        );
        // The credential path keeps the `.ac/credentials/` shape so
        // the managed-dir checks pass; `.ac` itself is owner-only.
        let ac_dir = project.join(".ac");
        std::fs::create_dir_all(ac_dir.join("credentials")).unwrap();
        std::fs::set_permissions(&ac_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(
            ac_dir.join("credentials"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        let path = ac_dir.join("credentials").join("atcoder-session.json");
        let store = LocalCredentialStore::new(&path);
        // Not yet tracked: store succeeds.
        store.store("secret").expect("store");
        // Force-track the credential path: further stores must refuse.
        assert!(
            std::process::Command::new("git")
                .args(["add", "-f", ".ac/credentials/atcoder-session.json"])
                .current_dir(&project)
                .status()
                .expect("git add")
                .success()
        );
        let err = store
            .store("new-secret")
            .expect_err("tracked path must refuse");
        assert!(err.contains("git-tracked"), "unexpected error: {err}");
        assert!(!err.contains("secret"));
        assert!(
            store
                .load()
                .expect_err("tracked credential is not read")
                .contains("git-tracked")
        );
        assert!(
            store
                .clear()
                .expect_err("tracked credential is not deleted")
                .contains("git-tracked")
        );
        std::fs::remove_file(&path).expect("remove tracked working tree file");
        std::fs::remove_file(ac_dir.join("credentials/.lock")).expect("remove store lock file");
        std::fs::remove_dir(ac_dir.join("credentials")).expect("remove credential directory");
        assert!(
            store
                .load()
                .expect_err("tracked path must be detected when missing")
                .contains("git-tracked")
        );
        assert!(
            store
                .clear()
                .expect_err("tracked path must be detected when directory is missing")
                .contains("git-tracked")
        );
        assert!(
            store
                .store("still-forbidden")
                .expect_err("tracked path must not recreate the credential directory")
                .contains("git-tracked")
        );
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
