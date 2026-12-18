//! Child-process runner: spawn, stdio pumping, limits, cancellation, and
//! reap with resource usage (C-06).
//!
//! Platform notes:
//! - Unix children are spawned as process-group leaders (`process_group(0)`)
//!   so cancellation kills the whole group, including grandchildren.
//! - Windows process-tree kill via Job Objects is a Phase 2 seam (ADR-0006);
//!   today `Child::kill` terminates only the direct child.
//! - `wait4` supplies per-child `rusage` on supported platforms; where it is
//!   unavailable the manager still records wall time and exit state.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use wait4::Wait4;

use super::spec::{JobSpec, StdinSpec};
use super::status::{JobExit, JobProgress, JobResourceUsage, OutputStream};

const POLL_INTERVAL: Duration = Duration::from_millis(10);
const KILL_REAP_TIMEOUT: Duration = Duration::from_secs(5);
const READ_BUFFER_SIZE: usize = 8 * 1024;

/// Shared output state between the runner and the job manager.
pub(crate) struct OutputState {
    pub(crate) progress: JobProgress,
    pub(crate) limit_exceeded: bool,
    pub(crate) max_output_bytes: Option<u64>,
}

impl OutputState {
    pub(crate) fn new(max_output_bytes: Option<u64>) -> Self {
        Self {
            progress: JobProgress::default(),
            limit_exceeded: false,
            max_output_bytes,
        }
    }
}

/// Why the runner stopped the child, or `Exited` for a natural exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopReason {
    Exited,
    TimedOut,
    Cancelled,
    OutputLimitExceeded,
}

/// Result of supervising one child process to reap.
pub(crate) struct RunOutcome {
    pub(crate) exit: JobExit,
    pub(crate) resources: JobResourceUsage,
    pub(crate) stop_reason: StopReason,
    pub(crate) error: Option<String>,
}

/// Runs `spec` to completion under `cancel`/`output`, writing stdout/stderr
/// logs under `log_dir`.
///
/// # Errors
///
/// Returns the underlying [`io::Error`] when the process cannot be spawned,
/// logs cannot be created, pipes fail, or the child cannot be reaped after a
/// kill request.
pub(crate) fn run_job(
    spec: &JobSpec,
    log_dir: &Path,
    cancel: &AtomicBool,
    output: &Arc<Mutex<OutputState>>,
    on_spawn: &dyn Fn(u32),
) -> io::Result<RunOutcome> {
    let stdout_path = log_dir.join("stdout.log");
    let stderr_path = log_dir.join("stderr.log");
    let stdout_log = File::create(&stdout_path)?;
    let stderr_log = File::create(&stderr_path)?;

    let mut command = Command::new(&spec.program);
    command.args(&spec.args);
    if let Some(cwd) = &spec.cwd {
        command.current_dir(cwd);
    }
    apply_scrubbed_env(&mut command, &spec.env);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);

    let mut child = command.spawn()?;
    let pid = child.id();
    on_spawn(pid);

    let started = Instant::now();
    let deadline = spec
        .limits
        .timeout
        .and_then(|timeout| started.checked_add(timeout));

    // `mut` is only needed on Unix, where the reap waiter joins `threads`.
    #[cfg(unix)]
    let mut threads = spawn_io_threads(&mut child, spec, output, stdout_log, stderr_log);
    #[cfg(not(unix))]
    let threads = spawn_io_threads(&mut child, spec, output, stdout_log, stderr_log);

    // `wait4` only exposes a blocking wait, so on Unix the child moves into a
    // waiter thread that reports `ResUse` over a channel; the loop below keeps
    // polling for cancellation, timeout, and the output cap. On other
    // platforms `try_wait` + `wait4` gives the same result without a thread.
    #[cfg(unix)]
    let (resuse, stop_reason) = {
        let (tx, rx) = std::sync::mpsc::channel();
        threads.push(std::thread::spawn(move || {
            let _ = tx.send(child.wait4());
        }));
        supervise_unix(&rx, pid, cancel, output, deadline)?
    };
    #[cfg(not(unix))]
    let (resuse, stop_reason) = supervise_native(&mut child, cancel, output, deadline)?;

    Ok(finish_run(&resuse, started, stop_reason, threads, spec))
}

fn stop_trigger(
    cancel: &AtomicBool,
    deadline: Option<Instant>,
    output: &Mutex<OutputState>,
) -> Option<StopReason> {
    if cancel.load(Ordering::Relaxed) {
        Some(StopReason::Cancelled)
    } else if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        Some(StopReason::TimedOut)
    } else if output.lock().is_ok_and(|state| state.limit_exceeded) {
        Some(StopReason::OutputLimitExceeded)
    } else {
        None
    }
}

