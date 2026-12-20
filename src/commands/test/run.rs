//! Single-case process execution for [`super::engine`]: spawn,
//! stdin feed, concurrent stdout/stderr drain, timeout kill.
//!
//! Split from `engine.rs` for the 500-line cap; the verdict logic
//! stays there.

use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::error::{AppError, Result, io};

use super::engine::CaseRun;

/// Runs `exe` once with `input` on stdin under `timeout`.
///
/// stdin is fed on a helper thread (#674) and stdout/stderr are
/// drained on helper threads for the whole run (#687): a solution
/// that stops reading stdin or writes more than the pipe buffer
/// would otherwise block in `write()` and never reach the timeout
/// check. The drain threads end at EOF — once every write end is
/// closed — which is also what bounds the post-kill join (#676:
/// grandchildren inheriting the pipes can still hold them open).
///
/// # Errors
///
/// Spawn/read/wait I/O failures.
pub(super) fn run_case(exe: &Path, input: &Path, timeout: Duration) -> Result<CaseRun> {
    let started = Instant::now();
    let data = fs::read(input).map_err(|e| io(input, e))?;
    let mut child: Child = Command::new(exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AppError::env(format!("cannot run {}: {e}", exe.display())))?;
    // Killing the child closes the pipe, so the writer exits with
    // EPIPE and is always joined before returning.
    let writer = child.stdin.take().map(|mut stdin| {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        })
    });
    let stdout_reader = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_reader = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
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
                let _ = join_writer(writer);
                let _ = join_reader(stdout_reader);
                let _ = join_reader(stderr_reader);
                return Err(AppError::env(format!(
                    "cannot wait for {}: {e}",
                    exe.display()
                )));
            }
        }
    };
    let stdout = join_reader(stdout_reader);
    let stderr = join_reader(stderr_reader);
    let _ = join_writer(writer);
    Ok(CaseRun {
        timed_out,
        exit_code: exit_status.and_then(|status| status.code()),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        elapsed: started.elapsed(),
    })
}

fn join_writer(handle: Option<std::thread::JoinHandle<()>>) -> Option<()> {
    handle.and_then(|h| h.join().ok())
}

fn join_reader(handle: Option<std::thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    handle.and_then(|h| h.join().ok()).unwrap_or_default()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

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
        let run = run_case(&script, &input, Duration::from_secs(1)).expect("run_case");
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

        let run = run_case(&script, &input, Duration::from_secs(30)).expect("run_case");
        assert!(!run.timed_out, "large output caused a false TLE");
        assert_eq!(run.exit_code, Some(0));
        assert!(run.stdout.len() > 500_000, "stdout was truncated");
    }
}
