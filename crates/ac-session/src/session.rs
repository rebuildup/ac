//! Session model: identity, lifecycle phase, participation mode, contest
//! binding, workspace root, rules state, and job association (C-02).
//!
//! A [`ContestSession`] is the unit clients attach contests, workspaces,
//! rules, and jobs to. Multiple sessions coexist — a long-running `AHC`
//! and unrelated practice must not share a single "current problem"
//! (`docs/requirements/architecture.md` §2). Lifecycle moves go through
//! [`ContestSession::transition`] so invalid sequences are rejected in one
//! place; [`crate::registry::SessionRegistry`] persists every accepted
//! transition.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use ac_services::jobs::JobId;

use crate::rules::{ContestKind, ContestTiming, RulesAvailability};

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

impl FromStr for SessionId {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(s.to_owned()))
    }
}

/// Which competition domain a session belongs to. This selects the engine
/// (`ac-algorithm` vs `ac-heuristic`) that owns the session's evaluation
/// semantics; the domains themselves stay independent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompetitionKind {
    /// Algorithm competition (ABC/ARC/AGC etc.).
    Algorithm,
    /// Heuristic competition (`AHC` etc.).
    Heuristic,
}

/// Lifecycle phase of a [`ContestSession`].
///
/// Legal moves are defined by [`SessionTransition`] and enforced in
/// [`ContestSession::transition`]; the order below is the intended
/// forward path `Created → Registered → Prepared → Active → Finished`,
/// with `Paused` reachable only from `Active`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    /// Session record exists; the contest has not been entered.
    Created,
    /// Entered/joined the contest (参加).
    Registered,
    /// Workspace, rules, and problems are prepared.
    Prepared,
    /// Contest work is in progress.
    Active,
    /// Temporarily suspended by the user. The contest clock is
    /// server-side and keeps running; resume restores `Active`.
    Paused,
    /// Ended normally (contest over or user finished).
    Finished,
    /// Abandoned — superseded or cancelled before completion.
    Abandoned,
}

impl SessionPhase {
    /// Terminal phases accept no further transitions.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Finished | Self::Abandoned)
    }

    /// Non-terminal phases still accept transitions and can be resolved
    /// as operation targets.
    #[must_use]
    pub fn is_open(self) -> bool {
        !self.is_terminal()
    }
}

/// A lifecycle move a [`ContestSession`] can accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionTransition {
    /// `Created → Registered`: enter/join the contest.
    Register,
    /// `Created|Registered → Prepared`: mark preparation done.
    Prepare,
    /// `Prepared → Active`: begin contest work.
    Start,
    /// `Active → Paused`: suspend without ending the contest.
    Pause,
    /// `Paused → Active`: resume after a pause or daemon restart.
    Resume,
    /// Any open phase → `Finished`.
    Finish,
    /// Any open phase → `Abandoned`.
    Abandon,
}

/// Rejection of an illegal [`SessionTransition`].
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[error("cannot apply {transition:?} to a session in phase {from:?}")]
pub struct TransitionError {
    /// Phase the session was in.
    pub from: SessionPhase,
    /// Transition that was rejected.
    pub transition: SessionTransition,
}

/// How the session relates to official participation (UC-02, UC-12,
/// UC-14).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Participation {
    /// Untied practice: no official contest entry is claimed. This is the
    /// default for sessions created without a contest binding.
    Practice,
    /// Entered the real contest; submissions and results are official.
    Contest,
    /// Virtual participation: a timed rehearsal of a contest window
    /// (UC-12 仮想参加).
    Virtual,
}

/// Binding to a specific `AtCoder` contest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContestBinding {
    /// Contest slug as it appears in URLs (e.g. `abc351`, `ahc001`).
    pub slug: String,
    /// Contest kind when it can be derived locally; the fetched rules
    /// document remains authoritative (see [`ContestKind::for_slug`]).
    pub kind: Option<ContestKind>,
}

