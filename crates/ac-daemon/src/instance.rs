//! Auxiliary single-instance lockfile (spike #14 §5.2 step 2).
//!
//! The socket endpoint is the primary guard: a client that reaches a
//! responding daemon delegates to it. The lockfile is the fallback for the
//! window where the socket is absent or stale — it is held with an exclusive
//! OS file lock (`flock` on POSIX, `LockFileEx` on Windows via `fs4`) and
//! records the holder PID so contenders can distinguish a live daemon from
//! a stale file.
//!
//! The handshake-based liveness check and spawn-on-demand flow are issue
//! #16; this module provides only the lock primitive and PID inspection.

use std::fs::File;
#[cfg(unix)]
use std::fs::OpenOptions;
use std::io::{self, Read};
#[cfg(unix)]
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use fs4::fs_std::FileExt;

/// Result of attempting to become the single daemon instance.
#[derive(Debug)]
pub enum AcquireOutcome {
    /// This process now holds the instance lock.
    Acquired(InstanceLock),
    /// Another process holds the lock. `holder_pid` is read from the
    /// lockfile and may be stale or absent; callers should confirm liveness
    /// (and ultimately the endpoint handshake) before deciding.
    Contended { holder_pid: Option<u32> },
}

/// An exclusive hold on the daemon instance lockfile.
///
/// Dropping releases the OS-level lock. The file itself is left in place:
/// removing it after unlocking would race with a contender that already
/// opened the same inode, letting two processes believe they hold distinct
/// locks.
#[derive(Debug)]
pub struct InstanceLock {
    #[cfg(unix)]
    file: File,
    #[cfg(windows)]
    mutex: usize,
    path: PathBuf,
}

impl InstanceLock {
    /// Path of the lockfile this guard holds.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Attempts to acquire the instance lock without blocking.
    ///
    /// On success the file is truncated and the current PID written, so a
    /// later contender can read the holder PID. On contention the holder
    /// PID recorded in the file is returned for stale-lock inspection.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when the file cannot be opened
    /// or the lock cannot be queried.
    #[cfg(unix)]
    pub fn try_acquire(path: &Path) -> io::Result<AcquireOutcome> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;

        if !file.try_lock_exclusive()? {
            return Ok(AcquireOutcome::Contended {
                holder_pid: read_holder_pid(&file),
            });
        }

        let mut file = file;
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        write!(file, "{}", std::process::id())?;
        file.flush()?;

        Ok(AcquireOutcome::Acquired(Self {
            file,
            path: path.to_path_buf(),
        }))
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
// Named mutexes are the Windows single-instance primitive; the Win32
// bindings have no safe std equivalent (ADR-0006 Phase 2).
mod win32 {
    use std::io;
    use std::path::Path;

    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::System::Threading::{
        CreateMutexW, GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_TERMINATE, ReleaseMutex, TerminateProcess, WaitForSingleObject,
    };
    use windows::core::PCWSTR;

    const STILL_ACTIVE: u32 = 259;
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// FNV-1a 64-bit over the path bytes — stable per lockfile path.
    fn scoped_hash(path: &Path) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in path.as_os_str().as_encoded_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    fn mutex_name(path: &Path) -> String {
        format!("Local\\ac-instance-{:016x}", scoped_hash(path))
    }

    /// Creates (or opens) the per-endpoint mutex and tries to take it
    /// without blocking. `Ok(Some)` = acquired, `Ok(None)` = held by a
    /// live contender.
    pub fn try_lock(path: &Path) -> io::Result<Option<usize>> {
        let name = wide(&mutex_name(path));
        // SAFETY: `name` is NUL-terminated; the returned handle is
        // owned and closed via `unlock`/`close`.
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }
            .map_err(|err| io::Error::other(err.to_string()))?;
        // SAFETY: `handle` is a live mutex.
        let event = unsafe { WaitForSingleObject(handle, 0) };
        match event {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Some(handle.0 as usize)),
            WAIT_TIMEOUT => {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                Ok(None)
            }
            _ => {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                Err(io::Error::other(format!(
                    "WaitForSingleObject on instance mutex failed: {event:?}"
                )))
            }
        }
    }

    /// Releases the mutex and closes its handle.
    pub fn unlock(handle: usize) {
        let handle = HANDLE(handle as *mut core::ffi::c_void);
        unsafe {
            let _ = ReleaseMutex(handle);
            let _ = CloseHandle(handle);
        }
    }

    /// Reports whether `pid` currently exists. `ERROR_ACCESS_DENIED`
    /// counts as alive (process exists, owned by another user); a
    /// terminated-but-still-referenced process reports its exit code.
    pub fn pid_alive(pid: u32) -> bool {
        // SAFETY: `pid` is a plain process id; a failed open maps to
        // the liveness answer below.
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return false;
        };
        let mut code = 0u32;
        let alive = unsafe { GetExitCodeProcess(handle, std::ptr::from_mut(&mut code)) }
            .is_ok_and(|()| code == STILL_ACTIVE);
        unsafe {
            let _ = CloseHandle(handle);
        }
        alive
    }

    /// Terminates `pid` unconditionally (no graceful-signal equivalent
    /// on Windows; the daemon installs no signal handler anyway).
    pub fn terminate(pid: u32) -> io::Result<()> {
        force_kill(pid)
    }

    /// Terminates `pid` unconditionally.
    pub fn force_kill(pid: u32) -> io::Result<()> {
        let handle = unsafe {
            OpenProcess(PROCESS_TERMINATE, false, pid)
                .map_err(|err| io::Error::other(err.to_string()))?
        };
        let result = unsafe { TerminateProcess(handle, 1) };
        unsafe {
            let _ = CloseHandle(handle);
        }
        result.map_err(|err| io::Error::other(err.to_string()))
    }
}

