//! Supervised child-process execution for the Charon runner.
//!
//! This is a deliberately small, synchronous process supervisor — not a job
//! scheduler. It provides exactly what extraction needs:
//!
//! - wall-clock timeout and an optional shared cancellation flag
//!   ([`std::sync::atomic::AtomicBool`], the same primitive the job layer's
//!   cancel path drives — RA2-4 can hand one in without adaptation);
//! - combined stdout+stderr byte cap;
//! - process-group termination on Unix so `charon`'s `rustc`/`cargo`
//!   grandchildren die with it (mirrors `ac-services`' job runner);
//! - captured output for diagnostics.
//!
//! Memory limits are *not* enforced here: `wait4`-based `rusage` accounting
//! and RLIMIT enforcement belong to the job layer (`JobManager` already
//! records [`JobResourceUsage`](ac_services::jobs::JobResourceUsage)); the
//! [`crate::ExtractBudget::max_memory_bytes`] field is carried through the
//! API so RA2-4 can enforce it where the job substrate lives.

use std::io::{self, Read};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How frequently the supervisor polls the child.
const POLL_INTERVAL: Duration = Duration::from_millis(10);
/// Grace period for the child to exit after SIGKILL before giving up on
/// `wait` (the kill itself is not blockable, so this only bounds pathological
/// unreaped states).
const REAP_TIMEOUT: Duration = Duration::from_secs(10);

/// Why the supervisor stopped the child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The child exited on its own.
    Exited,
    /// The wall-clock budget was exceeded.
    TimedOut,
    /// The shared cancel flag was raised.
    Cancelled,
    /// Combined output exceeded the byte cap.
    OutputLimitExceeded,
}

/// Resource/time budget for one supervised run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunBudget {
    /// Wall-clock limit.
    pub timeout: Duration,
    /// Combined stdout+stderr byte cap.
    pub max_output_bytes: u64,
}

impl Default for RunBudget {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(600),
            max_output_bytes: 32 * 1024 * 1024,
        }
    }
}

/// What to execute.
#[derive(Debug, Clone)]
pub struct RunSpec {
    /// Executable path or program name.
    pub program: PathBuf,
    /// Arguments after `program`.
    pub args: Vec<String>,
    /// Working directory; `None` inherits ours.
    pub cwd: Option<PathBuf>,
    /// Extra environment variables applied on top of the inherited
    /// environment. Credential scrubbing is the job layer's concern
    /// (`JobSpec::env` discipline), not this runner's.
    pub env: Vec<(String, String)>,
}

impl RunSpec {
    /// A spec for `program` with no args.
    #[must_use]
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
        }
    }

    /// Sets arguments.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    /// Sets the working directory.
    #[must_use]
    pub fn cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// Adds one environment variable.
    #[must_use]
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }
}

/// Result of a supervised run.
#[derive(Debug)]
pub struct RunOutput {
    /// Exit code, when the child exited normally.
    pub exit_code: Option<i32>,
    /// Terminating signal, on Unix.
    pub signal: Option<i32>,
    /// Captured stdout (capped).
    pub stdout: Vec<u8>,
    /// Captured stderr (capped).
    pub stderr: Vec<u8>,
    /// Why the run ended.
    pub stop_reason: StopReason,
    /// Wall-clock elapsed.
    pub elapsed: Duration,
    /// Whether the output cap was hit (the run was then aborted).
    pub output_limited: bool,
    /// The configured combined-output cap, for error reporting.
    pub output_cap: u64,
    /// The configured wall-clock budget, for error reporting.
    pub timeout: Duration,
}

impl RunOutput {
    /// Whether the child exited with status 0.
    #[must_use]
    pub fn status_success(&self) -> bool {
        self.stop_reason == StopReason::Exited && self.exit_code == Some(0)
    }
}