/// A competition session: the association of contest, division, account,
/// workspace, rules, and jobs that clients operate through (C-02,
/// architecture.md §2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContestSession {
    /// Session identifier.
    pub id: SessionId,
    /// Competition domain this session belongs to.
    pub kind: CompetitionKind,
    /// Contest this session is bound to, if any.
    pub contest: Option<ContestBinding>,
    /// Current lifecycle phase.
    pub phase: SessionPhase,
    /// Official-participation mode.
    pub participation: Participation,
    /// `AtCoder` account handle used for this session, once known.
    pub account: Option<String>,
    /// Root directory of the session workspace; editable sources live
    /// under it as regular files.
    pub workspace_root: PathBuf,
    /// Versioned rules state; [`RulesAvailability::Unknown`] is explicit.
    pub rules: RulesAvailability,
    /// Jobs currently associated with this session (C-06).
    pub jobs: BTreeSet<JobId>,
    /// When the session was created.
    pub created_at: SystemTime,
    /// When the current [`SessionPhase`] was entered; for terminal phases
    /// this is the end time.
    pub phase_entered_at: SystemTime,
}

impl ContestSession {
    /// Creates a `Created`-phase practice session rooted at
    /// `workspace_root`.
    #[must_use]
    pub fn new(id: SessionId, kind: CompetitionKind, workspace_root: PathBuf) -> Self {
        Self {
            id,
            kind,
            contest: None,
            phase: SessionPhase::Created,
            participation: Participation::Practice,
            account: None,
            workspace_root,
            rules: RulesAvailability::Unknown(crate::rules::RulesUnknownReason::NotFetched),
            jobs: BTreeSet::new(),
            created_at: SystemTime::now(),
            phase_entered_at: SystemTime::now(),
        }
    }

    /// Binds the session to a contest slug, deriving the kind when the
    /// slug prefix is unambiguous.
    #[must_use]
    pub fn with_contest(mut self, slug: impl Into<String>) -> Self {
        let slug = slug.into();
        self.contest = Some(ContestBinding {
            kind: ContestKind::for_slug(&slug),
            slug,
        });
        self
    }

    /// Overrides the contest kind when the slug alone cannot determine it
    /// (e.g. `ahc` short- vs long-term, resolved from fetched rules).
    #[must_use]
    pub fn with_contest_kind(mut self, kind: ContestKind) -> Self {
        if let Some(binding) = &mut self.contest {
            binding.kind = Some(kind);
        }
        self
    }

    /// Sets the official-participation mode.
    #[must_use]
    pub fn with_participation(mut self, participation: Participation) -> Self {
        self.participation = participation;
        self
    }

    /// Sets the `AtCoder` account handle for the session.
    #[must_use]
    pub fn with_account(mut self, account: impl Into<String>) -> Self {
        self.account = Some(account.into());
        self
    }

    /// Applies a lifecycle transition, rejecting illegal phase moves.
    ///
    /// # Errors
    ///
    /// Returns [`TransitionError`] when the transition is not legal from
    /// the current [`SessionPhase`].
    pub fn transition(
        &mut self,
        transition: SessionTransition,
        now: SystemTime,
    ) -> Result<(), TransitionError> {
        let next = match (self.phase, transition) {
            (SessionPhase::Created, SessionTransition::Register) => SessionPhase::Registered,
            (SessionPhase::Created | SessionPhase::Registered, SessionTransition::Prepare) => {
                SessionPhase::Prepared
            }
            (SessionPhase::Prepared, SessionTransition::Start)
            | (SessionPhase::Paused, SessionTransition::Resume) => SessionPhase::Active,
            (SessionPhase::Active, SessionTransition::Pause) => SessionPhase::Paused,
            (phase, SessionTransition::Finish) if phase.is_open() => SessionPhase::Finished,
            (phase, SessionTransition::Abandon) if phase.is_open() => SessionPhase::Abandoned,
            (from, transition) => {
                return Err(TransitionError { from, transition });
            }
        };
        self.phase = next;
        self.phase_entered_at = now;
        Ok(())
    }

    /// Whether `path` lies inside this session's workspace. Both sides
    /// are canonicalized before the component-wise comparison so
    /// symlinked spellings of the same directory (e.g. `/tmp` vs
    /// `/private/tmp` on macOS) match; this also keeps sessions persisted
    /// with unresolved roots resolvable. Callers pass absolute paths.
    #[must_use]
    pub fn workspace_contains(&self, path: &Path) -> bool {
        crate::paths::canonicalize(path)
            .starts_with(crate::paths::canonicalize(&self.workspace_root))
    }

