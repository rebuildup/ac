//! Session model: identity, kind, lifecycle state, and workspace binding.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use ac_services::jobs::JobId;

/// Opaque identifier of a competition session.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SessionId(String);

impl SessionId {
    /// Creates a session identifier from its string form.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Returns the identifier as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which competition domain a session belongs to. This selects the engine
/// (`ac-algorithm` vs `ac-heuristic`) that owns the session's evaluation
/// semantics; the domains themselves stay independent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CompetitionKind {
    /// Algorithm competition (ABC/ARC/AGC etc.).
    Algorithm,
    /// Heuristic competition (`AHC` etc.).
    Heuristic,
}

/// Lifecycle state of a [`ContestSession`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SessionStatus {
    /// Session is open; contest may be upcoming, running, or finished.
    Active,
    /// Session was closed normally (contest ended or user finished).
    Finished,
    /// Session was abandoned (e.g. replaced by a newer session for the
    /// same contest).
    Abandoned,
}

/// A competition session: the unit clients attach contests, workspaces,
/// rules, and jobs to. Multiple sessions may coexist — a long-running `AHC`
/// and unrelated practice must not share a single "current problem"
/// (architecture.md §2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContestSession {
    /// Session identifier.
    pub id: SessionId,
    /// Competition domain this session belongs to.
    pub kind: CompetitionKind,
    /// `AtCoder` contest slug (e.g. `abc351`, `ahc001`), when the session is
    /// tied to a specific contest. `None` for untied practice sessions.
    pub contest: Option<String>,
    /// Current lifecycle state.
    pub status: SessionStatus,
    /// Whether this is a practice/virtual-participation session rather than
    /// a real contest registration.
    pub practice: bool,
    /// Root directory of the session workspace; editable sources live
    /// under it as regular files.
    pub workspace_root: PathBuf,
    /// Jobs currently associated with this session (C-06).
    pub jobs: BTreeSet<JobId>,
    /// When the session was created.
    pub created_at: SystemTime,
}

impl ContestSession {
    /// Creates an active, non-practice session rooted at `workspace_root`.
    #[must_use]
    pub fn new(id: SessionId, kind: CompetitionKind, workspace_root: PathBuf) -> Self {
        Self {
            id,
            kind,
            contest: None,
            status: SessionStatus::Active,
            practice: false,
            workspace_root,
            jobs: BTreeSet::new(),
            created_at: SystemTime::now(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_session_is_active_and_unbound() {
        let session = ContestSession::new(
            SessionId::new("s-1"),
            CompetitionKind::Heuristic,
            PathBuf::from("/tmp/ws"),
        );
        assert_eq!(session.status, SessionStatus::Active);
        assert!(!session.practice);
        assert_eq!(session.contest, None);
        assert!(session.jobs.is_empty());
        assert_eq!(session.workspace_root, PathBuf::from("/tmp/ws"));
    }

    #[test]
    fn session_roundtrips_through_json() {
        let session = ContestSession::new(
            SessionId::new("s-2"),
            CompetitionKind::Algorithm,
            PathBuf::from("ws"),
        );
        let json = serde_json::to_string(&session).expect("serialize");
        let back: ContestSession = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.kind, CompetitionKind::Algorithm);
        assert_eq!(back.id.as_str(), "s-2");
    }
}
