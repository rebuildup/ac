//! Inter-process lock for `state.json` read-modify-write sections.
//!
//! `ac join` loads `state.json`, allocates slugs, materializes files,
//! and saves — a sequence another `ac` process can interleave with,
//! silently dropping problems (lost update) or double-allocating a
//! slug. The lock is a `create_new` lockfile (`.ac/state.lock`)
//! holding a unix-ms timestamp: a lock older than [`STALE_AFTER`] is
//! presumed abandoned by a dead process and may be removed. Holders
//! keep it only for the fast commit section (no network I/O), so the
//! wait bound is generous.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::activity::now_ms;
use crate::error::{AppError, Result, io};
use crate::state::Project;

/// A lockfile older than this is treated as abandoned.
const STALE_AFTER: Duration = Duration::from_secs(30);
/// Total time to wait for a contended lock before failing.
const WAIT_LIMIT: Duration = Duration::from_secs(60);
/// Pause between acquire attempts.
const RETRY: Duration = Duration::from_millis(50);

/// Held lockfile; removing the file on drop releases the lock for
/// other threads and processes.
#[derive(Debug)]
pub(crate) struct FileLock {
    path: PathBuf,
}

/// Lock guarding `state.json` read-modify-write sections.
pub(crate) type StateLock = FileLock;

/// Lock guarding `credentials/session.json` read-modify-write
/// sections.
pub(crate) type CredentialsLock = FileLock;

/// Acquires the project state lock, waiting up to [`WAIT_LIMIT`] for
/// a live holder and reclaiming locks older than [`STALE_AFTER`].
///
/// # Errors
///
/// I/O failures, or [`AppError::env`] when the lock stays contended.
pub(crate) fn lock_state(project: &Project) -> Result<StateLock> {
    acquire(
        &project.ac_dir.join("state.lock"),
        STALE_AFTER,
        WAIT_LIMIT,
        "another ac command is updating state.json; retry shortly",
    )
}

/// Acquires the project credentials lock (`credentials/session.lock`),
/// serializing every `session.json` mutation across threads and
/// processes. Hold it only for file operations — never across network
/// I/O.
///
/// # Errors
///
/// I/O failures, or [`AppError::env`] when the lock stays contended.
pub(crate) fn lock_credentials(project: &Project) -> Result<CredentialsLock> {
    let dir = project.credentials_dir();
    fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
    acquire(
        &dir.join("session.lock"),
        STALE_AFTER,
        WAIT_LIMIT,
        "another ac command is updating credentials; retry shortly",
    )
}

/// [`lock_state`] with explicit bounds (tests use short ones).
#[cfg(test)]
fn lock_state_within(
    project: &Project,
    stale_after: Duration,
    wait_limit: Duration,
) -> Result<StateLock> {
    acquire(
        &project.ac_dir.join("state.lock"),
        stale_after,
        wait_limit,
        "another ac command is updating state.json; retry shortly",
    )
}

/// Creates `path` as a lockfile, reclaiming it when older than
/// `stale_after` and failing after `wait_limit` of contention.
fn acquire(
    path: &std::path::Path,
    stale_after: Duration,
    wait_limit: Duration,
    busy: &str,
) -> Result<FileLock> {
    let deadline = Instant::now() + wait_limit;
    loop {
        match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(mut file) => {
                let _ = writeln!(file, "{}", now_ms());
                return Ok(FileLock {
                    path: path.to_path_buf(),
                });
            }
            Err(err) if is_contention(&err) => {
                if lock_stale(path, stale_after) {
                    let _ = fs::remove_file(path);
                    continue;
                }
                if Instant::now() >= deadline {
                    return Err(AppError::env(busy.to_owned()));
                }
                sleep(RETRY);
            }
            Err(err) => return Err(io(path, err)),
        }
    }
}

/// `true` when `err` means "the lockfile exists but is momentarily
/// unusable" — plain `AlreadyExists` plus the Windows
/// delete-pending / sharing-violation family that `create_new`
/// surfaces while a concurrent holder's `remove_file` is still in
/// flight (`ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION`,
/// `ERROR_LOCK_VIOLATION`, `ERROR_DELETE_PENDING` and the
/// already-exists variants).
fn is_contention(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::AlreadyExists || windows_contention(err)
}

/// Windows-only contention OS errors; always `false` elsewhere.
#[cfg(windows)]
fn windows_contention(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(5 | 32 | 33 | 80 | 183 | 303))
}

/// Windows-only contention OS errors; always `false` elsewhere.
#[cfg(not(windows))]
fn windows_contention(_err: &std::io::Error) -> bool {
    false
}

/// `true` when the lockfile's mtime is older than `stale_after`
/// (or unreadable — the file vanished or is being recreated).
fn lock_stale(path: &std::path::Path, stale_after: Duration) -> bool {
    let Ok(modified) = fs::metadata(path).and_then(|m| m.modified()) else {
        return true;
    };
    let Ok(age) = modified.elapsed() else {
        return true;
    };
    age > stale_after
}

impl Drop for StateLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;
    use crate::state::Project;

    fn project() -> (tempfile::TempDir, Project) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let ac_dir = root.join(".ac");
        fs::create_dir_all(&ac_dir).expect("mkdir .ac");
        (dir, Project { root, ac_dir })
    }

    #[test]
    fn lock_released_on_drop() {
        let (_dir, project) = project();
        let lock = lock_state_within(&project, STALE_AFTER, WAIT_LIMIT).expect("acquire");
        let path = project.ac_dir.join("state.lock");
        assert!(path.exists());
        drop(lock);
        assert!(!path.exists());
    }

    #[test]
    fn stale_lock_is_reclaimed() {
        let (_dir, project) = project();
        let path = project.ac_dir.join("state.lock");
        fs::write(&path, "old").expect("write lock");
        let old = SystemTime::now() - Duration::from_secs(120);
        fs::File::options()
            .write(true)
            .open(&path)
            .expect("open")
            .set_modified(old)
            .expect("set mtime");
        let lock =
            lock_state_within(&project, STALE_AFTER, Duration::from_secs(2)).expect("reclaim");
        drop(lock);
    }

    #[test]
    fn fresh_lock_times_out() {
        let (_dir, project) = project();
        let _held = lock_state_within(&project, STALE_AFTER, WAIT_LIMIT).expect("acquire");
        let err = lock_state_within(&project, STALE_AFTER, Duration::from_millis(200))
            .expect_err("contended lock must fail");
        assert!(err.to_string().contains("state.json"));
    }
}
