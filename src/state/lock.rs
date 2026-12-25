//! Inter-process lock for contest-project mutations / `credentials/session.json`
//! read-modify-write sections.
//!
//! `atc join`/`atc get` rewrite contest packages (manifests, problem
//! directories) — a sequence another `atc` process can interleave
//! with. The same applies to every `session.json` mutation.
//!
//! The lock is an OS-level advisory lock (`flock(2)` on Unix,
//! `LockFileEx` on Windows via `fs4`) on a persistent lockfile
//! (`.atc/workspace.lock`, `.atc/credentials/session.lock`). The kernel
//! holds it for the owning file descriptor: it survives holder
//! pauses and elapsed time, is released automatically on process
//! death (even `SIGKILL`), and cannot be stolen by stale-file
//! reclamation. The lockfile itself is never deleted — removing it
//! would let a second acquirer lock a different inode.
//!
//! Holders keep the lock only for fast file sections (no network
//! I/O), so the wait bound is generous; contention fails after
//! [`WAIT_LIMIT`] instead of queueing forever.

use std::fs::{self, OpenOptions};
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::error::{AppError, Result, io};
use crate::state::WorkspaceRoot;

/// Total time to wait for a contended lock before failing.
const WAIT_LIMIT: Duration = Duration::from_secs(60);
/// Pause between acquire attempts.
const RETRY: Duration = Duration::from_millis(50);
/// Total time to wait for a contended submit lock. Unlike the
/// state/credential locks, the guarded section spans network I/O
/// (baseline fetch, POST, id discovery), so the bound is larger.
const SUBMIT_WAIT_LIMIT: Duration = Duration::from_secs(180);

/// Held OS lock; closing the file on drop releases it for other
/// threads and processes.
#[derive(Debug)]
pub(crate) struct FileLock {
    // Held only for its lock: dropping the file closes the
    // descriptor and releases the OS lock.
    #[allow(dead_code)]
    file: fs::File,
}

/// Lock guarding `workspace state` read-modify-write sections.
pub(crate) type StateLock = FileLock;

/// Lock guarding `credentials/session.json` read-modify-write
/// sections.
pub(crate) type CredentialsLock = FileLock;

/// Acquires the workspace lock, waiting up to [`WAIT_LIMIT`] for
/// a live holder.
///
/// # Errors
///
/// I/O failures, or [`AppError::env`] when the lock stays contended.
pub(crate) fn lock_state(root: &WorkspaceRoot) -> Result<StateLock> {
    let path = root.atc_dir.join("workspace.lock");
    root.check_state_path(&path)?;
    acquire_file_lock(
        &path,
        WAIT_LIMIT,
        "another atc command is updating workspace state; retry shortly",
    )
}

/// Acquires the credentials lock (`credentials/session.lock`),
/// serializing every `session.json` mutation across threads and
/// processes. Hold it only for file operations — never across network
/// I/O.
///
/// # Errors
///
/// I/O failures, or [`AppError::env`] when the lock stays contended.
pub(crate) fn lock_credentials(root: &WorkspaceRoot) -> Result<CredentialsLock> {
    let dir = root.credentials_dir();
    root.check_state_path(&dir.join("session.lock"))?;
    fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
    acquire_file_lock(
        &dir.join("session.lock"),
        WAIT_LIMIT,
        "another atc command is updating credentials; retry shortly",
    )
}

/// Lock serializing the `submissions/me` baseline → POST →
/// submission-id discovery section for one `(contest, task)` pair
/// across CLI/TUI processes and threads (#768). Without it a second
/// same-task submit can interleave between the baseline snapshot
/// and the POST, making the new row unprovable.
///
/// Unlike [`lock_state`]/[`lock_credentials`] this lock
/// intentionally spans network I/O — that span IS the critical
/// section. It is per task, so submits for other tasks and all
/// non-submit operations proceed normally. Browser submits on the
/// same account/task are outside its reach.
///
/// # Errors
///
/// I/O failures, or [`AppError::env`] when the lock stays contended.
pub(crate) fn lock_submit(root: &WorkspaceRoot, contest: &str, task: &str) -> Result<FileLock> {
    submit_lock(root, contest, task, SUBMIT_WAIT_LIMIT)
}

