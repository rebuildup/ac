//! Persistence seam for job records.
//!
//! Issue #18 owns the concrete SQLite schema and migrations. The job manager
//! depends only on this trait so the schema can satisfy it without the jobs
//! module owning tables. [`MemoryJobStore`] is the in-memory implementation
//! used by tests and by callers that do not need restart durability yet.

use std::collections::HashMap;
use std::error::Error;

use super::JobId;
use super::status::JobRecord;

/// Result type used by [`JobStore`] implementations.
pub type StoreResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

/// Durable storage contract for [`JobRecord`]s.
///
/// Implementations must persist enough state for [`crate::jobs::JobManager::recover`]
/// to re-adopt running jobs (pid + process start time) or mark them `lost`.
/// The record's `spec` may contain caller metadata; stores should treat it as
/// opaque and must not log secret material (ADR-0005).
pub trait JobStore: Send {
    /// Inserts or replaces the record for `record.id`.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be persisted.
    fn upsert(&mut self, record: &JobRecord) -> StoreResult<()>;

    /// Returns the record for `id`, if present.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read.
    fn get(&mut self, id: &JobId) -> StoreResult<Option<JobRecord>>;

    /// Returns all records known to the store.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read.
    fn list(&mut self) -> StoreResult<Vec<JobRecord>>;

    /// Returns records that are not in a terminal state.
    ///
    /// # Errors
    ///
    /// Returns an error when the store cannot be read.
    fn unfinished(&mut self) -> StoreResult<Vec<JobRecord>> {
        let mut records = self.list()?;
        records.retain(|record| !record.state.is_terminal());
        Ok(records)
    }
}

/// In-memory [`JobStore`] for tests and non-durable callers.
#[derive(Debug, Default)]
pub struct MemoryJobStore {
    records: HashMap<JobId, JobRecord>,
}

impl MemoryJobStore {
    /// Creates an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl JobStore for MemoryJobStore {
    fn upsert(&mut self, record: &JobRecord) -> StoreResult<()> {
        self.records.insert(record.id.clone(), record.clone());
        Ok(())
    }

    fn get(&mut self, id: &JobId) -> StoreResult<Option<JobRecord>> {
        Ok(self.records.get(id).cloned())
    }

    fn list(&mut self) -> StoreResult<Vec<JobRecord>> {
        let mut records: Vec<JobRecord> = self.records.values().cloned().collect();
        records.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::JobState;
    use crate::jobs::spec::JobSpec;

    fn record(id: &str, state: JobState) -> JobRecord {
        let mut record = JobRecord::queued(
            JobId::new(id),
            JobSpec::new("true"),
            std::path::PathBuf::from("/tmp"),
        );
        record.state = state;
        record
    }

    #[test]
    fn memory_store_roundtrips_and_filters_unfinished() {
        let mut store = MemoryJobStore::new();
        store
            .upsert(&record("a", JobState::Queued))
            .expect("upsert");
        store
            .upsert(&record("b", JobState::Running))
            .expect("upsert");
        store
            .upsert(&record("c", JobState::Succeeded))
            .expect("upsert");

        assert_eq!(
            store.get(&JobId::new("b")).expect("get").unwrap().state,
            JobState::Running
        );
        let unfinished = store.unfinished().expect("unfinished");
        assert_eq!(unfinished.len(), 2);
        assert!(unfinished.iter().all(|r| !r.state.is_terminal()));
    }
}
