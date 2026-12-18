//! Turn-taking child-process runner for interactive solvers (issue
//! #503, local-first §9.1).
//!
//! Unlike [`JobSpec`](ac_services::jobs::JobSpec) — which carries one
//! stdin payload to completion — an interactive solver exchanges
//! turns: the driver writes a response, flushes, then reads whatever
//! the solver prints next. [`SolverProcess`] therefore exposes
//! incremental stdin writes and cumulative stdout/stderr snapshots
//! instead of one-shot logs.
//!
//! Discipline kept from the job runner (ADR-0005):
//!
//! - the child environment is scrubbed to the platform allowlist via
//!   [`apply_scrubbed_env`](ac_services::jobs::apply_scrubbed_env);
//! - stdout+stderr are capped ([`Limits::max_output_bytes`]);
//! - wall-clock timeout and cancellation kill the child, which is
//!   always reaped before the runner reports;
//! - on Unix the child leads its own process group so kill reaches
//!   grandchildren.
//!
//! stdin/stdout/stderr stay strictly separate: solver prompts never
//! mix with user input or diagnostics.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// How the solver binary is invoked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SolverSpec {
    /// Executable path or program name resolved by the OS.
    pub program: PathBuf,
    /// Arguments passed after `program`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Working directory; `None` inherits the caller's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    /// Extra environment on top of the scrubbed base env.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Runtime limits for one interactive process.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Cap on *each* of stdout and stderr. `None` is uncapped.
    pub max_output_bytes: Option<u64>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_output_bytes: Some(64 * 1024 * 1024),
        }
    }
}

/// How the solver process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitInfo {
    /// Process exit code, when it exited normally.
    pub code: Option<i32>,
    /// Terminating signal, when killed by one (Unix).
    pub signal: Option<i32>,
    /// Wall-clock time from spawn to reap.
    pub wall_time: Duration,
    /// `true` when the runner killed the process (cancel/timeout/limit).
    pub killed: bool,
}

/// Grow-only byte sink shared with the pump threads.
struct OutputBuffer {
    state: Mutex<BufferState>,
}

struct BufferState {
    bytes: Vec<u8>,
    /// Set once `max_output_bytes` was exceeded; further bytes are
    /// dropped but already-buffered bytes stay available.
    limit_exceeded: bool,
}

impl OutputBuffer {
    fn new() -> Self {
        Self {
            state: Mutex::new(BufferState {
                bytes: Vec::new(),
                limit_exceeded: false,
            }),
        }
    }

    fn push(&self, chunk: &[u8], cap: Option<u64>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.limit_exceeded {
            let room = cap.map_or(usize::MAX, |max| usize::try_from(max).unwrap_or(usize::MAX));
            let remaining = room.saturating_sub(state.bytes.len());
            if chunk.len() > remaining {
                state.bytes.extend_from_slice(&chunk[..remaining]);
                state.limit_exceeded = true;
            } else {
                state.bytes.extend_from_slice(chunk);
            }
        }
    }

    /// Total buffered bytes (never exceeds the cap).
    fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .bytes
            .len()
    }

    /// Bytes from `offset` onward; empty when `offset` is past the end.
    fn since(&self, offset: usize) -> Vec<u8> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .bytes
            .get(offset.min(state.bytes.len())..)
            .unwrap_or(&[])
            .to_vec()
    }

    fn limit_exceeded(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .limit_exceeded
    }
}

/// A spawned interactive solver with incremental I/O.
pub struct SolverProcess {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    stdout: Arc<OutputBuffer>,
    stderr: Arc<OutputBuffer>,
    started: Instant,
    pid: u32,
    stdout_offset: Mutex<usize>,
    stderr_offset: Mutex<usize>,
    killed: AtomicBool,
}

impl SolverProcess {
    /// Spawns `spec` with piped stdio and the scrubbed environment.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when the process cannot be
    /// spawned or its pipes cannot be set up.
    pub fn spawn(spec: &SolverSpec, limits: Limits) -> io::Result<Self> {
        let mut command = Command::new(&spec.program);
        command.args(&spec.args);
        if let Some(cwd) = &spec.cwd {
            command.current_dir(cwd);
        }
        ac_services::jobs::apply_scrubbed_env(&mut command, &spec.env);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command.spawn()?;
        let pid = child.id();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let stdin = child.stdin.take();
        let stdout = Arc::new(OutputBuffer::new());
        let stderr = Arc::new(OutputBuffer::new());
        // The pump threads detach on drop; they exit when the pipes
        // close at child exit.
        if let Some(pipe) = stdout_pipe {
            let _ = pump(pipe, Arc::clone(&stdout), limits.max_output_bytes);
        }
        if let Some(pipe) = stderr_pipe {
            let _ = pump(pipe, Arc::clone(&stderr), limits.max_output_bytes);
        }
        Ok(Self {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            stdout,
            stderr,
            started: Instant::now(),
            pid,
            stdout_offset: Mutex::new(0),
            stderr_offset: Mutex::new(0),
            killed: AtomicBool::new(false),
        })
    }