/// [`lock_submit`] with an explicit wait bound (tests use short
/// ones).
#[cfg(test)]
fn lock_submit_within(
    root: &WorkspaceRoot,
    contest: &str,
    task: &str,
    wait_limit: Duration,
) -> Result<FileLock> {
    submit_lock(root, contest, task, wait_limit)
}

fn submit_lock(
    root: &WorkspaceRoot,
    contest: &str,
    task: &str,
    wait_limit: Duration,
) -> Result<FileLock> {
    let dir = root.atc_dir.join("submit");
    let lock_path = dir.join(submit_lock_name(contest, task));
    root.check_state_path(&lock_path)?;
    fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
    ensure_submit_ignored(root)?;
    acquire_file_lock(
        &lock_path,
        wait_limit,
        &format!("another atc submit for {contest}/{task} is in progress; retry shortly"),
    )
}

/// Keeps `.atc/submit/` out of `git status` for workspaces created
/// before `submit/` entered the init template (#768). Existing
/// `.atc/.gitignore` lines — including custom entries — are
/// preserved; only a missing `submit/` pattern is appended. When
/// the file itself is absent the canonical runtime ignore set is
/// restored. Already-covered files are left untouched.
fn ensure_submit_ignored(root: &WorkspaceRoot) -> Result<()> {
    let atc_dir = &root.atc_dir;
    let path = atc_dir.join(".gitignore");
    root.check_state_path(&path)?;
    let existing = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(io(&path, e)),
    };
    if gitignore_covers_submit(&existing) {
        return Ok(());
    }
    let mut text = existing;
    if text.is_empty() {
        // Canonical set already includes `submit/`.
        text.push_str(crate::workspace::ATC_GITIGNORE);
    } else {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("submit/\n");
    }
    fs::write(&path, text).map_err(|e| io(&path, e))
}

/// Whether `.atc/.gitignore` already ignores the `submit/` runtime
/// directory. Recognizes the common pattern spellings (`submit`,
/// `submit/`, `/submit/`, `submit/*`, `submit*`); anything else is
/// treated as uncovered and gets the explicit entry appended.
fn gitignore_covers_submit(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            return false;
        }
        let pattern = line.trim_start_matches('/');
        pattern
            .strip_prefix("submit")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/') || rest.starts_with('*'))
    })
}

/// Lockfile name for a `(contest, task)` pair; non-filename-safe
/// characters are folded so a tampered `problem.json` cannot escape
/// `.atc/submit/`.
fn submit_lock_name(contest: &str, task: &str) -> String {
    let clean = |value: &str| {
        value
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>()
    };
    format!("{}-{}.lock", clean(contest), clean(task))
}

/// [`lock_state`] with an explicit wait bound (tests use short ones).
#[cfg(test)]
fn lock_state_within(root: &WorkspaceRoot, wait_limit: Duration) -> Result<StateLock> {
    acquire_file_lock(
        &root.atc_dir.join("workspace.lock"),
        wait_limit,
        "another atc command is updating workspace state; retry shortly",
    )
}

