//! Project-local path resolution for persistent state.
//!
//! ac-owned state lives inside the owning competitive-programming project
//! under `<project>/.ac`. The project root is identified only by the
//! explicit marker `<project>/.ac/project.json`; Git roots, `$HOME`, and
//! incidental cwd are never consulted. See ADR-0003 and issue #480.
//!
//! Layout under the project `.ac` directory:
//!
//! ```text
//! <project>/.ac/
//!   project.json     project-root marker (created by `ac project init`)
//!   state.db         SQLite metadata (WAL: state.db-wal, state.db-shm)
//!   files/           file source-of-truth artifacts referenced by the DB
//!   jobs/            job working areas
//!   workspaces/      generated contest/problem workspaces
//!   cache/           official-data and analysis caches
//!   tmp/             owner-cleaned ephemeral work areas
//!   tokens/          user-managed credential material (for example Dropbox)
//!   credentials/     ac-managed session credential (owner-only file)
//!   analyze-reports/ retained analysis reports
//!   tui-theme        client-local TUI theme override
//!   ac.sock          per-project daemon endpoint
//!   ac.lock          per-project single-instance lockfile
//! ```

use std::io;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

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

    /// `AtCoder` session credential file managed by `ac login`
    /// (ADR-0019): `<dir>/credentials/atcoder-session.json`.
    #[must_use]
    pub fn session_credential_file(&self) -> PathBuf {
        self.dir.join("credentials").join("atcoder-session.json")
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

/// Resolved ownership boundary for one ac project.
///
/// `root` is the canonical project root; `ac_dir` is the single ac-owned
/// directory inside it. All daemon state, IPC endpoints, caches, job areas,
/// generated workspaces, and client-local ac files derive from `ac_dir`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectPaths {
    /// Canonical project root containing `.ac/`.
    pub root: PathBuf,
    /// The ac-owned directory inside `root`.
    pub ac_dir: PathBuf,
    /// Project-root marker file.
    pub marker: PathBuf,
    /// Persistent data layout rooted at `ac_dir`.
    pub data: DataPaths,
}

impl ProjectPaths {
    /// Directory name ac uses inside a project root.
    pub const AC_DIR: &'static str = ".ac";
    /// Marker file name inside `.ac/`.
    pub const MARKER_FILE: &'static str = "project.json";
    /// Marker payload written by [`ProjectPaths::init`].
    const MARKER_BODY: &'static str = "{\"format_version\":1,\"kind\":\"ac-project\"}\n";

