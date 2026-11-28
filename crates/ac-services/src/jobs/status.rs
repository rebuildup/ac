//! Durable job state and progress reported by the job manager (C-06).

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use super::JobId;
use super::spec::JobSpec;

/// Lifecycle state of a managed job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    /// Accepted and waiting for a concurrency slot.
    #[default]
    Queued,
    /// A child process is alive and supervised.
    Running,
    /// The process exited successfully.
    Succeeded,
    /// The process failed, timed out, exceeded an output limit, or could not
    /// be started.
    Failed,
    /// Cancellation was requested and the process group was stopped.
    Cancelled,
    /// The daemon restarted and the recorded process could not be proven
    /// alive; partial results remain in the job log/progress fields.
    Lost,
}

impl JobState {
    /// Returns true for states that will not change without a new submission.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::Lost
        )
    }
}

/// Exit information captured when the child is reaped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobExit {
    /// Process exit code, if it exited normally.
    pub code: Option<i32>,
    /// Terminating signal number, if it was killed by a signal (Unix).
    pub signal: Option<i32>,
}

/// Resource measurements captured at reap time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobResourceUsage {
    /// Wall-clock duration from spawn to reap.
    pub wall_time: Duration,
    /// User CPU time reported by `wait4`/platform equivalent.
    pub user_cpu_time: Duration,
    /// System CPU time reported by `wait4`/platform equivalent.
    pub system_cpu_time: Duration,
    /// Peak resident set size in bytes.
    pub peak_rss_bytes: u64,
}

/// Live progress counters shared with the output readers.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JobProgress {
    /// Bytes read from stdout.
    pub stdout_bytes: u64,
    /// Bytes read from stderr.
    pub stderr_bytes: u64,
    /// Combined stdout+stderr bytes.
    pub total_bytes: u64,
    /// Newline count across both streams.
    pub lines: u64,
    /// Optional percent derived from `JobLimits::progress_total_bytes`.
    pub percent: Option<f64>,
}

impl JobProgress {
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn record(
        &mut self,
        stream: OutputStream,
        bytes: u64,
        newlines: u64,
        total_bytes: Option<u64>,
    ) {
        match stream {
            OutputStream::Stdout => self.stdout_bytes += bytes,
            OutputStream::Stderr => self.stderr_bytes += bytes,
        }
        self.total_bytes += bytes;
        self.lines += newlines;
        self.percent = total_bytes.map(|total| {
            if total == 0 {
                0.0
            } else {
                ((self.total_bytes as f64 / total as f64) * 100.0).min(100.0)
            }
        });
    }
}

#[derive(Clone, Copy)]
pub(crate) enum OutputStream {
    Stdout,
    Stderr,
}

/// The durable record for one job. This is the shape a `JobStore`
/// implementation persists; issue #18 owns the concrete SQLite schema.
#[derive(Clone, Debug, PartialEq)]
pub struct JobRecord {
    /// Job identifier.
    pub id: JobId,
    /// Submission contract.
    pub spec: JobSpec,
    /// Current lifecycle state.
    pub state: JobState,
    /// OS process id while running, if known.
    pub pid: Option<u32>,
    /// OS-reported process start time used to guard against PID reuse during
    /// re-adoption.
    pub process_start_time: Option<SystemTime>,
    /// Directory containing this job's logs.
    pub log_dir: PathBuf,
    /// When the job was accepted by the manager.
    pub created_at: SystemTime,
    /// When the child process was spawned.
    pub started_at: Option<SystemTime>,
    /// When the job reached a terminal state.
    pub finished_at: Option<SystemTime>,
    /// Exit information after reap.
    pub exit: Option<JobExit>,
    /// Resource measurements after reap.
    pub resources: Option<JobResourceUsage>,
    /// Latest progress counters.
    pub progress: JobProgress,
    /// Whether cancellation was requested.
    pub cancel_requested: bool,
    /// Human-readable failure/cancellation detail.
    pub error: Option<String>,
}

impl JobRecord {
    /// Creates a queued record for `id`/`spec` with logs under `log_dir`.
    #[must_use]
    pub fn queued(id: JobId, spec: JobSpec, log_dir: PathBuf) -> Self {
        Self {
            id,
            spec,
            state: JobState::Queued,
            pid: None,
            process_start_time: None,
            log_dir,
            created_at: SystemTime::now(),
            started_at: None,
            finished_at: None,
            exit: None,
            resources: None,
            progress: JobProgress::default(),
            cancel_requested: false,
            error: None,
        }
    }
}