#[cfg(windows)]
impl InstanceLock {
    /// Attempts to acquire the instance lock without blocking.
    ///
    /// On success the lockfile records the current PID (plain write —
    /// unlike the POSIX path there is no byte-range lock on it, so
    /// contenders can read the holder PID freely). On contention the
    /// recorded holder PID is returned for stale-lock inspection.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when the mutex cannot be
    /// created or the PID cannot be recorded.
    pub fn try_acquire(path: &Path) -> io::Result<AcquireOutcome> {
        match win32::try_lock(path)? {
            Some(mutex) => {
                if let Err(err) = std::fs::write(path, std::process::id().to_string()) {
                    win32::unlock(mutex);
                    return Err(err);
                }
                Ok(AcquireOutcome::Acquired(Self {
                    mutex,
                    path: path.to_path_buf(),
                }))
            }
            None => Ok(AcquireOutcome::Contended {
                holder_pid: holder_pid(path).ok().flatten(),
            }),
        }
    }
}

#[cfg(unix)]
impl Drop for InstanceLock {
    fn drop(&mut self) {
        // fs4's unlock, not std's `File::unlock` (stable since 1.89; our
        // MSRV is 1.85).
        let _ = FileExt::unlock(&self.file);
    }
}

#[cfg(windows)]
impl Drop for InstanceLock {
    fn drop(&mut self) {
        win32::unlock(self.mutex);
    }
}

/// Reads the holder PID recorded in the lockfile without touching the
/// lock itself.
///
/// Used by clients deciding whether a daemon is mid-startup (lock held,
/// socket not yet bound) and by contenders checking for a stale lock.
/// The returned PID may belong to a dead process — pair with
/// [`pid_alive`] and the endpoint handshake per spike #14 §5.2.
///
/// # Errors
///
/// Returns the underlying [`io::Error`] when the file cannot be opened.
/// A missing or unparsable PID yields `Ok(None)`.
pub fn holder_pid(path: &Path) -> io::Result<Option<u32>> {
    let mut contents = String::new();
    match File::open(path) {
        Ok(mut file) => {
            file.read_to_string(&mut contents)?;
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    }
    Ok(contents.trim().parse().ok())
}

#[cfg(unix)]
fn read_holder_pid(file: &File) -> Option<u32> {
    let mut contents = String::new();
    File::try_clone(file)
        .ok()?
        .read_to_string(&mut contents)
        .ok()?;
    contents.trim().parse().ok()
}

/// Sends `SIGTERM` to `pid`, requesting termination. The daemon has no
/// signal handler, so this ends the process promptly; in-flight eval
/// runs are recovered by the next daemon start (AC-06).
///
/// # Errors
///
/// Returns the underlying [`io::Error`] when `pid` is out of range or
/// the signal cannot be delivered (e.g. `ESRCH` for a dead process).
#[cfg(unix)]
pub fn terminate(pid: u32) -> io::Result<()> {
    signal(pid, nix::sys::signal::Signal::SIGTERM)
}

/// Sends `SIGKILL` to `pid`. Last resort for a daemon that survived
/// [`terminate`]; unlike `SIGTERM` it cannot be caught or ignored.
///
/// # Errors
///
/// Returns the underlying [`io::Error`] when `pid` is out of range or
/// the signal cannot be delivered.
#[cfg(unix)]
pub fn force_kill(pid: u32) -> io::Result<()> {
    signal(pid, nix::sys::signal::Signal::SIGKILL)
}

/// Windows has no signal delivery; termination is unconditional
/// (`TerminateProcess`). The daemon installs no signal handler, so the
/// TERM-then-KILL escalation in `daemon stop` collapses to one call.
///
/// # Errors
///
/// Returns the underlying [`io::Error`] when the process cannot be
/// opened or terminated.
#[cfg(windows)]
pub fn terminate(pid: u32) -> io::Result<()> {
    win32::terminate(pid)
}

/// See [`terminate`] — identical on Windows.
///
/// # Errors
///
/// Same as [`terminate`].
#[cfg(windows)]
pub fn force_kill(pid: u32) -> io::Result<()> {
    win32::force_kill(pid)
}

#[cfg(unix)]
fn signal(pid: u32, sig: nix::sys::signal::Signal) -> io::Result<()> {
    use nix::sys::signal::kill;
    use nix::unistd::Pid;

    // pid 0 targets the caller's whole process group in kill(2); a
    // recorded holder pid of 0 is corrupt, never a real daemon.
    let pid = i32::try_from(pid)
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "pid out of range"))?;
    kill(Pid::from_raw(pid), sig).map_err(|err| io::Error::from_raw_os_error(err as i32))
}