    /// Opens an already-initialized project root.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::NotFound`] when `root` is not a directory or
    /// does not contain `.ac/project.json`, and [`io::ErrorKind::InvalidData`]
    /// when the marker exists but is not the ac project marker.
    pub fn open(root: &Path) -> io::Result<Self> {
        let root = canonical_dir(root)?;
        let paths = Self::candidate(root);
        match marker_state(&paths)? {
            Some(true) => Ok(paths),
            Some(false) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is not an ac project marker", paths.marker.display()),
            )),
            None => Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "{} is not an ac project root; run `ac project init` there first",
                    paths.root.display()
                ),
            )),
        }
    }

    /// Builds paths for a project root without requiring the marker.
    /// Used by [`ProjectPaths::init`] and tests.
    #[must_use]
    pub fn candidate(root: PathBuf) -> Self {
        let ac_dir = root.join(Self::AC_DIR);
        let marker = ac_dir.join(Self::MARKER_FILE);
        Self {
            data: DataPaths::in_dir(ac_dir.clone()),
            root,
            ac_dir,
            marker,
        }
    }

    /// Initializes `root` as an ac project root.
    ///
    /// Creates `<root>/.ac/project.json` when absent and returns the resolved
    /// paths. Also backfills a self-contained `.ac/.gitignore` that keeps the
    /// state directory out of version control (ADR-0019). Existing markers,
    /// ignore files, and unrelated `.ac` contents are left untouched.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when the directory or marker
    /// cannot be created.
    pub fn init(root: &Path) -> io::Result<Self> {
        let root = canonical_dir(root)?;
        let paths = Self::candidate(root);
        ensure_real_ac_dir(&paths.ac_dir)?;
        create_private_dir(&paths.ac_dir)?;
        match marker_state(&paths)? {
            Some(true) => {
                // Re-running init on an existing project still backfills
                // the self-contained ignore file; it never overwrites.
                ensure_gitignore(&paths.ac_dir)?;
                Ok(paths)
            }
            Some(false) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} exists but is not an ac project marker; refusing to overwrite it",
                    paths.marker.display()
                ),
            )),
            None => {
                std::fs::write(&paths.marker, Self::MARKER_BODY)?;
                ensure_gitignore(&paths.ac_dir)?;
                Ok(paths)
            }
        }
    }

    /// Discovers the nearest ancestor of `cwd` that contains the project
    /// marker. Only ancestors of `cwd` are inspected; no sibling or child
    /// directory is scanned.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::NotFound`] when no ancestor is an ac project
    /// root, or the underlying [`io::Error`] when `cwd` cannot be resolved.
    pub fn discover(cwd: &Path) -> io::Result<Self> {
        let cwd = canonical_dir(cwd)?;
        for ancestor in cwd.ancestors() {
            let candidate = Self::candidate(ancestor.to_path_buf());
            match marker_state(&candidate)? {
                Some(true) => return Ok(candidate),
                Some(false) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "{} exists but is not an ac project marker",
                            candidate.marker.display()
                        ),
                    ));
                }
                None => {}
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "no ac project root found from {}; run `ac project init` or pass --project",
                cwd.display()
            ),
        ))
    }

    /// Resolves the project for a command: an explicit `--project` path wins,
    /// otherwise the nearest marked ancestor of `cwd` is used.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when the explicit path is not an
    /// initialized project root or no ancestor marker exists.
    pub fn resolve(explicit: Option<&Path>, cwd: &Path) -> io::Result<Self> {
        match explicit {
            Some(path) => Self::open(path),
            None => Self::discover(cwd),
        }
    }

    /// Resolves the project for the current process.
    ///
    /// A process-local override set by [`set_project_override`] (the CLI's
    /// `--project` flag or the daemon spawn argument) wins over cwd
    /// discovery. The override is explicit input, not persisted state.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when no project can be resolved.
    pub fn resolve_current() -> io::Result<Self> {
        if let Some(path) = project_override() {
            return Self::open(&path);
        }
        Self::discover(&std::env::current_dir()?)
    }

    /// Stable identity of this project for daemon singleton checks
    /// (issue #516).
    ///
    /// The daemon endpoint, instance lock, and data store all derive
    /// from the canonical `ac_dir`, but path spelling alone cannot prove
    /// two resolutions name the same project (bind mounts, `--project`
    /// aliases that survive canonicalization differently per spawn path,
    /// or a foreign endpoint answering on a stale socket). The identity
    /// therefore prefers the filesystem identity of `.ac` — device +
    /// inode on Unix — which is invariant under every path alias, and
    /// falls back to the canonical `ac_dir` string when metadata is
    /// unavailable (non-Unix, or `.ac` not yet created).
    #[must_use]
    pub fn project_id(&self) -> String {
        project_id_for(&self.ac_dir)
    }
}

/// Computes the stable project identity for an `.ac` directory. See
/// [`ProjectPaths::project_id`].
#[must_use]
pub fn project_id_for(ac_dir: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = std::fs::metadata(ac_dir) {
            return format!("p-{:x}-{:x}", meta.dev(), meta.ino());
        }
    }
    format!("p-{}", ac_dir.display())
}