    /// Writes `bytes` to the solver's stdin and flushes. The caller is
    /// responsible for turn framing (typically a trailing newline).
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::BrokenPipe`] when the solver already closed
    /// stdin or exited.
    pub fn send(&self, bytes: &[u8]) -> io::Result<()> {
        let mut guard = self.stdin.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(stdin) = guard.as_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "solver stdin is closed",
            ));
        };
        stdin.write_all(bytes)?;
        stdin.flush()
    }

    /// Closes the solver's stdin (EOF). Idempotent.
    pub fn close_stdin(&self) {
        let mut guard = self.stdin.lock().unwrap_or_else(PoisonError::into_inner);
        guard.take();
    }

    /// Total solver-stdout bytes buffered so far.
    pub fn stdout_len(&self) -> usize {
        self.stdout.len()
    }

    /// Total solver-stderr bytes buffered so far.
    pub fn stderr_len(&self) -> usize {
        self.stderr.len()
    }

    /// Solver stdout bytes from `offset` onward.
    pub fn stdout_since(&self, offset: usize) -> Vec<u8> {
        self.stdout.since(offset)
    }

    /// Advances and returns solver stdout bytes not yet consumed by
    /// [`Self::take_stdout`].
    pub fn take_stdout(&self) -> Vec<u8> {
        let mut offset = self
            .stdout_offset
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let bytes = self.stdout.since(*offset);
        *offset = self.stdout.len();
        bytes
    }

    /// Advances and returns solver stderr bytes not yet consumed.
    pub fn take_stderr(&self) -> Vec<u8> {
        let mut offset = self
            .stderr_offset
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let bytes = self.stderr.since(*offset);
        *offset = self.stderr.len();
        bytes
    }

    /// `true` once either output stream exceeded its cap.
    pub fn output_limit_exceeded(&self) -> bool {
        self.stdout.limit_exceeded() || self.stderr.limit_exceeded()
    }

    /// Non-blocking exit check.
    pub fn poll_exit(&self) -> Option<ExitInfo> {
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        match child.try_wait() {
            Ok(Some(status)) => Some(self.exit_info(status)),
            _ => None,
        }
    }

    /// Waits up to `timeout` for the solver to exit.
    pub fn wait_exit(&self, timeout: Duration) -> Option<ExitInfo> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(info) = self.poll_exit() {
                return Some(info);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Kills the solver (process group on Unix, direct child
    /// elsewhere) and reaps it. Returns the final [`ExitInfo`];
    /// `killed` is set so callers can distinguish runner-initiated
    /// termination from solver failure.
    pub fn kill(&self) -> Option<ExitInfo> {
        self.killed.store(true, Ordering::Relaxed);
        kill_pid(self.pid);
        {
            let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = child.kill();
        }
        // Give the child a moment to die, then force-reap via wait.
        self.wait_exit(Duration::from_secs(5))
            .or_else(|| self.reap_blocking())
    }

    fn reap_blocking(&self) -> Option<ExitInfo> {
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        child.wait().ok().map(|status| self.exit_info(status))
    }

    fn exit_info(&self, status: ExitStatus) -> ExitInfo {
        ExitInfo {
            code: status.code(),
            signal: exit_signal(status),
            wall_time: self.started.elapsed(),
            killed: self.killed.load(Ordering::Relaxed),
        }
    }
}

impl Drop for SolverProcess {
    fn drop(&mut self) {
        // Safety net: never leave a solver running because a driver
        // forgot to kill or reap it.
        if self.poll_exit().is_none() {
            let _ = self.kill();
        }
    }
}

fn pump(
    pipe: impl Read + Send + 'static,
    buffer: Arc<OutputBuffer>,
    cap: Option<u64>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = pipe;
        let mut chunk = [0_u8; 8 * 1024];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => buffer.push(&chunk[..read], cap),
            }
        }
    })
}

#[cfg(unix)]
fn kill_pid(pid: u32) {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;
    if let Ok(pid) = i32::try_from(pid) {
        let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_pid(_pid: u32) {
    // Process-tree kill is a Phase 2 seam (ADR-0006); the direct child
    // is killed through `Child::kill` in `SolverProcess::kill` callers.
}

#[cfg(unix)]
fn exit_signal(status: ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.signal()
}

#[cfg(not(unix))]
fn exit_signal(_status: ExitStatus) -> Option<i32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(program: &str, args: &[&str]) -> SolverSpec {
        SolverSpec {
            program: PathBuf::from(program),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            cwd: None,
            env: BTreeMap::new(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn echoes_turns_and_records_exit() {
        let proc = SolverProcess::spawn(
            &spec("cat", &[]),
            Limits {
                max_output_bytes: Some(1 << 20),
            },
        )
        .expect("spawn cat");
        proc.send(b"hello\n").expect("send");
        proc.send(b"world\n").expect("send");
        proc.close_stdin();
        let exit = proc.wait_exit(Duration::from_secs(5)).expect("exit");
        assert_eq!(exit.code, Some(0));
        assert!(!exit.killed);
        let out = proc.stdout_since(0);
        assert_eq!(out, b"hello\nworld\n");
    }

    #[cfg(unix)]
    #[test]
    fn output_limit_is_flagged() {
        let proc = SolverProcess::spawn(
            &spec("yes", &[]),
            Limits {
                max_output_bytes: Some(1024),
            },
        )
        .expect("spawn yes");
        // `yes` floods stdout; the cap must trip quickly.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !proc.output_limit_exceeded() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(proc.output_limit_exceeded());
        let _ = proc.kill();
    }

    #[cfg(unix)]
    #[test]
    fn kill_reaps_and_marks_killed() {
        let proc =
            SolverProcess::spawn(&spec("sleep", &["30"]), Limits::default()).expect("spawn sleep");
        let exit = proc.kill().expect("kill");
        assert!(exit.killed);
        assert!(proc.poll_exit().is_some());
    }
}
