//! Job management (C-06): execution, scheduling, cancellation, and recovery
//! of child processes such as compilers, evaluators, and recorders.
//!
//! Owned by issue #20. The module provides the generic execution substrate:
//! a child-process runner with limits and process-group cancellation, and a
//! [`JobManager`] that queues work by class, enforces concurrency caps,
//! captures per-job logs/progress/resource usage, and re-adopts or marks
//! `lost` persisted jobs after a daemon restart (spike #10, ADR-0003).
//!
//! Persistence goes through the [`JobStore`] seam so issue #18 can satisfy it
//! with the real SQLite schema without this module owning tables.

use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

mod manager;
mod process;
mod runner;
mod spec;
mod status;
mod store;

pub use manager::{JobError, JobManager, JobManagerConfig};
pub use runner::apply_scrubbed_environment;
pub use spec::{JobClass, JobLimits, JobSpec, StdinSpec};
pub use status::{JobExit, JobProgress, JobRecord, JobResourceUsage, JobState};
pub use store::{JobStore, MemoryJobStore, SqliteJobStore, StoreResult};

/// Opaque identifier of a managed job.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct JobId(String);

impl JobId {
    /// Creates a job identifier from its string form.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Generates a unique job identifier.
    ///
    /// The value embeds a timestamp, pid, and process-local counter so ids
    /// are unique across submissions and across daemon restarts on the same
    /// host.
    #[must_use]
    pub fn generate() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        Self(format!("job-{nanos:x}-{:x}-{count:x}", std::process::id()))
    }

    /// Returns the identifier as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for JobId {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(s.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_id_roundtrips_through_string() {
        let id = JobId::new("job-42");
        assert_eq!(id.as_str(), "job-42");
        assert_eq!(id.to_string(), "job-42");
        let parsed: JobId = "job-42".parse().expect("infallible parse");
        assert_eq!(parsed, id);
    }

    #[test]
    fn generated_ids_are_unique() {
        let first = JobId::generate();
        let second = JobId::generate();
        assert_ne!(first, second);
    }
}