#[cfg(unix)]
fn supervise_unix(
    rx: &std::sync::mpsc::Receiver<io::Result<wait4::ResUse>>,
    pid: u32,
    cancel: &AtomicBool,
    output: &Mutex<OutputState>,
    deadline: Option<Instant>,
) -> io::Result<(wait4::ResUse, StopReason)> {
    use std::sync::mpsc::RecvTimeoutError;

    loop {
        match rx.recv_timeout(POLL_INTERVAL) {
            Ok(result) => return result.map(|resuse| (resuse, StopReason::Exited)),
            Err(RecvTimeoutError::Timeout) => {
                if let Some(reason) = stop_trigger(cancel, deadline, output) {
                    terminate_pid(pid);
                    return reap_after_kill(rx, reason);
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "process waiter thread terminated",
                ));
            }
        }
    }
}

#[cfg(unix)]
fn reap_after_kill(
    rx: &std::sync::mpsc::Receiver<io::Result<wait4::ResUse>>,
    reason: StopReason,
) -> io::Result<(wait4::ResUse, StopReason)> {
    use std::sync::mpsc::RecvTimeoutError;

    match rx.recv_timeout(KILL_REAP_TIMEOUT) {
        Ok(result) => result.map(|resuse| (resuse, reason)),
        Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "child did not exit after kill",
        )),
    }
}

#[cfg(not(unix))]
fn supervise_native(
    child: &mut Child,
    cancel: &AtomicBool,
    output: &Mutex<OutputState>,
    deadline: Option<Instant>,
) -> io::Result<(wait4::ResUse, StopReason)> {
    let mut stop_reason = None;
    let mut killed_at = None;
    loop {
        if child.try_wait()?.is_some() {
            let resuse = child.wait4()?;
            return Ok((resuse, stop_reason.unwrap_or(StopReason::Exited)));
        }
        if stop_reason.is_none() {
            if let Some(reason) = stop_trigger(cancel, deadline, output) {
                stop_reason = Some(reason);
                terminate_child(child);
                killed_at = Some(Instant::now());
            }
        } else if killed_at.is_some_and(|at| at.elapsed() >= KILL_REAP_TIMEOUT) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "child did not exit after kill",
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn finish_run(
    resuse: &wait4::ResUse,
    started: Instant,
    stop_reason: StopReason,
    threads: Vec<JoinHandle<()>>,
    spec: &JobSpec,
) -> RunOutcome {
    for thread in threads {
        let _ = thread.join();
    }

    let status = resuse.status;
    let exit = JobExit {
        code: status.code(),
        signal: exit_signal(status),
    };
    let resources = JobResourceUsage {
        wall_time: started.elapsed(),
        user_cpu_time: resuse.rusage.utime,
        system_cpu_time: resuse.rusage.stime,
        peak_rss_bytes: resuse.rusage.maxrss,
    };
    let error = match stop_reason {
        StopReason::Exited => None,
        StopReason::TimedOut => spec
            .limits
            .timeout
            .map(|timeout| format!("timed out after {timeout:?}")),
        StopReason::Cancelled => Some("cancelled".to_owned()),
        StopReason::OutputLimitExceeded => Some("output limit exceeded".to_owned()),
    };
    RunOutcome {
        exit,
        resources,
        stop_reason,
        error,
    }
}

/// Spawns the stdin feeder and stdout/stderr log-pump threads for `child`.
fn spawn_io_threads(
    child: &mut Child,
    spec: &JobSpec,
    output: &Arc<Mutex<OutputState>>,
    stdout_log: File,
    stderr_log: File,
) -> Vec<JoinHandle<()>> {
    vec![
        spawn_stdin_feeder(child.stdin.take(), spec.stdin.clone()),
        spawn_output_reader(
            child.stdout.take(),
            stdout_log,
            OutputStream::Stdout,
            Arc::clone(output),
            spec.limits.progress_total_bytes,
        ),
        spawn_output_reader(
            child.stderr.take(),
            stderr_log,
            OutputStream::Stderr,
            Arc::clone(output),
            spec.limits.progress_total_bytes,
        ),
    ]
}

fn spawn_stdin_feeder(stdin: Option<ChildStdin>, spec_stdin: Option<StdinSpec>) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let Some(mut stdin) = stdin else {
            return;
        };
        let result = match spec_stdin {
            Some(StdinSpec::Bytes(bytes)) => stdin.write_all(&bytes),
            Some(StdinSpec::File(path)) => match File::open(path) {
                Ok(mut file) => io::copy(&mut file, &mut stdin).map(|_| ()),
                Err(_) => Ok(()),
            },
            None => Ok(()),
        };
        let _ = result;
    })
}

