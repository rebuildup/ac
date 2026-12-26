//! Single-case process execution for [`super::engine`]: spawn,
//! stdin feed, concurrent stdout/stderr drain, timeout kill.
//!
//! Split from `engine.rs` for the 500-line cap; the verdict logic
//! stays there.

use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::{AppError, Result, io};

use super::engine::CaseRun;

/// Grace period for the drain threads to reach EOF after the child
/// is reaped. Normally EOF is immediate (the child's pipe ends close
/// with it); the bound exists for #676 — a grandchild inheriting the
/// stdout/stderr fds keeps them open, and joining the readers would
/// hang the case forever. Past the grace we keep the bytes drained
/// so far and detach the threads.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// One output pipe being drained on a helper thread into `buf`.
struct Drain {
    /// Bytes read so far (appended incrementally).
    buf: Arc<Mutex<Vec<u8>>>,
    /// `true` once the read loop hit EOF/error.
    done: Arc<AtomicBool>,
    /// Reader thread; detached when the grace period expires.
    #[allow(dead_code)]
    handle: std::thread::JoinHandle<()>,
}

impl Drain {
    /// Spawns a thread copying `pipe` into a shared buffer.
    fn spawn(mut pipe: impl Read + Send + 'static) -> Self {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        let (buf_thread, done_thread) = (Arc::clone(&buf), Arc::clone(&done));
        let handle = std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf_thread
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .extend_from_slice(&chunk[..n]),
                }
            }
            done_thread.store(true, Ordering::SeqCst);
        });
        Self { buf, done, handle }
    }

    /// `true` when the pipe reached EOF.
    fn finished(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    /// Drained bytes so far.
    fn take(&self) -> Vec<u8> {
        self.buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Runs `exe` once with `input` on stdin under `timeout`.
///
/// stdin is fed on a helper thread (#674) and stdout/stderr drain
/// concurrently (#687): a solution that stops reading stdin or
/// writes more than the pipe buffer would otherwise block in
/// `write()` and never reach the timeout check. The stdin writer is
/// detached — its result is unused and a grandchild holding the
/// read end open must not hang the case (#676).
///
/// # Errors
///
/// Spawn/read/wait I/O failures.
pub(super) fn run_case(exe: &Path, input: &Path, timeout: Duration) -> Result<CaseRun> {
    let started = Instant::now();
    let data = fs::read(input).map_err(|e| io(input, e))?;
    let input = String::from_utf8_lossy(&data).into_owned();
    let mut child: Child = Command::new(exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AppError::env(format!("cannot run {}: {e}", exe.display())))?;
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
    }
    let stdout = child.stdout.take().map(Drain::spawn);
    let stderr = child.stderr.take().map(Drain::spawn);
    let deadline = Instant::now() + timeout;
    let (timed_out, exit_status) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (false, Some(status)),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    break (true, child.wait().ok());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                return Err(AppError::env(format!(
                    "cannot wait for {}: {e}",
                    exe.display()
                )));
            }
        }
    };
    // The child is reaped; give the drains a bounded moment to reach
    // EOF, then keep whatever arrived (#676).
    let grace = Instant::now() + DRAIN_GRACE;
    while Instant::now() < grace
        && [stdout.as_ref(), stderr.as_ref()]
            .into_iter()
            .flatten()
            .any(|d| !d.finished())
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    let stdout_bytes = stdout.as_ref().map_or_else(Vec::new, Drain::take);
    let stderr_bytes = stderr.as_ref().map_or_else(Vec::new, Drain::take);
    Ok(CaseRun {
        input,
        timed_out,
        exit_code: exit_status.and_then(|status| status.code()),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        elapsed: started.elapsed(),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// `run_case` with a bounded retry for ETXTBSY (os error 26): on
    /// Linux a script exec'd immediately after `fs::write` can race
    /// the file close — observed on WSL/DrvFs under parallel tests.
    fn run_case_retry(exe: &Path, input: &Path, timeout: Duration) -> Result<CaseRun> {
        for attempt in 0..5 {
            match run_case(exe, input, timeout) {
                Err(err) if attempt < 4 && err.to_string().contains("os error 26") => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                result => return result,
            }
        }
        unreachable!("retry loop always returns")
    }

    /// Regression for #674: a solution that never reads stdin must not
    /// let `write_all` block past the case timeout.
    #[test]
    fn stdin_write_cannot_outlive_timeout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("sleep.sh");
        fs::write(&script, "#!/bin/sh\nexec sleep 30\n").expect("write script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");
        let input = dir.path().join("big.in");
        fs::write(&input, vec![b'x'; 1 << 20]).expect("write input");

        let started = Instant::now();
        let run = run_case_retry(&script, &input, Duration::from_secs(1)).expect("run_case");
        assert!(run.timed_out, "expected timeout verdict");
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "run_case blocked {:?}",
            started.elapsed()
        );
    }

    /// Regression for #687: output beyond the pipe buffer must be
    /// drained while the child runs — otherwise `write()` blocks,
    /// the process never exits, and a correct solution reports TLE.
    #[test]
    fn large_stdout_does_not_causes_false_tle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("verbose.sh");
        // ~800 KiB across 20k lines — far beyond any pipe buffer.
        fs::write(
            &script,
            "#!/bin/sh\nfor i in $(seq 1 20000); do echo 0123456789012345678901234567890123456789; done\nexit 0\n",
        )
        .expect("write script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");
        let input = dir.path().join("in.txt");
        fs::write(&input, "1\n").expect("write input");

        let run = run_case_retry(&script, &input, Duration::from_secs(30)).expect("run_case");
        assert!(!run.timed_out, "large output caused a false TLE");
        assert_eq!(run.exit_code, Some(0));
        assert!(run.stdout.len() > 500_000, "stdout was truncated");
    }

    /// Regression for #676: a grandchild inheriting stdout keeps the
    /// pipe open after the child is killed — `run_case` must still
    /// return within the drain grace instead of hanging on EOF.
    #[test]
    fn grandchild_holding_stdout_cannot_hang_run_case() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("parent.sh");
        // Parent spawns a grandchild that inherits stdout and sleeps
        // well past the case timeout, then the parent exits.
        fs::write(&script, "#!/bin/sh\n( sleep 60 ) &\nsleep 0.2\nexit 0\n").expect("write script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");
        let input = dir.path().join("in.txt");
        fs::write(&input, "1\n").expect("write input");

        let started = Instant::now();
        let run = run_case_retry(&script, &input, Duration::from_secs(30)).expect("run_case");
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "run_case hung on grandchild-held pipe: {:?}",
            started.elapsed()
        );
        let _ = run;
    }
}
