//! Target resolution: map an operation's hints — explicit session,
//! working directory, editing file — to exactly one [`ContestSession`]
//! (C-02, use-cases.md 操作モデルの原則).
//!
//! Resolution never guesses. Ambiguous hints are an error that requires
//! an explicit target, and [`SessionRegistry::resolve_for_submit`] is
//! stricter still: it refuses the single-session fallback and requires a
//! concrete source file, because submission is the path where an implicit
//! wrong target does the most damage (不変条件 §4-3).
//!
//! There is no global "current problem": every operation names its target
//! through these hints or an explicit session id.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::registry::SessionRegistry;
use crate::session::{CompetitionKind, ContestSession, Participation, SessionId, SessionPhase};
use crate::store::SessionStore;

/// Hints an operation carries for target resolution.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetRequest {
    /// Explicit session id; always wins when present and valid.
    pub session: Option<SessionId>,
    /// Client working directory, typically absolute.
    pub cwd: Option<PathBuf>,
    /// File the user is currently editing, when the client knows it.
    pub editing_file: Option<PathBuf>,
}

/// The resolved operation target: which session, and which in-workspace
/// subject the hints pointed at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedTarget {
    /// Session the operation applies to.
    pub session: SessionId,
    /// Competition domain of the session (selects the engine).
    pub kind: CompetitionKind,
    /// Bound contest slug, if any.
    pub contest: Option<String>,
    /// Lifecycle phase at resolution time.
    pub phase: SessionPhase,
    /// Official-participation mode.
    pub participation: Participation,
    /// The hint path that identified the session (editing file preferred
    /// over cwd), or `None` for explicit/fallback resolution.
    pub subject: Option<PathBuf>,
}

/// Hints for submission target resolution.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitRequest {
    /// Explicit session id.
    pub session: Option<SessionId>,
    /// Explicit source file to submit.
    pub source: Option<PathBuf>,
    /// Client working directory.
    pub cwd: Option<PathBuf>,
    /// File the user is currently editing.
    pub editing_file: Option<PathBuf>,
}

/// A conservatively resolved submission target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitTarget {
    /// Session the submission belongs to.
    pub session: SessionId,
    /// Competition domain of the session.
    pub kind: CompetitionKind,
    /// Bound contest slug, if any.
    pub contest: Option<String>,
    /// Lifecycle phase at resolution time.
    pub phase: SessionPhase,
    /// The fixed source file to submit.
    pub source: PathBuf,
}

/// Why target resolution failed.
#[derive(Debug, Error)]
pub enum ResolutionError {
    /// The explicitly named session does not exist.
    #[error("unknown session `{0}`")]
    UnknownSession(SessionId),
    /// The explicitly named session is finished or abandoned; it cannot
    /// take new operations.
    #[error("session `{0}` is closed")]
    SessionClosed(SessionId),
    /// No session matched the given hints.
    #[error("no session matches the target hints; specify a session explicitly")]
    NoMatchingSession,
    /// Hints point at more than one session; an explicit target is
    /// required.
    #[error("ambiguous target between sessions: {}", format_candidates(.candidates))]
    AmbiguousSession {
        /// Candidate session ids, in deterministic order.
        candidates: Vec<SessionId>,
    },
}

