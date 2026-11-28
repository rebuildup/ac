//! Session runtime seam for the daemon (issue #17).
//!
//! [`SessionRuntime`] owns the [`SessionRegistry`] for the daemon
//! lifetime: it restores persisted sessions on startup — long-running
//! `AHC` sessions keep their phase across restarts — stamps lifecycle
//! transitions with the active clock, and exposes the server-time sync
//! entry point that the network layer (#19) feeds once `AtCoder` time is
//! fetched. IPC handlers (#16) attach to [`SessionRuntime::registry`].

use std::time::SystemTime;

use ac_session::clock::{Clock, ClockOffset, LocalClock};
use ac_session::registry::{RegistryError, SessionRegistry};
use ac_session::store::SessionStore;

/// Daemon-lifetime owner of the session registry.
pub struct SessionRuntime<S: SessionStore> {
    registry: SessionRegistry<S>,
}

impl<S: SessionStore> SessionRuntime<S> {
    /// Opens the runtime on the local wall clock, restoring every
    /// persisted session.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] when the store cannot be read or
    /// contains duplicate session ids.
    pub fn open(store: S) -> Result<Self, RegistryError> {
        Self::with_clock(store, Box::new(LocalClock))
    }

    /// Opens the runtime with an explicit clock (tests, embedders).
    ///
    /// # Errors
    ///
    /// Same as [`SessionRuntime::open`].
    pub fn with_clock(store: S, clock: Box<dyn Clock>) -> Result<Self, RegistryError> {
        Ok(Self {
            registry: SessionRegistry::open(store, clock)?,
        })
    }

    /// The session registry. IPC handlers resolve targets and apply
    /// transitions through it; every mutation is persisted.
    #[must_use]
    pub fn registry(&self) -> &SessionRegistry<S> {
        &self.registry
    }

    /// Mutable registry access for the daemon's own wiring (clock sync,
    /// bulk restore). Request handlers should prefer the read-only view
    /// plus explicit mutating entry points added with #16.
    #[must_use]
    pub fn registry_mut(&mut self) -> &mut SessionRegistry<S> {
        &mut self.registry
    }

    /// Current time on the runtime clock.
    #[must_use]
    pub fn now(&self) -> SystemTime {
        self.registry.now()
    }

    /// The measured server↔local offset, once synced.
    #[must_use]
    pub fn clock_offset(&self) -> Option<ClockOffset> {
        self.registry.clock_offset()
    }

    /// Records an `AtCoder` server timestamp and switches the runtime to
    /// server-synced time. Called when the network layer (#19) obtains
    /// server time; standings/rate consumers (#34) reuse the same offset.
    pub fn sync_server_time(&mut self, server_time: SystemTime) {
        self.registry.sync_clock_with_server(server_time);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_session::clock::ManualClock;
    use ac_session::session::{CompetitionKind, SessionId, SessionTransition};
    use ac_session::store::InMemorySessionStore;
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn runtime_restores_sessions_across_reopen() {
        let store = InMemorySessionStore::new();
        {
            let mut rt = SessionRuntime::open(store.clone()).expect("open");
            rt.registry_mut()
                .create(ac_session::session::ContestSession::new(
                    SessionId::new("s-ahc"),
                    CompetitionKind::Heuristic,
                    PathBuf::from("/ws/ahc"),
                ))
                .expect("create");
            for t in [
                SessionTransition::Prepare,
                SessionTransition::Start,
                SessionTransition::Pause,
            ] {
                rt.registry_mut()
                    .transition(&SessionId::new("s-ahc"), t)
                    .expect("transition");
            }
        }
        // "Daemon restart": a fresh runtime over the same store.
        let rt = SessionRuntime::open(store).expect("reopen");
        let session = rt
            .registry()
            .get(&SessionId::new("s-ahc"))
            .expect("restored");
        assert_eq!(session.phase, ac_session::session::SessionPhase::Paused);
    }

    #[test]
    fn runtime_syncs_server_time() {
        let clock = ManualClock::new(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000));
        let store = InMemorySessionStore::new();
        let mut rt = SessionRuntime::with_clock(store, Box::new(clock)).expect("open");
        rt.sync_server_time(SystemTime::UNIX_EPOCH + Duration::from_secs(1_100));
        let offset = rt.clock_offset().expect("offset");
        assert_eq!(offset.magnitude(), Duration::from_secs(100));
        assert!(offset.server_ahead());
    }
}