/// Runs `spec` under `budget`, polling `cancel` (when provided) every
/// [`POLL_INTERVAL`].
///
/// # Errors
///
/// Returns the underlying [`io::Error`] when the child cannot be spawned,
/// its pipes cannot be set up, or it cannot be reaped.
pub fn run(
    spec: &RunSpec,
    budget: &RunBudget,
    cancel: Option<&AtomicBool>,
) -> io::Result<RunOutput> {
    let started = Instant::now();
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = &spec.cwd {
        command.current_dir(cwd);
    }
    for (key, value) in &spec.env {
        command.env(key, value);
    }
    prepare_process_group(&mut command);

    let mut child = command.spawn()?;
    let stdout = child.stdout.take().ok_or_else(|| {
        io::Error::new(io::ErrorKind::BrokenPipe, "child stdout pipe unavailable")
    })?;
    let stderr = child.stderr.take().ok_or_else(|| {
        io::Error::new(io::ErrorKind::BrokenPipe, "child stderr pipe unavailable")
    })?;

    let shared = Arc::new(SharedOutput {
        total: AtomicU64::new(0),
        limited: AtomicBool::new(false),
        cap: budget.max_output_bytes,
    });
    let stdout_sink = Arc::new(Mutex::new(Vec::new()));
    let stderr_sink = Arc::new(Mutex::new(Vec::new()));
    let readers = vec![
        spawn_reader(stdout, Arc::clone(&shared), Arc::clone(&stdout_sink)),
        spawn_reader(stderr, Arc::clone(&shared), Arc::clone(&stderr_sink)),
    ];

    let stop_reason = supervise(&mut child, budget, cancel, &shared.limited, started);
    let status = reap(&mut child, stop_reason);
    let (stdout_bytes, stderr_bytes) = join_readers(readers, &stdout_sink, &stderr_sink);

    let (exit_code, signal) = match status {
        Some(status) => (status.code(), exit_signal(status)),
        None => (None, None),
    };
    Ok(RunOutput {
        exit_code,
        signal,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
        stop_reason,
        elapsed: started.elapsed(),
        output_limited: shared.limited.load(Ordering::Relaxed),
        output_cap: budget.max_output_bytes,
        timeout: budget.timeout,
    })
}

fn supervise(
    child: &mut Child,
    budget: &RunBudget,
    cancel: Option<&AtomicBool>,
    output_limited: &AtomicBool,
    started: Instant,
) -> StopReason {
    loop {
        match child.try_wait() {
            // A failed wait is treated like an observed exit; reap()
            // reports whatever status it can still collect.
            Ok(Some(_)) | Err(_) => return StopReason::Exited,
            Ok(None) => {}
        }
        if output_limited.load(Ordering::Relaxed) {
            terminate(child);
            return StopReason::OutputLimitExceeded;
        }
        if started.elapsed() >= budget.timeout {
            terminate(child);
            return StopReason::TimedOut;
        }
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            terminate(child);
            return StopReason::Cancelled;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn reap(child: &mut Child, stop_reason: StopReason) -> Option<ExitStatus> {
    if stop_reason == StopReason::Exited {
        // try_wait already observed the exit; wait() returns it immediately.
        return child.wait().ok();
    }
    // After SIGKILL the child is already doomed; bound the reap defensively.
    let deadline = Instant::now() + REAP_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL_INTERVAL),
            _ => return None,
        }
    }
}

struct SharedOutput {
    total: AtomicU64,
    limited: AtomicBool,
    cap: u64,
}

fn spawn_reader<R: Read + Send + 'static>(
    mut reader: R,
    shared: Arc<SharedOutput>,
    sink: Arc<Mutex<Vec<u8>>>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8 * 1024];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let chunk = &buffer[..n];
                    let previous = shared.total.fetch_add(n as u64, Ordering::Relaxed);
                    let over = previous.saturating_add(n as u64) > shared.cap;
                    if over {
                        shared.limited.store(true, Ordering::Relaxed);
                    }
                    // Retain at most up to the cap so a runaway child cannot
                    // grow memory without bound even if it exits before the
                    // supervisor's next poll.
                    let keep = if over {
                        usize::try_from(shared.cap.saturating_sub(previous).min(n as u64))
                            .unwrap_or(usize::MAX)
                    } else {
                        n
                    };
                    if keep > 0 {
                        if let Ok(mut guard) = sink.lock() {
                            guard.extend_from_slice(&chunk[..keep]);
                        }
                    }
                }
            }
        }
    })
}

