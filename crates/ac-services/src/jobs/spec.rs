//! Job submission contract: what to run, where, with which limits, and at
//! which scheduling class (C-06).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Scheduling class used to keep interactive work responsive while bulk
/// evaluation work is queued (architecture.md §2, issue #20).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum JobClass {
    /// Latency-sensitive work such as compile checks during a contest.
    Interactive,
    /// Ordinary jobs.
    #[default]
    Normal,
    /// Throughput-oriented work such as large heuristic sweeps.
    Bulk,
}

impl JobClass {
    /// Lower ranks are scheduled first.
    #[must_use]
    pub fn rank(self) -> u8 {
        match self {
            Self::Interactive => 0,
            Self::Normal => 1,
            Self::Bulk => 2,
        }
    }
}

/// Standard input payload for a job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StdinSpec {
    /// Bytes written to the child's stdin pipe.
    Bytes(Vec<u8>),
    /// A file copied into the child's stdin pipe.
    File(PathBuf),
}

/// Resource limits enforced by the job runner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobLimits {
    /// Wall-clock timeout. `None` means no timeout.
    pub timeout: Option<Duration>,
    /// Maximum combined stdout+stderr bytes accepted before the job is
    /// stopped. `None` means uncapped.
    pub max_output_bytes: Option<u64>,
    /// Optional expected output size used only to derive a percent progress
    /// seam for consumers. It does not limit output.
    pub progress_total_bytes: Option<u64>,
}

/// A request to run one child process under the job manager.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobSpec {
    /// Executable path or program name resolved by the OS.
    pub program: PathBuf,
    /// Arguments passed after `program`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Working directory. `None` inherits the daemon's working directory.
    pub cwd: Option<PathBuf>,
    /// Additional environment variables applied on top of the scrubbed
    /// allowlist. Do not place credentials or signing material here; child
    /// processes must not receive `AtCoder` auth secrets (ADR-0005).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional stdin payload.
    pub stdin: Option<StdinSpec>,
    /// Resource limits.
    #[serde(default)]
    pub limits: JobLimits,
    /// Scheduling class.
    #[serde(default)]
    pub class: JobClass,
    /// Opaque caller metadata (for example a domain trial id). The job layer
    /// stores it but does not interpret it.
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

impl JobSpec {
    /// Creates a spec for `program` with default limits and `Normal` class.
    #[must_use]
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            stdin: None,
            limits: JobLimits::default(),
            class: JobClass::Normal,
            metadata: BTreeMap::new(),
        }
    }
}