fn format_candidates(candidates: &[SessionId]) -> String {
    candidates
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Why submission target resolution failed.
#[derive(Debug, Error)]
pub enum SubmitResolutionError {
    /// Session resolution failed.
    #[error(transparent)]
    Resolution(#[from] ResolutionError),
    /// No concrete source file could be determined. Submission never
    /// guesses which file to send.
    #[error("submission requires an explicit source file or an editing-file hint")]
    MissingSource,
}

/// A hint path together with the session it identified.
struct HintMatch<'a> {
    session: &'a ContestSession,
    hint: PathBuf,
}

impl<S: SessionStore> SessionRegistry<S> {
    /// Resolves the operation target from explicit and implicit hints.
    ///
    /// Precedence: an explicit session id wins; otherwise the editing-file
    /// and cwd hints are matched against session workspaces. When both
    /// hints are present they must agree — disagreement is ambiguous.
    /// When neither matches, exactly one open session may be used as an
    /// unambiguous fallback.
    ///
    /// Only open (non-terminal) sessions are candidates; finished and
    /// abandoned sessions never silently absorb operations.
    ///
    /// # Errors
    ///
    /// Returns [`ResolutionError::UnknownSession`],
    /// [`ResolutionError::SessionClosed`], [`ResolutionError::NoMatchingSession`],
    /// or [`ResolutionError::AmbiguousSession`] when no unique target can
    /// be established.
    pub fn resolve(&self, request: &TargetRequest) -> Result<ResolvedTarget, ResolutionError> {
        self.resolve_inner(request, true)
    }

    /// Resolves a submission target conservatively.
    ///
    /// Stricter than [`SessionRegistry::resolve`]: the single-session
    /// fallback is disabled (a submission must name its session or match
    /// a workspace hint), and a concrete source file is required —
    /// explicit `source` first, then the editing-file hint.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitResolutionError::Resolution`] when the session
    /// cannot be resolved unambiguously, or
    /// [`SubmitResolutionError::MissingSource`] when no source file is
    /// known.
    pub fn resolve_for_submit(
        &self,
        request: &SubmitRequest,
    ) -> Result<SubmitTarget, SubmitResolutionError> {
        let hints = TargetRequest {
            session: request.session.clone(),
            cwd: request.cwd.clone(),
            editing_file: request.editing_file.clone(),
        };
        let resolved = self
            .resolve_inner(&hints, false)
            .map_err(SubmitResolutionError::Resolution)?;
        let source = request
            .source
            .clone()
            .or_else(|| request.editing_file.clone())
            .ok_or(SubmitResolutionError::MissingSource)?;
        Ok(SubmitTarget {
            session: resolved.session,
            kind: resolved.kind,
            contest: resolved.contest,
            phase: resolved.phase,
            source,
        })
    }

    fn resolve_inner(
        &self,
        request: &TargetRequest,
        allow_singleton_fallback: bool,
    ) -> Result<ResolvedTarget, ResolutionError> {
        if let Some(id) = &request.session {
            let session = self
                .sessions
                .get(id)
                .ok_or_else(|| ResolutionError::UnknownSession(id.clone()))?;
            if !session.phase.is_open() {
                return Err(ResolutionError::SessionClosed(id.clone()));
            }
            let subject = Self::explicit_subject(session, request);
            return Ok(Self::target(session, subject));
        }

        let file_match = request
            .editing_file
            .as_deref()
            .map(|hint| self.deepest_match(hint))
            .transpose()?
            .flatten();
        let cwd_match = request
            .cwd
            .as_deref()
            .map(|hint| self.deepest_match(hint))
            .transpose()?
            .flatten();

        let matched = match (file_match, cwd_match) {
            (Some(file), Some(cwd)) if file.session.id == cwd.session.id => file,
            (Some(file), Some(cwd)) => {
                return Err(ResolutionError::AmbiguousSession {
                    candidates: vec![file.session.id.clone(), cwd.session.id.clone()],
                });
            }
            (Some(m), None) | (None, Some(m)) => m,
            (None, None) => {
                if !allow_singleton_fallback {
                    return Err(ResolutionError::NoMatchingSession);
                }
                let mut open = self
                    .sessions
                    .values()
                    .filter(|session| session.phase.is_open());
                match (open.next(), open.next()) {
                    (Some(only), None) => {
                        return Ok(Self::target(only, None));
                    }
                    _ => return Err(ResolutionError::NoMatchingSession),
                }
            }
        };

        Ok(Self::target(matched.session, Some(matched.hint)))
    }

    /// The in-workspace subject for an explicit session: the editing file
    /// when it lies inside the workspace, else the cwd when it does.
    fn explicit_subject(session: &ContestSession, request: &TargetRequest) -> Option<PathBuf> {
        request
            .editing_file
            .as_ref()
            .filter(|path| session.workspace_contains(path))
            .or_else(|| {
                request
                    .cwd
                    .as_ref()
                    .filter(|path| session.workspace_contains(path))
            })
            .cloned()
    }

    /// Finds the open session whose workspace root most deeply contains
    /// `hint`. Equal-depth matches across different sessions are
    /// ambiguous (e.g. nested or duplicated workspaces).
    fn deepest_match(&self, hint: &Path) -> Result<Option<HintMatch<'_>>, ResolutionError> {
        let mut best_depth = 0usize;
        let mut matches: Vec<HintMatch<'_>> = Vec::new();
        for session in self
            .sessions
            .values()
            .filter(|session| session.phase.is_open() && session.workspace_contains(hint))
        {
            // Depth is measured on the canonical root so a session
            // stored with an unresolved symlink spelling competes
            // fairly against canonically stored ones.
            let depth = crate::paths::canonicalize(&session.workspace_root)
                .components()
                .count();
            if matches.is_empty() || depth > best_depth {
                best_depth = depth;
                matches.clear();
                matches.push(HintMatch {
                    session,
                    hint: hint.to_path_buf(),
                });
            } else if depth == best_depth {
                matches.push(HintMatch {
                    session,
                    hint: hint.to_path_buf(),
                });
            }
        }
        match matches.len() {
            0 => Ok(None),
            1 => Ok(matches.pop()),
            _ => Err(ResolutionError::AmbiguousSession {
                candidates: matches.iter().map(|m| m.session.id.clone()).collect(),
            }),
        }
    }

    fn target(session: &ContestSession, subject: Option<PathBuf>) -> ResolvedTarget {
        ResolvedTarget {
            session: session.id.clone(),
            kind: session.kind,
            contest: session.contest.as_ref().map(|binding| binding.slug.clone()),
            phase: session.phase,
            participation: session.participation,
            subject,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::SessionRegistry;
    use crate::session::{CompetitionKind, SessionTransition};
    use crate::store::InMemorySessionStore;
    use std::path::PathBuf;

    fn registry() -> SessionRegistry<InMemorySessionStore> {
        SessionRegistry::open_local(InMemorySessionStore::new()).expect("open")
    }

    fn add(reg: &mut SessionRegistry<InMemorySessionStore>, id: &str, root: impl AsRef<Path>) {
        reg.create(ContestSession::new(
            SessionId::new(id),
            CompetitionKind::Algorithm,
            root.as_ref().to_path_buf(),
        ))
        .expect("create");
        reg.transition(&SessionId::new(id), SessionTransition::Prepare)
            .expect("prepare");
        reg.transition(&SessionId::new(id), SessionTransition::Start)
            .expect("start");
    }

    fn req() -> TargetRequest {
        TargetRequest::default()
    }

    #[test]
    fn cwd_inside_workspace_resolves_session() {
        let mut reg = registry();
        add(&mut reg, "s-1", "/home/u/abc351");
        add(&mut reg, "s-2", "/home/u/ahc001");

        let resolved = reg
            .resolve(&TargetRequest {
                cwd: Some(PathBuf::from("/home/u/abc351/a")),
                ..req()
            })
            .expect("resolve");
        assert_eq!(resolved.session.as_str(), "s-1");
        assert_eq!(resolved.subject, Some(PathBuf::from("/home/u/abc351/a")));
    }

    #[test]
    fn editing_file_resolves_and_beats_cwd_of_same_session() {
        let mut reg = registry();
        add(&mut reg, "s-1", "/home/u/abc351");

        let resolved = reg
            .resolve(&TargetRequest {
                cwd: Some(PathBuf::from("/home/u/abc351")),
                editing_file: Some(PathBuf::from("/home/u/abc351/c/main.rs")),
                ..req()
            })
            .expect("resolve");
        assert_eq!(
            resolved.subject,
            Some(PathBuf::from("/home/u/abc351/c/main.rs"))
        );
    }

    #[test]
    fn conflicting_file_and_cwd_hints_are_ambiguous() {
        let mut reg = registry();
        add(&mut reg, "s-1", "/home/u/abc351");
        add(&mut reg, "s-2", "/home/u/ahc001");

        let err = reg
            .resolve(&TargetRequest {
                cwd: Some(PathBuf::from("/home/u/abc351")),
                editing_file: Some(PathBuf::from("/home/u/ahc001/main.rs")),
                ..req()
            })
            .expect_err("must be ambiguous");
        assert!(matches!(
            err,
            ResolutionError::AmbiguousSession { ref candidates }
                if candidates.len() == 2
        ));
    }

    #[test]
    fn two_sessions_at_same_depth_are_ambiguous() {
        let mut reg = registry();
        // Overlapping roots: neither is deeper than the other.
        add(&mut reg, "s-1", "/home/u/ws");
        add(&mut reg, "s-2", "/home/u/ws");

        let err = reg
            .resolve(&TargetRequest {
                cwd: Some(PathBuf::from("/home/u/ws/task")),
                ..req()
            })
            .expect_err("must be ambiguous");
        assert!(matches!(err, ResolutionError::AmbiguousSession { .. }));
    }

    #[test]
    fn deeper_workspace_root_wins() {
        let mut reg = registry();
        add(&mut reg, "s-1", "/home/u/ws");
        add(&mut reg, "s-2", "/home/u/ws/abc351");

        let resolved = reg
            .resolve(&TargetRequest {
                cwd: Some(PathBuf::from("/home/u/ws/abc351/a")),
                ..req()
            })
            .expect("resolve");
        assert_eq!(resolved.session.as_str(), "s-2");
    }

    #[test]
    fn no_match_without_fallback_errors() {
        let mut reg = registry();
        add(&mut reg, "s-1", "/home/u/abc351");
        add(&mut reg, "s-2", "/home/u/ahc001");

        let err = reg.resolve(&req()).expect_err("no hints, two sessions");
        assert!(matches!(err, ResolutionError::NoMatchingSession));
    }

    #[test]
    fn single_open_session_is_unambiguous_fallback() {
        let mut reg = registry();
        add(&mut reg, "s-1", "/home/u/abc351");

        let resolved = reg.resolve(&req()).expect("singleton fallback");
        assert_eq!(resolved.session.as_str(), "s-1");
        assert_eq!(resolved.subject, None);
    }

    #[test]
    fn finished_sessions_are_not_candidates() {
        let mut reg = registry();
        add(&mut reg, "s-1", "/home/u/abc351");
        reg.transition(&SessionId::new("s-1"), SessionTransition::Finish)
            .expect("finish");
        add(&mut reg, "s-2", "/home/u/other");

        // cwd inside the finished session's workspace no longer matches;
        // the only open session is the fallback.
        let resolved = reg
            .resolve(&TargetRequest {
                cwd: Some(PathBuf::from("/home/u/abc351/a")),
                ..req()
            })
            .expect("resolve");
        assert_eq!(resolved.session.as_str(), "s-2");
    }

    #[test]
    fn explicit_session_wins_and_validates() {
        let mut reg = registry();
        add(&mut reg, "s-1", "/home/u/abc351");
        add(&mut reg, "s-2", "/home/u/ahc001");

        let resolved = reg
            .resolve(&TargetRequest {
                session: Some(SessionId::new("s-2")),
                cwd: Some(PathBuf::from("/home/u/abc351")),
                ..req()
            })
            .expect("resolve");
        assert_eq!(resolved.session.as_str(), "s-2");
        // Explicit session + cwd outside its workspace → no subject.
        assert_eq!(resolved.subject, None);

        assert!(matches!(
            reg.resolve(&TargetRequest {
                session: Some(SessionId::new("ghost")),
                ..req()
            }),
            Err(ResolutionError::UnknownSession(_))
        ));
    }

    #[test]
    fn explicit_session_reports_in_workspace_subject() {
        let mut reg = registry();
        add(&mut reg, "s-1", "/home/u/abc351");

        let resolved = reg
            .resolve(&TargetRequest {
                session: Some(SessionId::new("s-1")),
                editing_file: Some(PathBuf::from("/home/u/abc351/c/main.rs")),
                ..req()
            })
            .expect("resolve");
        assert_eq!(
            resolved.subject,
            Some(PathBuf::from("/home/u/abc351/c/main.rs"))
        );
    }

    #[test]
    fn submit_requires_unambiguous_session_and_source() {
        let mut reg = registry();
        add(&mut reg, "s-1", "/home/u/abc351");

        // Singleton fallback is disabled for submit: no hints → error.
        let err = reg
            .resolve_for_submit(&SubmitRequest::default())
            .expect_err("submit must not guess the session");
        assert!(matches!(
            err,
            SubmitResolutionError::Resolution(ResolutionError::NoMatchingSession)
        ));

        // Session resolves via cwd but no source → MissingSource.
        let err = reg
            .resolve_for_submit(&SubmitRequest {
                cwd: Some(PathBuf::from("/home/u/abc351")),
                ..SubmitRequest::default()
            })
            .expect_err("source required");
        assert!(matches!(err, SubmitResolutionError::MissingSource));

        // Explicit source completes the target.
        let target = reg
            .resolve_for_submit(&SubmitRequest {
                cwd: Some(PathBuf::from("/home/u/abc351")),
                source: Some(PathBuf::from("/home/u/abc351/c/main.rs")),
                ..SubmitRequest::default()
            })
            .expect("submit target");
        assert_eq!(target.session.as_str(), "s-1");
        assert_eq!(target.source, PathBuf::from("/home/u/abc351/c/main.rs"));
    }

    /// Sessions persisted before workspace roots were canonicalized
    /// (e.g. `/tmp/ws` on macOS) must still resolve hints that arrive in
    /// canonical form (`/private/tmp/ws`), and vice versa (issue #96).
    #[cfg(unix)]
    #[test]
    fn symlinked_workspace_root_resolves_canonical_hints() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let real = tmp.path().join("real-ws");
        std::fs::create_dir_all(real.join("sub")).expect("mkdir");
        let link = tmp.path().join("link-ws");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");

        let mut reg = registry();
        // Stored root keeps the unresolved spelling, as older sessions do.
        // A second session disables the singleton fallback so resolution
        // must actually match the workspace.
        add(&mut reg, "s-1", &link);
        add(&mut reg, "s-2", tmp.path().join("other-ws"));

        // cwd reported in canonical form still matches.
        let resolved = reg
            .resolve(&TargetRequest {
                cwd: Some(real.join("sub")),
                ..req()
            })
            .expect("resolve");
        assert_eq!(resolved.session.as_str(), "s-1");

        // A not-yet-created editing file under the symlinked spelling
        // resolves through the deepest existing ancestor.
        let resolved = reg
            .resolve(&TargetRequest {
                editing_file: Some(link.join("sub/new-file.rs")),
                ..req()
            })
            .expect("resolve");
        assert_eq!(resolved.session.as_str(), "s-1");
    }

    #[test]
    fn submit_uses_editing_file_as_source() {
        let mut reg = registry();
        add(&mut reg, "s-1", "/home/u/abc351");

        let target = reg
            .resolve_for_submit(&SubmitRequest {
                editing_file: Some(PathBuf::from("/home/u/abc351/c/main.rs")),
                ..SubmitRequest::default()
            })
            .expect("submit target");
        assert_eq!(target.source, PathBuf::from("/home/u/abc351/c/main.rs"));
    }

    #[test]
    fn submit_refuses_ambiguous_sessions() {
        let mut reg = registry();
        add(&mut reg, "s-1", "/home/u/ws");
        add(&mut reg, "s-2", "/home/u/ws");

        let err = reg
            .resolve_for_submit(&SubmitRequest {
                cwd: Some(PathBuf::from("/home/u/ws/task")),
                source: Some(PathBuf::from("/home/u/ws/task/main.rs")),
                ..SubmitRequest::default()
            })
            .expect_err("ambiguous submit must fail");
        assert!(matches!(
            err,
            SubmitResolutionError::Resolution(ResolutionError::AmbiguousSession { .. })
        ));
    }
}