/// Returns whether `paths.marker` is absent (`None`), the ac project
/// marker (`Some(true)`), or a present non-marker value (`Some(false)`).
/// Symlinked `.ac`/marker paths are rejected so state cannot escape the
/// canonical project root through a link.
fn marker_state(paths: &ProjectPaths) -> io::Result<Option<bool>> {
    let ac_dir = match std::fs::symlink_metadata(&paths.ac_dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if ac_dir.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(".ac must not be a symlink: {}", paths.ac_dir.display()),
        ));
    }
    if !ac_dir.is_dir() {
        return Ok(None);
    }
    let meta = match std::fs::symlink_metadata(&paths.marker) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "project marker must not be a symlink: {}",
                paths.marker.display()
            ),
        ));
    }
    if !meta.is_file() {
        return Ok(Some(false));
    }
    let text = std::fs::read_to_string(&paths.marker)?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("cannot parse {}: {err}", paths.marker.display()),
        )
    })?;
    let valid = value.get("kind").and_then(serde_json::Value::as_str) == Some("ac-project")
        && value
            .get("format_version")
            .and_then(serde_json::Value::as_u64)
            == Some(1);
    Ok(Some(valid))
}

/// Rejects `.ac` paths that are not a real directory. A missing `.ac` is
/// fine; a symlink is never followed because it could place ac-owned state
/// outside the canonical project root.
fn ensure_real_ac_dir(ac_dir: &Path) -> io::Result<()> {
    let meta = match std::fs::symlink_metadata(ac_dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(".ac must not be a symlink: {}", ac_dir.display()),
        ));
    }
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!(".ac is not a directory: {}", ac_dir.display()),
        ));
    }
    Ok(())
}

fn canonical_dir(path: &Path) -> io::Result<PathBuf> {
    let canonical = std::fs::canonicalize(path)?;
    if !canonical.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("project root is not a directory: {}", canonical.display()),
        ));
    }
    Ok(canonical)
}

static PROJECT_OVERRIDE: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Sets the process-local explicit project root used by
/// [`ProjectPaths::resolve_current`]. `None` restores cwd discovery.
pub fn set_project_override(path: Option<PathBuf>) {
    if let Ok(mut guard) = PROJECT_OVERRIDE.write() {
        *guard = path;
    }
}

/// Returns the explicit project root override, if one was set.
#[must_use]
pub fn project_override() -> Option<PathBuf> {
    PROJECT_OVERRIDE.read().ok().and_then(|guard| guard.clone())
}

/// Returns `path` in canonical form with symbolic links resolved.
///
/// Relative paths are first made absolute. When the full path does not
/// exist, the deepest existing ancestor is canonicalized and the missing
/// tail is re-appended, so `/tmp/new/dir` still normalizes to
/// `/private/tmp/new/dir` on macOS. Identity comparisons (workspace
/// roots, work-unit bindings, hint paths) must run on this form because
/// the same directory reaches the daemon through different spellings.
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