/// Opens `path` (creating it when missing) and takes its exclusive
/// OS lock, retrying until `wait_limit` of contention elapses.
/// Shared primitive for callers outside this module (e.g. the
/// bridge-start election lock in `bridge::ensure`).
pub(crate) fn acquire_file_lock(path: &Path, wait_limit: Duration, busy: &str) -> Result<FileLock> {
    let deadline = Instant::now() + wait_limit;
    loop {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| io(path, e))?;
        // `fs4` explicitly: `std::fs::File::try_lock` exists on newer
        // toolchains but the package MSRV is older.
        match fs4::FileExt::try_lock(&file) {
            Ok(()) => return Ok(FileLock { file }),
            Err(fs4::TryLockError::WouldBlock) => {}
            Err(fs4::TryLockError::Error(e)) => return Err(io(path, e)),
        }
        if Instant::now() >= deadline {
            return Err(AppError::env(busy.to_owned()));
        }
        sleep(RETRY);
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;
    use crate::state::WorkspaceRoot;

    fn temp_root() -> (tempfile::TempDir, WorkspaceRoot) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let atc_dir = root.join(".atc");
        fs::create_dir_all(&atc_dir).expect("mkdir .atc");
        (dir, WorkspaceRoot { root, atc_dir })
    }

    #[test]
    fn lock_released_on_drop() {
        let (_dir, root) = temp_root();
        let lock = lock_state_within(&root, WAIT_LIMIT).expect("acquire");
        let path = root.atc_dir.join("workspace.lock");
        assert!(path.exists());
        drop(lock);
        // The lockfile persists by design; the OS lock is what was
        // released, so a fresh acquire succeeds immediately.
        lock_state_within(&root, Duration::from_millis(500)).expect("reacquire");
    }

    #[test]
    fn stale_lockfile_without_holder_is_reacquirable() {
        let (_dir, root) = temp_root();
        let path = root.atc_dir.join("workspace.lock");
        // A leftover lockfile from a dead process holds no OS lock.
        fs::write(&path, "old").expect("write lock");
        let old = SystemTime::now() - Duration::from_secs(3600);
        fs::File::options()
            .write(true)
            .open(&path)
            .expect("open")
            .set_modified(old)
            .expect("set mtime");
        lock_state_within(&root, Duration::from_millis(500)).expect("reclaim");
    }

    #[test]
    fn contended_lock_times_out_while_holder_lives() {
        // A live holder — including one merely paused — keeps
        // exclusivity; waiters fail after the bound instead of
        // stealing the lock.
        let (_dir, root) = temp_root();
        let _held = lock_state_within(&root, WAIT_LIMIT).expect("acquire");
        let err = lock_state_within(&root, Duration::from_millis(200))
            .expect_err("contended lock must fail");
        assert!(err.to_string().contains("workspace state"));
    }

    #[test]
    fn multiple_waiters_serialize() {
        let (_dir, root) = temp_root();
        let root = std::sync::Arc::new(root);
        let held = lock_state_within(&root, WAIT_LIMIT).expect("acquire");
        let mut handles = Vec::new();
        for _ in 0..2 {
            let root = std::sync::Arc::clone(&root);
            handles.push(std::thread::spawn(move || {
                lock_state_within(&root, Duration::from_secs(10)).is_ok()
            }));
        }
        // Let the waiters park, then release: both must acquire in
        // turn rather than failing or sharing the lock.
        std::thread::sleep(Duration::from_millis(200));
        drop(held);
        for handle in handles {
            assert!(handle.join().expect("join"), "waiter must acquire");
        }
    }

    #[test]
    fn submit_lock_serializes_same_task_only() {
        // The (contest, task) pair is the exclusion unit: a second
        // submit for the SAME task waits, while a different task and
        // a different contest proceed independently (#768).
        let (_dir, root) = temp_root();
        let held = lock_submit_within(&root, "abc351", "abc351_a", WAIT_LIMIT)
            .expect("acquire same-task lock");
        assert!(
            lock_submit_within(&root, "abc351", "abc351_a", Duration::from_millis(200)).is_err(),
            "same-task submit must contend"
        );
        lock_submit_within(&root, "abc351", "abc351_b", WAIT_LIMIT)
            .expect("different task must not contend");
        lock_submit_within(&root, "abc352", "abc351_a", WAIT_LIMIT)
            .expect("different contest must not contend");
        drop(held);
        lock_submit_within(&root, "abc351", "abc351_a", WAIT_LIMIT)
            .expect("reacquire after release");
    }

    #[test]
    fn submit_lock_name_sanitizes_unsafe_characters() {
        assert_eq!(
            submit_lock_name("abc351", "abc351_a"),
            "abc351-abc351_a.lock"
        );
        assert_eq!(submit_lock_name("a/b", "../x"), "a_b-___x.lock");
    }

    /// Upgrade fixture (#768): a workspace initialized before
    /// `submit/` entered the `.atc/.gitignore` template. The submit
    /// lock must append the missing entry without disturbing
    /// existing or custom lines, and the runtime lockfile must be
    /// ignored by git.
    #[test]
    fn submit_lock_covers_pre_rc2_workspace_gitignore() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let atc_dir = root.join(".atc");
        fs::create_dir_all(&atc_dir).expect("mkdir .atc");
        let legacy = "credentials/\nbridge.json\nactivities/\nresults/\ncache/\nworkspace.lock\ncustom.ignore\n";
        fs::write(atc_dir.join(".gitignore"), legacy).expect("write gitignore");
        let project = WorkspaceRoot {
            root: root.clone(),
            atc_dir,
        };
        let _lock =
            lock_submit_within(&project, "abc351", "abc351_a", WAIT_LIMIT).expect("acquire");
        let updated = fs::read_to_string(project.atc_dir.join(".gitignore")).expect("read");
        assert!(updated.starts_with(legacy), "existing entries preserved");
        assert!(updated.lines().any(|l| l.trim() == "submit/"));
        git_check_ignore(&root, ".atc/submit/abc351-abc351_a.lock");
    }

    #[test]
    fn submit_lock_restores_missing_gitignore() {
        let (_dir, root) = temp_root();
        let _lock = lock_submit_within(&root, "abc351", "abc351_a", WAIT_LIMIT).expect("acquire");
        let text = fs::read_to_string(root.atc_dir.join(".gitignore")).expect("read");
        assert_eq!(text, crate::workspace::ATC_GITIGNORE);
    }

    #[test]
    fn submit_lock_leaves_covered_gitignore_untouched() {
        let (_dir, root) = temp_root();
        let custom = "# my notes\nsubmit\ncustom.ignore\n";
        fs::write(root.atc_dir.join(".gitignore"), custom).expect("write");
        let _lock = lock_submit_within(&root, "abc351", "abc351_a", WAIT_LIMIT).expect("acquire");
        let text = fs::read_to_string(root.atc_dir.join(".gitignore")).expect("read");
        assert_eq!(text, custom);
    }

    #[test]
    fn gitignore_coverage_recognizes_common_spellings() {
        for covered in [
            "submit/\n",
            "submit\n",
            "/submit/\n",
            "submit/*\n",
            "submit*\n",
        ] {
            assert!(gitignore_covers_submit(covered), "{covered:?}");
        }
        for uncovered in [
            "",
            "credentials/\n",
            "# submit/\n",
            "!submit/\n",
            "submission/\n",
            "submissions/\n",
        ] {
            assert!(!gitignore_covers_submit(uncovered), "{uncovered:?}");
        }
    }

    /// Asserts git ignores `path` inside `root` (a fresh repo).
    fn git_check_ignore(root: &Path, path: &str) {
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .expect("git init");
        assert!(status.success());
        let out = std::process::Command::new("git")
            .args(["check-ignore", path])
            .current_dir(root)
            .output()
            .expect("git check-ignore");
        assert!(
            out.status.success(),
            "git check-ignore {path} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Child-process half of [`lock_survives_abnormal_holder_exit`]:
    /// acquire the lock named by `ATC_LOCK_CHILD_PATH`, signal
    /// readiness, then sleep until killed.
    #[test]
    fn lock_child_holder() {
        let Ok(path) = std::env::var("ATC_LOCK_CHILD_PATH") else {
            return;
        };
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .expect("open lock");
        fs4::FileExt::lock(&file).expect("lock");
        std::fs::write(format!("{path}.ready"), "").expect("ready");
        std::thread::sleep(Duration::from_secs(300));
    }

    #[test]
    fn lock_survives_abnormal_holder_exit() {
        let exe = std::env::current_exe().expect("test exe");
        let (_dir, root) = temp_root();
        let lock_path = root.atc_dir.join("workspace.lock");
        let mut child = std::process::Command::new(exe)
            .args([
                "state::lock::tests::lock_child_holder",
                "--exact",
                "--nocapture",
            ])
            .env("ATC_LOCK_CHILD_PATH", &lock_path)
            .spawn()
            .expect("spawn child");
        // Wait for the child to report it holds the lock.
        let ready = std::path::PathBuf::from(format!("{}.ready", lock_path.display()));
        let deadline = Instant::now() + Duration::from_secs(15);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "child never locked");
            std::thread::sleep(Duration::from_millis(20));
        }
        child.kill().expect("kill child");
        child.wait().expect("reap child");
        // The kernel released the dead holder's lock: acquire must
        // succeed promptly even though the lockfile still exists.
        lock_state_within(&root, Duration::from_secs(5)).expect("acquire after death");
        let _ = std::fs::remove_file(&ready);
    }
}