/// Reports whether a process with `pid` currently exists.
///
/// `EPERM` counts as alive: the process exists but is owned by another
/// user. PID reuse can still produce false positives, which is why spike
/// #14 pairs this check with the endpoint handshake rather than relying on
/// the PID alone.
///
/// Windows process inspection uses `OpenProcess` + exit-code polling
/// (ADR-0006 Phase 2).
#[cfg(windows)]
#[must_use]
pub fn pid_alive(pid: u32) -> bool {
    win32::pid_alive(pid)
}

/// Only available on Unix; Windows process inspection is a Phase 2 concern
/// (ADR-0006).
#[cfg(unix)]
#[must_use]
pub fn pid_alive(pid: u32) -> bool {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    match kill(Pid::from_raw(pid), None::<Signal>) {
        // EPERM means the process exists but belongs to another user.
        Ok(()) | Err(nix::errno::Errno::EPERM) => true,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Windows `LockFileEx` byte-range locks are mandatory: reads through
    // another handle fail with ERROR_LOCK_VIOLATION while the lock is
    // held, so the holder PID cannot be inspected cross-handle. POSIX
    // advisory `flock` permits it; the Windows read path is a Phase 2
    // design concern (see docs/platforms.md).
    #[cfg(any(unix, windows))]
    #[test]
    fn first_acquire_wins_and_records_pid() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock_path = dir.path().join("ac.lock");

        let AcquireOutcome::Acquired(lock) =
            InstanceLock::try_acquire(&lock_path).expect("acquire")
        else {
            panic!("first acquire must succeed");
        };
        assert_eq!(lock.path(), lock_path);

        let contents = std::fs::read_to_string(&lock_path).expect("read lockfile");
        assert_eq!(contents.trim(), std::process::id().to_string());
    }

    #[cfg(unix)]
    #[test]
    fn second_acquire_is_contended_with_holder_pid() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock_path = dir.path().join("ac.lock");

        let AcquireOutcome::Acquired(_lock) =
            InstanceLock::try_acquire(&lock_path).expect("acquire")
        else {
            panic!("first acquire must succeed");
        };

        let outcome = InstanceLock::try_acquire(&lock_path).expect("second acquire");
        let AcquireOutcome::Contended { holder_pid } = outcome else {
            panic!("second acquire must contend");
        };
        assert_eq!(holder_pid, Some(std::process::id()));
    }

    #[test]
    fn lock_releases_on_drop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock_path = dir.path().join("ac.lock");

        {
            let AcquireOutcome::Acquired(_lock) =
                InstanceLock::try_acquire(&lock_path).expect("acquire")
            else {
                panic!("first acquire must succeed");
            };
        }

        let outcome = InstanceLock::try_acquire(&lock_path).expect("reacquire");
        assert!(matches!(outcome, AcquireOutcome::Acquired(_)));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn holder_pid_reads_without_locking() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock_path = dir.path().join("ac.lock");

        assert_eq!(holder_pid(&lock_path).expect("inspect"), None);

        let AcquireOutcome::Acquired(_lock) =
            InstanceLock::try_acquire(&lock_path).expect("acquire")
        else {
            panic!("first acquire must succeed");
        };
        assert_eq!(
            holder_pid(&lock_path).expect("inspect"),
            Some(std::process::id())
        );
    }

    #[cfg(unix)]
    #[test]
    fn contended_lock_reports_none_without_pid_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock_path = dir.path().join("ac.lock");
        // Simulate a foreign holder that never wrote a PID.
        let foreign = File::create(&lock_path).expect("create");
        foreign.try_lock_exclusive().expect("foreign lock");

        let outcome = InstanceLock::try_acquire(&lock_path).expect("acquire");
        let AcquireOutcome::Contended { holder_pid } = outcome else {
            panic!("must contend");
        };
        assert_eq!(holder_pid, None);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn pid_alive_detects_self_and_corpses() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(u32::MAX));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn signals_reject_out_of_range_pids() {
        assert!(terminate(u32::MAX).is_err());
        assert!(force_kill(u32::MAX).is_err());
    }
}