/// Keeps `.ac/` out of version control without touching the project
/// root's own ignore files: a self-contained `.ac/.gitignore` ignores
/// everything inside the directory except itself. Written once by
/// [`ProjectPaths::init`]; an existing file is never overwritten.
fn ensure_gitignore(ac_dir: &Path) -> io::Result<()> {
    const GITIGNORE_BODY: &str = "*\n!.gitignore\n";
    let path = ac_dir.join(".gitignore");
    match std::fs::symlink_metadata(&path) {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => std::fs::write(&path, GITIGNORE_BODY),
        Err(err) => Err(err),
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
    fn in_dir_places_database_and_files_inside() {
        let paths = DataPaths::in_dir("/tmp/ac-data");
        assert_eq!(paths.dir, PathBuf::from("/tmp/ac-data"));
        assert_eq!(paths.database, PathBuf::from("/tmp/ac-data/state.db"));
        assert_eq!(paths.files, PathBuf::from("/tmp/ac-data/files"));
    }

    #[test]
    fn init_creates_marker_and_project_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("project");
        std::fs::create_dir(&root).expect("mkdir");
        let paths = ProjectPaths::init(&root).expect("init");
        assert!(paths.marker.is_file());
        assert_eq!(paths.data.dir, paths.ac_dir);
        assert_eq!(paths.data.database, paths.ac_dir.join("state.db"));
    }

    #[test]
    fn discover_finds_marked_ancestor_from_nested_cwd() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = ProjectPaths::init(dir.path()).expect("init");
        let nested = project.root.join("src").join("deep");
        std::fs::create_dir_all(&nested).expect("mkdir");
        let found = ProjectPaths::discover(&nested).expect("discover");
        assert_eq!(found.root, project.root);
    }

    #[test]
    fn discover_rejects_unmarked_tree() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = ProjectPaths::discover(dir.path()).expect_err("must fail");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn open_rejects_missing_marker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = ProjectPaths::open(dir.path()).expect_err("must fail");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn open_rejects_non_ac_marker_payload() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ac_dir = dir.path().join(ProjectPaths::AC_DIR);
        std::fs::create_dir(&ac_dir).expect("mkdir .ac");
        std::fs::write(ac_dir.join(ProjectPaths::MARKER_FILE), "{}").expect("marker");
        let err = ProjectPaths::open(dir.path()).expect_err("must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn init_refuses_to_overwrite_foreign_marker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ac_dir = dir.path().join(ProjectPaths::AC_DIR);
        std::fs::create_dir(&ac_dir).expect("mkdir .ac");
        let marker = ac_dir.join(ProjectPaths::MARKER_FILE);
        std::fs::write(&marker, "{\"kind\":\"other\"}").expect("marker");
        let err = ProjectPaths::init(dir.path()).expect_err("must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            std::fs::read_to_string(marker).expect("read"),
            "{\"kind\":\"other\"}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn open_rejects_symlinked_ac_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).expect("mkdir outside");
        std::fs::write(
            outside.join(ProjectPaths::MARKER_FILE),
            ProjectPaths::MARKER_BODY,
        )
        .expect("marker");
        std::os::unix::fs::symlink(&outside, dir.path().join(ProjectPaths::AC_DIR))
            .expect("symlink .ac");
        let err = ProjectPaths::open(dir.path()).expect_err("must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn explicit_resolution_ignores_cwd_discovery() {
        let first = tempfile::tempdir().expect("tempdir");
        let second = tempfile::tempdir().expect("tempdir");
        let first_project = ProjectPaths::init(first.path()).expect("init first");
        ProjectPaths::init(second.path()).expect("init second");
        let resolved = ProjectPaths::resolve(Some(first.path()), second.path()).expect("resolve");
        assert_eq!(resolved.root, first_project.root);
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

    #[cfg(unix)]
    #[test]
    fn ensure_dir_tightens_existing_directory_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = DataPaths::in_dir(dir.path().join("ac"));
        std::fs::create_dir(&paths.dir).expect("mkdir");
        std::fs::set_permissions(&paths.dir, std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
        paths.ensure_dir().expect("ensure_dir");
        let mode = std::fs::metadata(&paths.dir)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn init_writes_self_contained_gitignore_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = ProjectPaths::init(dir.path()).expect("init");
        let gitignore = project.ac_dir.join(".gitignore");
        assert_eq!(
            std::fs::read_to_string(&gitignore).expect("read"),
            "*\n!.gitignore\n"
        );
        // A second init must not clobber a user-edited ignore file.
        std::fs::write(&gitignore, "custom\n").expect("write");
        ProjectPaths::init(dir.path()).expect("re-init");
        assert_eq!(
            std::fs::read_to_string(&gitignore).expect("read"),
            "custom\n"
        );
    }

    #[test]
    fn session_credential_file_is_scoped_per_project() {
        // Project A/B isolation (issue #485): each project's credential
        // path derives from its own `.ac` data dir and never collides.
        let first = tempfile::tempdir().expect("tempdir");
        let second = tempfile::tempdir().expect("tempdir");
        let a = ProjectPaths::init(first.path()).expect("init a");
        let b = ProjectPaths::init(second.path()).expect("init b");
        let a_cred = a.data.session_credential_file();
        let b_cred = b.data.session_credential_file();
        assert_ne!(a_cred, b_cred);
        assert_eq!(
            a_cred,
            a.ac_dir.join("credentials").join("atcoder-session.json")
        );
        assert!(a_cred.starts_with(&a.ac_dir));
        assert!(b_cred.starts_with(&b.ac_dir));
    }
}