fn join_readers(
    readers: Vec<JoinHandle<()>>,
    stdout_sink: &Arc<Mutex<Vec<u8>>>,
    stderr_sink: &Arc<Mutex<Vec<u8>>>,
) -> (Vec<u8>, Vec<u8>) {
    for reader in readers {
        let _ = reader.join();
    }
    let stdout = stdout_sink.lock().map(|g| g.clone()).unwrap_or_default();
    let stderr = stderr_sink.lock().map(|g| g.clone()).unwrap_or_default();
    (stdout, stderr)
}

#[cfg(unix)]
fn prepare_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(not(unix))]
fn prepare_process_group(_command: &mut Command) {}

#[cfg(unix)]
fn terminate(child: &mut Child) {
    use nix::sys::signal::{Signal, kill, killpg};
    use nix::unistd::Pid;
    if let Ok(pid) = i32::try_from(child.id()) {
        let pid = Pid::from_raw(pid);
        // The child is a process-group leader; kill the whole group so
        // charon's rustc/cargo grandchildren die too.
        if killpg(pid, Signal::SIGKILL).is_err() {
            let _ = kill(pid, Signal::SIGKILL);
        }
    }
    let _ = child.wait();
}

#[cfg(not(unix))]
fn terminate(child: &mut Child) {
    // Process-tree kill is a Phase-2 seam (ADR-0006); this terminates only
    // the direct child.
    let _ = child.kill();
}

fn exit_signal(status: ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal()
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::sync::atomic::AtomicBool;

    #[cfg(unix)]
    fn sh(script: &str) -> RunSpec {
        RunSpec::new("/bin/sh").args(["-c", script])
    }

    #[test]
    #[cfg(unix)]
    fn captures_output_and_exit_code() {
        let output = run(
            &sh("echo out; echo err >&2; exit 3"),
            &RunBudget::default(),
            None,
        )
        .unwrap();
        assert_eq!(output.stop_reason, StopReason::Exited);
        assert_eq!(output.exit_code, Some(3));
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "out");
        assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), "err");
        assert!(!output.status_success());
    }

    #[test]
    #[cfg(unix)]
    fn timeout_kills_long_run() {
        let budget = RunBudget {
            timeout: Duration::from_millis(200),
            max_output_bytes: 1 << 20,
        };
        let output = run(&sh("sleep 30"), &budget, None).unwrap();
        assert_eq!(output.stop_reason, StopReason::TimedOut);
        assert!(output.elapsed < Duration::from_secs(10));
    }

    #[test]
    #[cfg(unix)]
    fn cancel_flag_stops_run() {
        let cancel = AtomicBool::new(false);
        let flag = Arc::new(cancel);
        let flag2 = Arc::clone(&flag);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            flag2.store(true, Ordering::Relaxed);
        });
        let output = run(
            &sh("sleep 30"),
            &RunBudget {
                timeout: Duration::from_secs(30),
                max_output_bytes: 1 << 20,
            },
            Some(flag.as_ref()),
        )
        .unwrap();
        assert_eq!(output.stop_reason, StopReason::Cancelled);
    }

    #[test]
    #[cfg(unix)]
    fn output_cap_aborts_run() {
        let budget = RunBudget {
            timeout: Duration::from_secs(30),
            max_output_bytes: 1024,
        };
        // An infinite producer guarantees the cap is hit while the child is
        // still running, so the supervisor must abort it.
        let output = run(&sh("while true; do echo x; done"), &budget, None).unwrap();
        assert_eq!(output.stop_reason, StopReason::OutputLimitExceeded);
        assert!(output.output_limited);
    }
}