fn spawn_output_reader(
    pipe: Option<impl Read + Send + 'static>,
    log: File,
    stream: OutputStream,
    output: Arc<Mutex<OutputState>>,
    progress_total_bytes: Option<u64>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let Some(mut reader) = pipe else {
            return;
        };
        let mut writer = log;
        let mut buffer = vec![0_u8; READ_BUFFER_SIZE];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    let chunk = &buffer[..read];
                    let newlines = bytecount::count(chunk, b'\n') as u64;
                    let should_write = {
                        let Ok(mut state) = output.lock() else {
                            return;
                        };
                        if state.limit_exceeded {
                            false
                        } else {
                            state.progress.record(
                                stream,
                                read as u64,
                                newlines,
                                progress_total_bytes,
                            );
                            if state
                                .max_output_bytes
                                .is_some_and(|max| state.progress.total_bytes > max)
                            {
                                state.limit_exceeded = true;
                                false
                            } else {
                                true
                            }
                        }
                    };
                    if should_write {
                        let _ = writer.write_all(chunk);
                    }
                }
            }
        }
        let _ = writer.flush();
    })
}

#[cfg(unix)]
fn terminate_pid(pid: u32) {
    use nix::sys::signal::{Signal, kill, killpg};
    use nix::unistd::Pid;
    if let Ok(pid) = i32::try_from(pid) {
        let pid = Pid::from_raw(pid);
        if killpg(pid, Signal::SIGKILL).is_err() {
            let _ = kill(pid, Signal::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn terminate_child(child: &mut Child) {
    // Process-tree kill via Windows Job Objects is a Phase 2 seam (ADR-0006);
    // this terminates only the direct child.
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

/// Prepares `command` with the job runner's environment discipline:
/// `env_clear`, the platform allowlist, then `extra` overrides.
/// Synchronous one-shot spawns outside the [`JobManager`](crate::jobs::JobManager)
/// (e.g. toolset builds) reuse this so credential material never reaches
/// child processes (ADR-0005).
pub fn apply_scrubbed_env(command: &mut Command, extra: &BTreeMap<String, String>) {
    command.env_clear();
    for (key, value) in base_env() {
        command.env(key, value);
    }
    for (key, value) in extra {
        command.env(key, value);
    }
}

/// Environment variables a child may inherit from the daemon on Unix.
/// Everything else — including credential material — is stripped (ADR-0005).
#[cfg(unix)]
const ENV_ALLOWLIST_UNIX: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "COLORTERM",
    "TERMINFO",
    "TERMINFO_DIRS",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TMPDIR",
    "TMP",
    "TEMP",
    "XDG_RUNTIME_DIR",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "CARGO",
    "RUSTC",
    "RUSTDOC",
    "NO_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "FORCE_COLOR",
];

/// Environment variables a child may inherit from the daemon on Windows.
#[cfg(not(unix))]
const ENV_ALLOWLIST_WINDOWS: &[&str] = &[
    "PATH",
    "PATHEXT",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "USERPROFILE",
    "USERNAME",
    "USERDOMAIN",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "TEMP",
    "TMP",
    "OS",
    "COMSPEC",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "TERM",
    "COLORTERM",
    "LANG",
    "NO_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "FORCE_COLOR",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "CARGO",
    "RUSTC",
    "RUSTDOC",
];

#[cfg(unix)]
fn base_env() -> Vec<(String, OsString)> {
    collect_env(ENV_ALLOWLIST_UNIX)
}

#[cfg(not(unix))]
fn base_env() -> Vec<(String, OsString)> {
    collect_env(ENV_ALLOWLIST_WINDOWS)
}

fn collect_env(allowed: &[&str]) -> Vec<(String, OsString)> {
    allowed
        .iter()
        .filter_map(|name| std::env::var_os(name).map(|value| ((*name).to_owned(), value)))
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn child_env_is_scrubbed_to_allowlist() {
        let mut command = Command::new("true");
        let mut extra = BTreeMap::new();
        extra.insert("AC_JOB_TEST".to_owned(), "1".to_owned());
        apply_scrubbed_env(&mut command, &extra);

        let envs: Vec<(String, OsString)> = command
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|value| (key.to_string_lossy().into_owned(), value.to_os_string()))
            })
            .collect();

        for (key, _) in &envs {
            if key == "AC_JOB_TEST" {
                continue;
            }
            assert!(
                ENV_ALLOWLIST_UNIX.contains(&key.as_str()),
                "non-allowlisted variable reached child env: {key}"
            );
        }
        assert!(
            envs.iter()
                .any(|(key, value)| { key == "AC_JOB_TEST" && value == "1" })
        );
    }
}