    /// Places `now` against the official contest period recorded in the
    /// rules. Returns [`ContestTiming::Unknown`] while rules or the period
    /// are unfetched — start/end detection must not guess (C-02).
    #[must_use]
    pub fn timing(&self, now: SystemTime) -> ContestTiming {
        let RulesAvailability::Available(rules) = &self.rules else {
            return ContestTiming::Unknown;
        };
        let Some(period) = rules.period else {
            return ContestTiming::Unknown;
        };
        if now < period.starts_at {
            ContestTiming::Upcoming {
                starts_at: period.starts_at,
            }
        } else if now < period.ends_at {
            ContestTiming::Running {
                ends_at: period.ends_at,
            }
        } else {
            ContestTiming::Ended {
                ends_at: period.ends_at,
            }
        }
    }

    /// Time left in the contest window, only while [`Self::timing`] is
    /// `Running`. Paused sessions still report the remaining contest time
    /// — pausing suspends local work, not the server-side clock.
    #[must_use]
    pub fn remaining_time(&self, now: SystemTime) -> Option<Duration> {
        match self.timing(now) {
            ContestTiming::Running { ends_at } => ends_at.duration_since(now).ok(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{ContestPeriod, ContestRules, RulesUnknownReason, RulesVersion};
    use std::time::Duration;

    fn session(id: &str) -> ContestSession {
        ContestSession::new(
            SessionId::new(id),
            CompetitionKind::Algorithm,
            PathBuf::from("/ws"),
        )
    }

    fn rules_with_period(start: SystemTime, end: SystemTime) -> RulesAvailability {
        RulesAvailability::Available(ContestRules {
            kind: ContestKind::Abc,
            division: None,
            period: Some(ContestPeriod::new(start, end).expect("valid period")),
            version: RulesVersion {
                label: "2026-10-14".to_owned(),
                effective_at: start,
            },
            fetched_at: start,
        })
    }

    #[test]
    fn new_session_is_created_practice_and_unbound() {
        let s = session("s-1");
        assert_eq!(s.phase, SessionPhase::Created);
        assert_eq!(s.participation, Participation::Practice);
        assert_eq!(s.contest, None);
        assert_eq!(
            s.rules,
            RulesAvailability::Unknown(RulesUnknownReason::NotFetched)
        );
        assert!(s.jobs.is_empty());
        assert_eq!(s.workspace_root, PathBuf::from("/ws"));
    }

    #[test]
    fn happy_path_reaches_finished() {
        let mut s = session("s-1");
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        for transition in [
            SessionTransition::Register,
            SessionTransition::Prepare,
            SessionTransition::Start,
            SessionTransition::Finish,
        ] {
            s.transition(transition, t).expect("legal transition");
        }
        assert_eq!(s.phase, SessionPhase::Finished);
        assert_eq!(s.phase_entered_at, t);
    }

    #[test]
    fn invalid_transitions_are_rejected() {
        let mut s = session("s-1");
        let t = SystemTime::UNIX_EPOCH;
        assert!(matches!(
            s.transition(SessionTransition::Start, t),
            Err(TransitionError {
                from: SessionPhase::Created,
                transition: SessionTransition::Start,
            })
        ));
        // Register then Start still skips Prepare.
        s.transition(SessionTransition::Register, t)
            .expect("register");
        assert!(s.transition(SessionTransition::Start, t).is_err());
    }

    #[test]
    fn pause_and_resume_roundtrip() {
        let mut s = session("s-1");
        let t0 = SystemTime::UNIX_EPOCH;
        s.transition(SessionTransition::Prepare, t0)
            .expect("prepare");
        s.transition(SessionTransition::Start, t0).expect("start");
        s.transition(SessionTransition::Pause, t0 + Duration::from_secs(1))
            .expect("pause");
        assert_eq!(s.phase, SessionPhase::Paused);
        // Pause is not terminal: finish and resume both remain legal.
        s.transition(SessionTransition::Resume, t0 + Duration::from_secs(2))
            .expect("resume");
        assert_eq!(s.phase, SessionPhase::Active);
        assert!(s.transition(SessionTransition::Pause, t0).is_ok());
        s.transition(SessionTransition::Finish, t0).expect("finish");
        assert!(s.phase.is_terminal());
    }

    #[test]
    fn terminal_phases_reject_everything() {
        let mut s = session("s-1");
        s.transition(SessionTransition::Abandon, SystemTime::UNIX_EPOCH)
            .expect("abandon from created");
        assert_eq!(s.phase, SessionPhase::Abandoned);
        for t in [
            SessionTransition::Register,
            SessionTransition::Prepare,
            SessionTransition::Start,
            SessionTransition::Pause,
            SessionTransition::Resume,
            SessionTransition::Finish,
            SessionTransition::Abandon,
        ] {
            assert!(s.transition(t, SystemTime::UNIX_EPOCH).is_err());
        }
    }

    #[test]
    fn contest_binding_derives_kind_from_slug() {
        let s = session("s-1")
            .with_contest("abc351")
            .with_participation(Participation::Contest)
            .with_account("example_user");
        let binding = s.contest.as_ref().expect("bound");
        assert_eq!(binding.slug, "abc351");
        assert_eq!(binding.kind, Some(ContestKind::Abc));
        assert_eq!(s.participation, Participation::Contest);
        assert_eq!(s.account.as_deref(), Some("example_user"));

        // ahc slugs stay unknown until rules are fetched.
        let ahc = session("s-2").with_contest("ahc001");
        assert_eq!(ahc.contest.as_ref().expect("bound").kind, None);
    }

    #[test]
    fn timing_tracks_contest_period() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let end = start + Duration::from_secs(600);
        let mut s = session("s-1");
        s.rules = rules_with_period(start, end);

        assert_eq!(
            s.timing(start - Duration::from_secs(1)),
            ContestTiming::Upcoming { starts_at: start }
        );
        assert_eq!(s.timing(start), ContestTiming::Running { ends_at: end });
        assert_eq!(s.remaining_time(start), Some(Duration::from_secs(600)));
        assert_eq!(s.timing(end), ContestTiming::Ended { ends_at: end });
        assert_eq!(s.remaining_time(end), None);
    }

    #[test]
    fn timing_is_unknown_without_rules_or_period() {
        let s = session("s-1");
        assert_eq!(s.timing(SystemTime::now()), ContestTiming::Unknown);

        let mut s2 = session("s-2");
        s2.rules = RulesAvailability::Available(ContestRules {
            kind: ContestKind::AhcLong,
            division: Some(crate::rules::Division::HumanOnly),
            period: None,
            version: RulesVersion {
                label: "v1".to_owned(),
                effective_at: SystemTime::UNIX_EPOCH,
            },
            fetched_at: SystemTime::UNIX_EPOCH,
        });
        assert_eq!(s2.timing(SystemTime::now()), ContestTiming::Unknown);
    }

    #[test]
    fn workspace_contains_uses_component_prefix() {
        let s = ContestSession::new(
            SessionId::new("s-1"),
            CompetitionKind::Heuristic,
            PathBuf::from("/home/u/ws/abc351"),
        );
        assert!(s.workspace_contains(Path::new("/home/u/ws/abc351/a/main.rs")));
        assert!(s.workspace_contains(Path::new("/home/u/ws/abc351")));
        assert!(!s.workspace_contains(Path::new("/home/u/ws/abc351x/a.rs")));
        assert!(!s.workspace_contains(Path::new("/home/u/other")));
    }

    #[cfg(unix)]
    #[test]
    fn workspace_contains_matches_across_symlinked_spellings() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let real = tmp.path().join("real-ws");
        std::fs::create_dir_all(&real).expect("mkdir");
        let link = tmp.path().join("link-ws");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");

        // Session stored with the unresolved spelling (pre-canonicalization
        // sessions, or a client that passed the symlinked path).
        let s = ContestSession::new(
            SessionId::new("s-1"),
            CompetitionKind::Algorithm,
            link.clone(),
        );
        assert!(s.workspace_contains(&real.join("sub/file.rs")));
        assert!(s.workspace_contains(&link.join("sub/file.rs")));

        // And the reverse: canonical root, symlinked hint.
        let s = ContestSession::new(
            SessionId::new("s-2"),
            CompetitionKind::Algorithm,
            std::fs::canonicalize(&real).expect("canon"),
        );
        assert!(s.workspace_contains(&link.join("sub/file.rs")));
        assert!(!s.workspace_contains(&tmp.path().join("other/file.rs")));
    }

    #[test]
    fn session_roundtrips_through_json() {
        let mut s = session("s-2");
        s.transition(SessionTransition::Prepare, SystemTime::UNIX_EPOCH)
            .expect("prepare");
        let json = serde_json::to_string(&s).expect("serialize");
        let back: ContestSession = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.phase, SessionPhase::Prepared);
        assert_eq!(back.kind, CompetitionKind::Algorithm);
        assert_eq!(back.id.as_str(), "s-2");
    }
}
