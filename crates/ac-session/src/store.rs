//! Persistence seam for sessions (C-11).
//!
//! The concrete SQLite schema is owned by issue #18; this trait is the
//! only contract the session layer depends on, so lifecycle, resolution,
//! and rule policy stay storage-agnostic. Implementations must treat
//! [`SessionStore::upsert`] as the single write path — the registry calls
//! it once per accepted mutation.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use thiserror::Error;

use crate::session::{ContestSession, SessionId};

/// Failure surfaced by a [`SessionStore`] implementation.
///
/// Implementations wrap their own error type (SQLite, I/O, …) so the
/// session layer never depends on a concrete backend.
#[derive(Debug, Error)]
#[error("session store error: {0}")]
pub struct StoreError(#[source] Box<dyn std::error::Error + Send + Sync>);

impl StoreError {
    /// Wraps an underlying store failure.
    pub fn new(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self(Box::new(error))
    }

    /// Creates a store failure from a message.
    pub fn msg(message: impl Into<String>) -> Self {
        Self::new(std::io::Error::other(message.into()))
    }
}

/// Durable storage for [`ContestSession`] records.
///
/// Sessions are the unit of persistence: every lifecycle transition,
/// rules update, and job association is flushed through
/// [`SessionStore::upsert`] so a daemon restart can reload them verbatim —
/// this is what lets multi-day `AHC` sessions survive restarts (UC-14,
/// AC-06).
pub trait SessionStore {
    /// Loads every persisted session. Order is unspecified.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the backing store cannot be read.
    fn load_all(&self) -> Result<Vec<ContestSession>, StoreError>;

    /// Inserts or replaces the record for `session.id`.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the write fails.
    fn upsert(&self, session: &ContestSession) -> Result<(), StoreError>;

    /// Removes the record for `id`. A missing id is not an error.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the delete fails.
    fn delete(&self, id: &SessionId) -> Result<(), StoreError>;
}

/// In-memory [`SessionStore`] for tests, embeds, and operation before the
/// SQLite schema lands in #18. Clones share the same backing map.
#[derive(Clone, Debug, Default)]
pub struct InMemorySessionStore {
    sessions: Arc<Mutex<BTreeMap<SessionId, ContestSession>>>,
}

impl InMemorySessionStore {
    /// Creates an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<SessionId, ContestSession>> {
        // A poisoned mutex still holds valid session data; recover it
        // rather than failing every subsequent store operation.
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl SessionStore for InMemorySessionStore {
    fn load_all(&self) -> Result<Vec<ContestSession>, StoreError> {
        Ok(self.lock().values().cloned().collect())
    }

    fn upsert(&self, session: &ContestSession) -> Result<(), StoreError> {
        self.lock().insert(session.id.clone(), session.clone());
        Ok(())
    }

    fn delete(&self, id: &SessionId) -> Result<(), StoreError> {
        self.lock().remove(id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::CompetitionKind;
    use std::path::PathBuf;

    fn sample(id: &str) -> ContestSession {
        ContestSession::new(
            SessionId::new(id),
            CompetitionKind::Algorithm,
            PathBuf::from("/ws"),
        )
    }

    #[test]
    fn in_memory_store_roundtrips_sessions() {
        let store = InMemorySessionStore::new();
        store.upsert(&sample("s-1")).expect("upsert");
        store.upsert(&sample("s-2")).expect("upsert");

        let mut loaded = store.load_all().expect("load_all");
        loaded.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].id.as_str(), "s-1");

        store.delete(&SessionId::new("s-1")).expect("delete");
        let loaded = store.load_all().expect("load_all");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id.as_str(), "s-2");

        // Deleting a missing id is not an error.
        store
            .delete(&SessionId::new("missing"))
            .expect("delete missing");
    }

    #[test]
    fn in_memory_store_shares_state_across_clones() {
        let a = InMemorySessionStore::new();
        let b = a.clone();
        a.upsert(&sample("s-1")).expect("upsert");
        assert_eq!(b.load_all().expect("load_all").len(), 1);
    }
}
