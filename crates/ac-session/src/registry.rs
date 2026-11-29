//! Session registry: the in-memory owner of all [`ContestSession`]s,
//! kept consistent with a [`SessionStore`] on every mutation.
//!
//! Restart recovery is [`SessionRegistry::open`]: persisted phases —
//! including `Active` and `Paused` long-running `AHC` sessions — are
//! reloaded verbatim. The contest clock is server-side, so resuming a
//! session after a daemon restart needs no phase repair; only the local
//! clock may need re-syncing via [`SessionRegistry::sync_clock_with_server`].

use std::collections::BTreeMap;
use std::time::SystemTime;

use thiserror::Error;

use ac_services::jobs::JobId;

use crate::clock::{Clock, ClockOffset, ClockSync, LocalClock, SyncedClock};
use crate::rules::{ContestRules, RulesAvailability, RulesUnknownReason};
use crate::session::{ContestSession, SessionId, SessionTransition, TransitionError};
use crate::store::{SessionStore, StoreError};

/// Failure surfaced by [`SessionRegistry`] operations.
#[derive(Debug, Error)]
pub enum RegistryError {
    /// A session with this id already exists.
    #[error("duplicate session id `{0}`")]
    DuplicateSession(SessionId),
    /// No session with this id is registered.
    #[error("unknown session `{0}`")]
    UnknownSession(SessionId),
    /// The requested lifecycle transition is illegal from the current
    /// phase.
    #[error("invalid session transition: {0}")]
    Transition(#[from] TransitionError),
    /// The backing store rejected the write.
    #[error("session store failure: {0}")]
    Store(#[from] StoreError),
}

/// All live sessions plus the clock and store they persist through.
///
/// There is intentionally no "current session" or "current problem":
/// clients always resolve an explicit target (see [`crate::resolve`]).
pub struct SessionRegistry<S: SessionStore> {
    store: S,
    pub(crate) sessions: BTreeMap<SessionId, ContestSession>,
    clock: Box<dyn Clock>,
    clock_offset: Option<ClockOffset>,
}

impl<S: SessionStore> SessionRegistry<S> {
    /// Loads all persisted sessions and adopts `clock` for timestamps.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::Store`] when the store cannot be read, or
    /// [`RegistryError::DuplicateSession`] when the store contains
    /// duplicate ids (corrupt state — surfaced, not silently merged).
    pub fn open(store: S, clock: Box<dyn Clock>) -> Result<Self, RegistryError> {
        let mut sessions = BTreeMap::new();
        for mut session in store.load_all()? {
            // Normalize symlinked roots once at load so every consumer
            // (hint resolution, workspace containment, path joins)
            // compares canonical paths regardless of how the session
            // was originally recorded.
            session.workspace_root = crate::paths::canonicalize(&session.workspace_root);
            let id = session.id.clone();
            if sessions.insert(id.clone(), session).is_some() {
                return Err(RegistryError::DuplicateSession(id));
            }
        }
        Ok(Self {
            store,
            sessions,
            clock,
            clock_offset: None,
        })
    }

    /// Opens the registry on the local wall clock.
    ///
    /// # Errors
    ///
    /// Same as [`SessionRegistry::open`].
    pub fn open_local(store: S) -> Result<Self, RegistryError> {
        Self::open(store, Box::new(LocalClock))
    }

    /// The backing store.
    #[must_use]
    pub fn store(&self) -> &S {
        &self.store
    }

    /// Current time on the registry's clock (server-synced once
    /// [`SessionRegistry::sync_clock_with_server`] has run).
    #[must_use]
    pub fn now(&self) -> SystemTime {
        self.clock.now()
    }

    /// The measured server↔local offset, once synced.
    #[must_use]
    pub fn clock_offset(&self) -> Option<ClockOffset> {
        self.clock_offset
    }

    /// Replaces the clock (e.g. tests, embedder-provided time). Clears any
    /// recorded server offset.
    pub fn set_clock(&mut self, clock: Box<dyn Clock>) {
        self.clock = clock;
        self.clock_offset = None;
    }

    /// Records an `AtCoder` server timestamp and switches the registry to
    /// server-synced time. The local sample always comes from the current
    /// clock's unsynced base ([`Clock::local_now`]), so repeated calls
    /// re-measure correctly even when already synced or running on a
    /// manual clock. Called by the network layer (#19/#34) when server
    /// time becomes available.
    pub fn sync_clock_with_server(&mut self, server_time: SystemTime) {
        let sync = ClockSync::from_sample(server_time, self.clock.local_now());
        self.clock_offset = Some(sync.offset());
        self.clock = Box::new(SyncedClock::new(sync));
    }

    /// Registers a new session, persisting it before it becomes visible.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::DuplicateSession`] when the id is already
    /// registered, or [`RegistryError::Store`] when persistence fails.
    pub fn create(&mut self, session: ContestSession) -> Result<(), RegistryError> {
        if self.sessions.contains_key(&session.id) {
            return Err(RegistryError::DuplicateSession(session.id));
        }
        self.store.upsert(&session)?;
        self.sessions.insert(session.id.clone(), session);
        Ok(())
    }

    /// Removes a session from the registry and the store.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::UnknownSession`] when the id is not
    /// registered, or [`RegistryError::Store`] when deletion fails.
    pub fn delete(&mut self, id: &SessionId) -> Result<(), RegistryError> {
        if !self.sessions.contains_key(id) {
            return Err(RegistryError::UnknownSession(id.clone()));
        }
        self.store.delete(id)?;
        self.sessions.remove(id);
        Ok(())
    }

    /// Returns a session by id.
    #[must_use]
    pub fn get(&self, id: &SessionId) -> Option<&ContestSession> {
        self.sessions.get(id)
    }

    /// Iterates all sessions in id order.
    pub fn iter(&self) -> impl Iterator<Item = &ContestSession> {
        self.sessions.values()
    }

    /// Number of registered sessions.
    #[must_use]
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    /// Whether no sessions are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// Applies a lifecycle transition stamped with the registry clock and
    /// persists the result.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::UnknownSession`] for an unknown id,
    /// [`RegistryError::Transition`] for an illegal phase move, or
    /// [`RegistryError::Store`] when persistence fails.
    pub fn transition(
        &mut self,
        id: &SessionId,
        transition: SessionTransition,
    ) -> Result<(), RegistryError> {
        let now = self.clock.now();
        let session = self
            .sessions
            .get_mut(id)
            .ok_or_else(|| RegistryError::UnknownSession(id.clone()))?;
        session.transition(transition, now)?;
        Ok(self.store.upsert(session)?)
    }

    /// Records fetched, versioned rules for a session.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::UnknownSession`] or [`RegistryError::Store`].
    pub fn record_rules(
        &mut self,
        id: &SessionId,
        rules: ContestRules,
    ) -> Result<(), RegistryError> {
        self.update(id, |session| {
            session.rules = RulesAvailability::Available(rules);
        })
    }

    /// Marks a session's rules as unusable for the given reason. This
    /// replaces any previously recorded rules — callers that want to keep
    /// last-known-good should re-`record_rules` from cache instead.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::UnknownSession`] or [`RegistryError::Store`].
    pub fn mark_rules_unknown(
        &mut self,
        id: &SessionId,
        reason: RulesUnknownReason,
    ) -> Result<(), RegistryError> {
        self.update(id, |session| {
            session.rules = RulesAvailability::Unknown(reason);
        })
    }

    /// Sets or clears the `AtCoder` account handle for a session.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::UnknownSession`] or [`RegistryError::Store`].
    pub fn set_account(
        &mut self,
        id: &SessionId,
        account: Option<String>,
    ) -> Result<(), RegistryError> {
        self.update(id, |session| session.account = account)
    }

    /// Associates a job with a session (C-06 linkage).
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::UnknownSession`] or [`RegistryError::Store`].
    pub fn attach_job(&mut self, id: &SessionId, job: JobId) -> Result<(), RegistryError> {
        self.update(id, |session| {
            session.jobs.insert(job);
        })
    }

    /// Dissociates a job from a session. Unknown job ids are not an error.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::UnknownSession`] or [`RegistryError::Store`].
    pub fn detach_job(&mut self, id: &SessionId, job: &JobId) -> Result<(), RegistryError> {
        self.update(id, |session| {
            session.jobs.remove(job);
        })
    }

    /// Mutates one session and persists it. Persistence runs before the
    /// mutation is visible to other readers of the store.
    fn update(
        &mut self,
        id: &SessionId,
        apply: impl FnOnce(&mut ContestSession),
    ) -> Result<(), RegistryError> {
        let session = self
            .sessions
            .get_mut(id)
            .ok_or_else(|| RegistryError::UnknownSession(id.clone()))?;
        apply(session);
        Ok(self.store.upsert(session)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::session::{CompetitionKind, Participation, SessionPhase};
    use crate::store::InMemorySessionStore;
    use std::path::PathBuf;
    use std::time::Duration;

    fn registry() -> SessionRegistry<InMemorySessionStore> {
        SessionRegistry::open_local(InMemorySessionStore::new()).expect("open")
    }

    fn sample(id: &str, root: &str) -> ContestSession {
        ContestSession::new(
            SessionId::new(id),
            CompetitionKind::Algorithm,
            PathBuf::from(root),
        )
    }

    #[test]
    fn create_rejects_duplicate_ids() {
        let mut reg = registry();
        reg.create(sample("s-1", "/ws/a")).expect("create");
        assert!(matches!(
            reg.create(sample("s-1", "/ws/b")),
            Err(RegistryError::DuplicateSession(_))
        ));
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn transitions_are_stamped_and_persisted() {
        let store = InMemorySessionStore::new();
        let clock = ManualClock::new(SystemTime::UNIX_EPOCH + Duration::from_secs(50));
        let mut reg = SessionRegistry::open(store.clone(), Box::new(clock)).expect("open");

        reg.create(sample("s-1", "/ws/a")).expect("create");
        for t in [
            SessionTransition::Prepare,
            SessionTransition::Start,
            SessionTransition::Pause,
        ] {
            reg.transition(&SessionId::new("s-1"), t)
                .expect("transition");
        }
        assert_eq!(
            reg.get(&SessionId::new("s-1")).expect("get").phase,
            SessionPhase::Paused
        );
        assert_eq!(
            reg.get(&SessionId::new("s-1"))
                .expect("get")
                .phase_entered_at,
            SystemTime::UNIX_EPOCH + Duration::from_secs(50)
        );

        // Simulate a daemon restart: reopen from the same store.
        let reopened = SessionRegistry::open_local(store).expect("reopen");
        let restored = reopened
            .get(&SessionId::new("s-1"))
            .expect("restored session");
        assert_eq!(restored.phase, SessionPhase::Paused);
        assert_eq!(
            restored.phase_entered_at,
            SystemTime::UNIX_EPOCH + Duration::from_secs(50)
        );
    }

    #[test]
    fn open_canonicalizes_symlinked_workspace_roots() {
        let tmp = tempfile::tempdir().expect("tmp");
        let real = tmp.path().join("real");
        std::fs::create_dir_all(&real).expect("mkdir");
        let link = tmp.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&real, &link).expect("symlink");

        let store = InMemorySessionStore::new();
        store
            .upsert(&sample("s-1", link.to_str().expect("utf8")))
            .expect("persist");

        let reg = SessionRegistry::open_local(store).expect("open");
        let session = reg.get(&SessionId::new("s-1")).expect("get");
        assert_eq!(session.workspace_root, crate::paths::canonicalize(&real));
    }

    #[test]
    fn illegal_transition_surfaces_typed_error() {
        let mut reg = registry();
        reg.create(sample("s-1", "/ws/a")).expect("create");
        assert!(matches!(
            reg.transition(&SessionId::new("s-1"), SessionTransition::Start),
            Err(RegistryError::Transition(_))
        ));
        assert!(matches!(
            reg.transition(&SessionId::new("nope"), SessionTransition::Prepare),
            Err(RegistryError::UnknownSession(_))
        ));
    }

    #[test]
    fn rules_and_account_and_jobs_persist() {
        let store = InMemorySessionStore::new();
        let mut reg = SessionRegistry::open_local(store.clone()).expect("open");
        reg.create(sample("s-1", "/ws/a").with_participation(Participation::Contest))
            .expect("create");

        let rules = ContestRules {
            kind: crate::rules::ContestKind::Abc,
            division: None,
            period: None,
            version: crate::rules::RulesVersion {
                label: "2026-10-14".to_owned(),
                effective_at: SystemTime::UNIX_EPOCH,
            },
            fetched_at: SystemTime::UNIX_EPOCH,
        };
        reg.record_rules(&SessionId::new("s-1"), rules.clone())
            .expect("record rules");
        reg.set_account(&SessionId::new("s-1"), Some("user".to_owned()))
            .expect("set account");
        reg.attach_job(&SessionId::new("s-1"), JobId::new("j-1"))
            .expect("attach job");
        reg.detach_job(&SessionId::new("s-1"), &JobId::new("j-1"))
            .expect("detach job");

        let reopened = SessionRegistry::open_local(store).expect("reopen");
        let s = reopened.get(&SessionId::new("s-1")).expect("session");
        assert_eq!(s.rules, RulesAvailability::Available(rules));
        assert_eq!(s.account.as_deref(), Some("user"));
        assert!(s.jobs.is_empty());
    }

    #[test]
    fn server_time_sync_switches_clock() {
        let mut reg = registry();
        let server = SystemTime::now() + Duration::from_secs(120);
        reg.sync_clock_with_server(server);
        let offset = reg.clock_offset().expect("offset recorded");
        // Local-vs-server skew is at most a few seconds of test runtime;
        // the offset magnitude should be ~120s minus elapsed.
        assert!(offset.magnitude() > Duration::from_secs(60));
        let now = reg.now();
        // Synced now should be roughly server time (within test jitter).
        let skew = now.duration_since(server).unwrap_or_else(|e| e.duration());
        assert!(skew < Duration::from_secs(60), "skew {skew:?}");
    }

    #[test]
    fn delete_removes_from_store() {
        let store = InMemorySessionStore::new();
        let mut reg = SessionRegistry::open_local(store.clone()).expect("open");
        reg.create(sample("s-1", "/ws/a")).expect("create");
        reg.delete(&SessionId::new("s-1")).expect("delete");
        assert!(reg.is_empty());
        assert_eq!(store.load_all().expect("load"), Vec::new());
        assert!(matches!(
            reg.delete(&SessionId::new("s-1")),
            Err(RegistryError::UnknownSession(_))
        ));
    }

    #[test]
    fn open_rejects_duplicate_ids_in_store() {
        /// Store that yields two records with the same id.
        struct DupStore;
        impl SessionStore for DupStore {
            fn load_all(&self) -> Result<Vec<ContestSession>, StoreError> {
                Ok(vec![sample("s-1", "/ws/a"), sample("s-1", "/ws/b")])
            }
            fn upsert(&self, _session: &ContestSession) -> Result<(), StoreError> {
                Ok(())
            }
            fn delete(&self, _id: &SessionId) -> Result<(), StoreError> {
                Ok(())
            }
        }

        assert!(matches!(
            SessionRegistry::open_local(DupStore),
            Err(RegistryError::DuplicateSession(id)) if id.as_str() == "s-1"
        ));
    }
}
