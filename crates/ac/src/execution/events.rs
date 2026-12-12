//! Best-effort event emission for daemon-side run lifecycles (#504).
//!
//! Run registries ([`crate::test_run`], [`crate::analyze_run`],
//! [`crate::evalrun`]) execute on worker threads that cannot borrow the
//! request-scoped [`ac_services::store::Store`] (its SQLite connection
//! is not `Sync`). Each registry instead carries a [`RunEvents`] sink:
//! a clone of the daemon's shared [`ac_services::events::EventBus`]
//! plus the database path. [`RunEvents::emit`] lazily opens a secondary
//! [`Store`] on that path — the same pattern the submit pipeline uses —
//! so the appended event commits on a worker-owned connection and is
//! still published to the shared bus for the IPC event bridge.
//!
//! Emission is strictly best-effort: event-log failures are swallowed
//! because a lost notification must never fail the run it describes —
//! observers recover through the `*.state`/`*.status` snapshot reads.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::Value;

/// Shared sink for `*.run.*` lifecycle events. `Default` is disabled
/// (tests and non-daemon callers); the daemon attaches one via
/// [`crate::test_run::TestRuns::with_events`] and friends.
#[derive(Clone, Default)]
pub(crate) struct RunEvents {
    inner: Option<Arc<RunEventsInner>>,
}

struct RunEventsInner {
    bus: ac_services::events::EventBus,
    db_path: PathBuf,
    /// Lazily opened secondary store; `None` until the first emit.
    store: Mutex<Option<ac_services::store::Store>>,
}

impl RunEvents {
    /// Enabled sink publishing through `bus` and appending on a
    /// secondary connection to `db_path`.
    pub(crate) fn new(bus: ac_services::events::EventBus, db_path: PathBuf) -> Self {
        Self {
            inner: Some(Arc::new(RunEventsInner {
                bus,
                db_path,
                store: Mutex::new(None),
            })),
        }
    }

    /// Appends `kind`/`payload` to the project event log. Never fails:
    /// store open/append errors are dropped so lifecycle code stays
    /// infallible.
    pub(crate) fn emit(&self, kind: impl Into<String>, payload: Value) {
        let Some(inner) = &self.inner else {
            return;
        };
        let mut guard = inner
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_none() {
            *guard =
                ac_services::store::Store::open_with_bus(&inner.db_path, inner.bus.clone()).ok();
        }
        if let Some(store) = guard.as_ref() {
            let _ = store.events().append(kind, payload);
        }
    }
}
