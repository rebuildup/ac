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

use ac_services::problem_ref::ProblemRef;
use ac_services::work_unit::{LocatedBinding, UnitKind, WorkUnitBinding};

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
    /// Work-unit binding id when the hints located a `unit.json` (or a
    /// legacy `workspace.json` mapping). Additive: absent from payloads
    /// produced before binding resolution existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_id: Option<String>,
    /// Official problem identity from the located binding, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem_ref: Option<ProblemRef>,
    /// Root directory of the located work unit, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_root: Option<PathBuf>,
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
    /// Work-unit binding id located during resolution, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_id: Option<String>,
    /// Official problem identity from the located binding, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem_ref: Option<ProblemRef>,
}

/// A target resolved binding-first: the work unit is the primary identity
/// and a session is an optional association (issue #498). Fully local
/// units resolve here with `session: None` — no fake session, contest, or
/// URL is invented. Finished/abandoned sessions still associate when
/// their workspace contains the unit, so their workspaces stay
/// resolvable for local operations; official submission keeps its
/// stricter [`SessionRegistry::resolve_for_submit`] gate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedUnitTarget {
    /// The located work-unit binding record.
    pub binding: WorkUnitBinding,
    /// Unit root directory holding `.ac/unit.json` (or the problem
    /// directory synthesized from a legacy `workspace.json`).
    pub unit_root: PathBuf,
    /// Competition domain (binding kind, or associated session's kind).
    pub kind: CompetitionKind,
    /// Associated session, when a session workspace contains the unit.
    pub session: Option<SessionId>,
    /// Associated session phase at resolution time, when any.
    pub phase: Option<SessionPhase>,
    /// Official-participation mode of the associated session, when any.
    pub participation: Option<Participation>,
    /// The hint path that located the unit, when hint-based.
    pub subject: Option<PathBuf>,
    /// Project-relative editable source path from the binding, when
    /// recorded.
    pub source: Option<PathBuf>,
    /// Directory holding the unit's `unit.json` record:
    /// `<unit>/.ac` for legacy units, `<workspace>/.ac/units/<unit>`
    /// for single-package units (#522). Additive; absent in payloads
    /// produced before shared records existed — derive it from
    /// [`Self::record_dir`] fallback via [`Self::unit_paths`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_dir: Option<PathBuf>,
}

impl ResolvedUnitTarget {
    /// Official problem identity of the unit, when attached.
    #[must_use]
    pub fn problem_ref(&self) -> Option<&ProblemRef> {
        self.binding.problem_ref()
    }

    /// Whether this unit has any official attachment.
    #[must_use]
    pub fn is_official(&self) -> bool {
        self.binding.official.is_some()
    }

    /// Directory holding this unit's `unit.json` record, deriving the
    /// legacy `<unit_root>/.ac` location when the payload predates the
    /// field (#522).
    #[must_use]
    pub fn record_dir(&self) -> PathBuf {
        self.record_dir
            .clone()
            .unwrap_or_else(|| ac_services::work_unit::unit_record_dir(&self.unit_root))
    }

    /// Unit label used by workspace metadata and CLI selectors: the
    /// record directory's own name for shared `.ac/units/<unit>`
    /// records, the unit directory name for legacy units (#522).
    #[must_use]
    pub fn unit_name(&self) -> String {
        let record_dir = self.record_dir();
        let legacy = record_dir == ac_services::work_unit::unit_record_dir(&self.unit_root);
        let dir = if legacy { &self.unit_root } else { &record_dir };
        dir.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "unit".to_owned())
    }

    /// Resolved filesystem locations of this unit (#522): shared
    /// single-package units resolve through their binding's source
    /// record; everything else falls back to per-problem conventions.
    #[must_use]
    pub fn unit_paths(&self) -> ac_services::unit_layout::UnitPaths {
        ac_services::unit_layout::paths_for_located(&LocatedBinding {
            unit_root: self.unit_root.clone(),
            record_dir: self.record_dir(),
            binding: self.binding.clone(),
        })
    }
}

impl From<UnitKind> for CompetitionKind {
    fn from(kind: UnitKind) -> Self {
        match kind {
            UnitKind::Algorithm => Self::Algorithm,
            UnitKind::Heuristic => Self::Heuristic,
        }
    }
}

impl From<CompetitionKind> for UnitKind {
    fn from(kind: CompetitionKind) -> Self {
        match kind {
            CompetitionKind::Algorithm => Self::Algorithm,
            CompetitionKind::Heuristic => Self::Heuristic,
        }
    }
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
    /// No session or work-unit binding matched the given hints.
    #[error(
        "no session or work-unit binding matches the target hints; run inside a work unit, \
         fetch an official problem with `ac get <problem> --here`, or create a local unit \
         with `ac project unit-init`"
    )]
    NoMatchingSession,
    /// Hints point at more than one session; an explicit target is
    /// required.
    #[error("ambiguous target between sessions: {}", format_candidates(.candidates))]
    AmbiguousSession {
        /// Candidate session ids, in deterministic order.
        candidates: Vec<SessionId>,
    },
    /// The hints identify different persisted work units.
    #[error("target hints identify different work units")]
    AmbiguousWorkUnit,
    /// An explicit session does not contain the work unit selected by a path hint.
    #[error("the explicit session does not contain the work unit selected by the path hint")]
    SessionWorkUnitMismatch,
    /// A binding path exists but contains an unreadable or incompatible record.
    #[error("invalid work-unit binding: {0}")]
    InvalidWorkUnitBinding(String),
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
    /// Precedence (issue #498): an explicit session id wins; otherwise a
    /// work-unit binding located from the editing-file/cwd hint wins and
    /// enriches the result (`unit_id`, `problem_ref`, `unit_root`);
    /// otherwise the hints are matched against session workspaces. When
    /// both hints are present they must agree — disagreement is
    /// ambiguous. When neither matches, exactly one open session may be
    /// used as an unambiguous fallback.
    ///
    /// Finished/abandoned sessions are candidates for *hint* resolution
    /// (their workspaces stay resolvable for local operations, with the
    /// phase carried in the result), but an explicitly named closed
    /// session, and closed sessions generally for submission, are still
    /// rejected here as before — see [`Self::resolve_for_submit`]. A hint
    /// inside a local unit with no associated session is *not* absorbed
    /// by the singleton fallback; use [`Self::resolve_unit`] for the
    /// binding-primary result.
    ///
    /// # Errors
    ///
    /// Returns [`ResolutionError::UnknownSession`],
    /// [`ResolutionError::SessionClosed`], [`ResolutionError::NoMatchingSession`],
    /// or [`ResolutionError::AmbiguousSession`] when no unique target can
    /// be established.
    pub fn resolve(&self, request: &TargetRequest) -> Result<ResolvedTarget, ResolutionError> {
        self.resolve_inner(request, true, true)
    }

    /// Resolves a work-unit target binding-first (issue #498).
    ///
    /// The editing-file hint is preferred over cwd. A located binding
    /// (persisted `unit.json`, or synthesized from a legacy
    /// `workspace.json`) resolves even with no session record, and even
    /// when its associated session has finished or been abandoned; the
    /// session association is best-effort and never fabricated. Without a
    /// binding, an explicitly named session is resolved and its workspace
    /// searched for a unit rooted there.
    ///
    /// # Errors
    ///
    /// Returns [`ResolutionError::UnknownSession`] for an unknown explicit
    /// session, [`ResolutionError::AmbiguousSession`] for conflicting
    /// hints, or [`ResolutionError::NoMatchingSession`] when neither a
    /// binding nor a session matches.
    pub fn resolve_unit(
        &self,
        request: &TargetRequest,
    ) -> Result<ResolvedUnitTarget, ResolutionError> {
        let explicit = request
            .session
            .as_ref()
            .map(|id| {
                self.sessions
                    .get(id)
                    .ok_or_else(|| ResolutionError::UnknownSession(id.clone()))
            })
            .transpose()?;
        let editing = request
            .editing_file
            .as_deref()
            .map(ac_services::work_unit::locate_unit_for_path)
            .transpose()
            .map_err(|err| ResolutionError::InvalidWorkUnitBinding(err.to_string()))?
            .flatten();
        let cwd = request
            .cwd
            .as_deref()
            .map(ac_services::work_unit::locate_unit_for_path)
            .transpose()
            .map_err(|err| ResolutionError::InvalidWorkUnitBinding(err.to_string()))?
            .flatten();
        if let (Some(editing), Some(cwd)) = (&editing, &cwd) {
            if editing.unit_root != cwd.unit_root {
                return Err(ResolutionError::AmbiguousWorkUnit);
            }
        }
        if let Some(located) = editing.or(cwd) {
            if let Some(session) = explicit {
                if !session.workspace_contains(&located.unit_root) {
                    return Err(ResolutionError::SessionWorkUnitMismatch);
                }
            }
            let subject = request.editing_file.clone().or_else(|| request.cwd.clone());
            return Ok(self.unit_target(located, subject, explicit));
        }
        if let Some(session) = explicit {
            let located = ac_services::work_unit::locate_unit_for_path(&session.workspace_root)
                .map_err(|err| ResolutionError::InvalidWorkUnitBinding(err.to_string()))?;
            if let Some(located) = located {
                return Ok(self.unit_target(located, None, Some(session)));
            }
        }
        Err(ResolutionError::NoMatchingSession)
    }

    /// Lists every persisted work-unit binding under `project_root`
    /// with its best session association (issue #504). This is the
    /// enumeration counterpart of [`Self::resolve_unit`]: fully local
    /// units appear with `session: None` — no session is fabricated —
    /// and units inside a session workspace carry that session's id
    /// plus phase/participation.
    #[must_use]
    pub fn list_units(&self, project_root: &Path) -> Vec<ResolvedUnitTarget> {
        without_shadowed_official_units(
            ac_services::work_unit::scan_units(project_root)
                .into_iter()
                .map(|located| self.unit_target(located, None, None))
                .collect(),
        )
    }

    /// Builds a [`ResolvedUnitTarget`] from a located binding, attaching
    /// the deepest session (open preferred) whose workspace contains the
    /// unit root, or the explicitly supplied session.
    fn unit_target(
        &self,
        located: LocatedBinding,
        subject: Option<PathBuf>,
        explicit: Option<&ContestSession>,
    ) -> ResolvedUnitTarget {
        unit_target_for(located, subject, explicit, self.sessions.values())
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
            .resolve_inner(&hints, false, false)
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
            unit_id: resolved.unit_id,
            problem_ref: resolved.problem_ref,
        })
    }

    fn resolve_inner(
        &self,
        request: &TargetRequest,
        allow_singleton_fallback: bool,
        allow_closed: bool,
    ) -> Result<ResolvedTarget, ResolutionError> {
        if let Some(id) = &request.session {
            let session = self
                .sessions
                .get(id)
                .ok_or_else(|| ResolutionError::UnknownSession(id.clone()))?;
            if !session.phase.is_open() && !allow_closed {
                return Err(ResolutionError::SessionClosed(id.clone()));
            }
            let subject = Self::explicit_subject(session, request);
            let located = subject
                .as_deref()
                .map(ac_services::work_unit::locate_unit_for_path)
                .transpose()
                .map_err(|err| ResolutionError::InvalidWorkUnitBinding(err.to_string()))?
                .flatten()
                .filter(|l| session.workspace_contains(&l.unit_root));
            return Ok(Self::target(session, subject, located));
        }

        if let Some(target) = self.resolve_binding_hints(request, allow_closed)? {
            return Ok(target);
        }

        let file_match = request
            .editing_file
            .as_deref()
            .map(|hint| self.deepest_match(hint, allow_closed))
            .transpose()?
            .flatten();
        let cwd_match = request
            .cwd
            .as_deref()
            .map(|hint| self.deepest_match(hint, allow_closed))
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
                        return Ok(Self::target(only, None, None));
                    }
                    _ => return Err(ResolutionError::NoMatchingSession),
                }
            }
        };

        Ok(Self::target(matched.session, Some(matched.hint), None))
    }

    // Binding-first: a hint inside a work unit resolves through that
    // unit's associated session when one exists (any phase when
    // `allow_closed`, open only otherwise). A located unit with no
    // associated session must not be absorbed by an unrelated session
    // below — `resolve_unit` is the API for that case.
    fn resolve_binding_hints(
        &self,
        request: &TargetRequest,
        allow_closed: bool,
    ) -> Result<Option<ResolvedTarget>, ResolutionError> {
        let located_file = request
            .editing_file
            .as_deref()
            .map(ac_services::work_unit::locate_unit_for_path)
            .transpose()
            .map_err(|err| ResolutionError::InvalidWorkUnitBinding(err.to_string()))?
            .flatten();
        let located_cwd = request
            .cwd
            .as_deref()
            .map(ac_services::work_unit::locate_unit_for_path)
            .transpose()
            .map_err(|err| ResolutionError::InvalidWorkUnitBinding(err.to_string()))?
            .flatten();
        if let (Some(file), Some(cwd)) = (&located_file, &located_cwd) {
            if file.unit_root != cwd.unit_root {
                let file_session = self.unit_target(file.clone(), None, None).session;
                let cwd_session = self.unit_target(cwd.clone(), None, None).session;
                return Err(match (file_session, cwd_session) {
                    (Some(a), Some(b)) => ResolutionError::AmbiguousSession {
                        candidates: vec![a, b],
                    },
                    _ => ResolutionError::NoMatchingSession,
                });
            }
        }
        let binding_choice = located_file
            .clone()
            .map(|l| (l, request.editing_file.clone().expect("file hint")))
            .or_else(|| {
                located_cwd
                    .clone()
                    .map(|l| (l, request.cwd.clone().expect("cwd hint")))
            });
        if let Some((located, hint)) = binding_choice {
            let unit_target = self.unit_target(located.clone(), Some(hint.clone()), None);
            let Some(session_id) = unit_target.session else {
                return Err(ResolutionError::NoMatchingSession);
            };
            if !allow_closed && unit_target.phase.is_some_and(|p| !p.is_open()) {
                return Err(ResolutionError::SessionClosed(session_id));
            }
            let session = self
                .sessions
                .get(&session_id)
                .ok_or_else(|| ResolutionError::UnknownSession(session_id.clone()))?;
            return Ok(Some(Self::target(session, Some(hint), Some(located))));
        }
        Ok(None)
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

    /// Finds the session whose workspace root most deeply contains
    /// `hint`. Equal-depth matches across different sessions are
    /// ambiguous (e.g. nested or duplicated workspaces). Closed sessions
    /// are candidates only when `allow_closed` (normal resolution);
    /// submission resolution passes `false`.
    fn deepest_match(
        &self,
        hint: &Path,
        allow_closed: bool,
    ) -> Result<Option<HintMatch<'_>>, ResolutionError> {
        let mut best_depth = 0usize;
        let mut matches: Vec<HintMatch<'_>> = Vec::new();
        for session in self.sessions.values().filter(|session| {
            (allow_closed || session.phase.is_open()) && session.workspace_contains(hint)
        }) {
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

    fn target(
        session: &ContestSession,
        subject: Option<PathBuf>,
        located: Option<LocatedBinding>,
    ) -> ResolvedTarget {
        ResolvedTarget {
            session: session.id.clone(),
            kind: session.kind,
            contest: session
                .contest
                .as_ref()
                .map(|binding| binding.slug.clone())
                .or_else(|| {
                    located
                        .as_ref()
                        .and_then(|l| l.binding.problem_ref())
                        .map(|p| p.contest().to_owned())
                }),
            phase: session.phase,
            participation: session.participation,
            subject,
            unit_id: located.as_ref().map(|l| l.binding.unit_id.clone()),
            problem_ref: located
                .as_ref()
                .and_then(|l| l.binding.problem_ref().cloned()),
            unit_root: located.map(|l| l.unit_root),
        }
    }
}

/// Snapshot variant of [`SessionRegistry::list_units`] (issue #500):
/// identical binding scan and session association, but sessions come
/// from a caller-held slice so the registry lock is not needed across
/// the project filesystem walk — the daemon save watcher enumerates
/// units on every scan interval. Fully local units appear with
/// `session: None`; no session is fabricated.
#[must_use]
pub fn list_units_for_sessions(
    sessions: &[ContestSession],
    project_root: &Path,
) -> Vec<ResolvedUnitTarget> {
    without_shadowed_official_units(
        ac_services::work_unit::scan_units(project_root)
            .into_iter()
            .map(|located| unit_target_for(located, None, None, sessions.iter()))
            .collect(),
    )
}

/// Drops sessionless official units whose problem ref is already claimed
/// by a session-associated unit (issue #535). A copied or migrated
/// workspace that merely shares the official attachment — e.g. a
/// pre-migration backup kept beside the live contest workspace — is not
/// a normal discovery target: it stays resolvable through explicit path
/// hints ([`SessionRegistry::resolve_unit`]) but never competes with
/// the session's own units in project-wide listings or watchers.
/// Sessionless duplicates with no session-associated claimant are kept;
/// choosing between them is the caller's explicit-workspace decision.
fn without_shadowed_official_units(units: Vec<ResolvedUnitTarget>) -> Vec<ResolvedUnitTarget> {
    let claimed: std::collections::BTreeSet<String> = units
        .iter()
        .filter(|unit| unit.session.is_some())
        .filter_map(|unit| unit.problem_ref().map(ToString::to_string))
        .collect();
    units
        .into_iter()
        .filter(|unit| {
            unit.session.is_some()
                || unit
                    .problem_ref()
                    .is_none_or(|reference| !claimed.contains(&reference.to_string()))
        })
        .collect()
}

/// Builds a [`ResolvedUnitTarget`] from a located binding against a
/// session iterator — the association half of
/// [`SessionRegistry::unit_target`] shared with
/// [`list_units_for_sessions`].
fn unit_target_for<'a>(
    located: LocatedBinding,
    subject: Option<PathBuf>,
    explicit: Option<&'a ContestSession>,
    sessions: impl Iterator<Item = &'a ContestSession>,
) -> ResolvedUnitTarget {
    let associated = explicit.or_else(|| {
        sessions
            .filter(|s| s.workspace_contains(&located.unit_root))
            .max_by(|a, b| {
                let depth = |s: &ContestSession| {
                    crate::paths::canonicalize(&s.workspace_root)
                        .components()
                        .count()
                };
                depth(a)
                    .cmp(&depth(b))
                    .then_with(|| b.phase.is_open().cmp(&a.phase.is_open()))
                    .then_with(|| a.id.cmp(&b.id))
            })
    });
    let source = located
        .binding
        .source
        .as_ref()
        .map(|source| source.path.clone());
    ResolvedUnitTarget {
        kind: associated.map_or_else(|| CompetitionKind::from(located.binding.kind), |s| s.kind),
        session: associated.map(|s| s.id.clone()),
        phase: associated.map(|s| s.phase),
        participation: associated.map(|s| s.participation),
        source,
        unit_root: located.unit_root.clone(),
        record_dir: Some(located.record_dir),
        binding: located.binding,
        subject,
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
    fn finished_workspace_still_resolves_by_hint() {
        // Issue #498: a finished session's workspace stays resolvable for
        // local operations (phase carried in the result) instead of being
        // silently absorbed by an unrelated open session.
        let mut reg = registry();
        add(&mut reg, "s-1", "/home/u/abc351");
        reg.transition(&SessionId::new("s-1"), SessionTransition::Finish)
            .expect("finish");
        add(&mut reg, "s-2", "/home/u/other");

        let resolved = reg
            .resolve(&TargetRequest {
                cwd: Some(PathBuf::from("/home/u/abc351/a")),
                ..req()
            })
            .expect("resolve");
        assert_eq!(resolved.session.as_str(), "s-1");
        assert_eq!(resolved.phase, SessionPhase::Finished);

        // Submission resolution stays strict: closed sessions are refused.
        let err = reg
            .resolve_for_submit(&SubmitRequest {
                cwd: Some(PathBuf::from("/home/u/abc351/a")),
                source: Some(PathBuf::from("/home/u/abc351/a/src/main.rs")),
                ..SubmitRequest::default()
            })
            .expect_err("closed session must not submit");
        assert!(matches!(
            err,
            SubmitResolutionError::Resolution(
                ResolutionError::SessionClosed(_) | ResolutionError::NoMatchingSession
            )
        ));
    }

    #[test]
    fn local_unit_resolves_without_any_session() {
        // Fully local path (L01/L02): a unit.json binding resolves with no
        // session record at all, and no official identity is fabricated.
        let tmp = tempfile::tempdir().expect("tmp");
        let unit_root = tmp.path().join("practice").join("x");
        std::fs::create_dir_all(unit_root.join("src")).expect("mkdir");
        let binding = ac_services::work_unit::WorkUnitBinding::new_local(
            "practice/x",
            ac_services::work_unit::UnitKind::Algorithm,
            Some(ac_services::work_unit::SourceBinding {
                path: PathBuf::from("practice/x/src/main.rs"),
                language: Some("rust".to_owned()),
                manifest: None,
                bin: None,
                case_root: None,
                config_dir: None,
                analysis_dir: None,
            }),
        );
        ac_services::work_unit::write_binding(&unit_root, &binding).expect("write");

        let reg = registry();
        let resolved = reg
            .resolve_unit(&TargetRequest {
                cwd: Some(unit_root.join("src")),
                ..req()
            })
            .expect("local unit resolves");
        assert_eq!(resolved.binding.unit_id, binding.unit_id);
        assert!(resolved.session.is_none());
        assert!(!resolved.is_official());
        assert!(resolved.problem_ref().is_none());
        assert_eq!(
            resolved.source,
            Some(PathBuf::from("practice/x/src/main.rs"))
        );

        // Session-based resolution must not guess an unrelated session for
        // a session-less unit (there is none here at all).
        assert!(matches!(
            reg.resolve(&TargetRequest {
                cwd: Some(unit_root.join("src")),
                ..req()
            }),
            Err(ResolutionError::NoMatchingSession)
        ));
    }

    #[test]
    fn legacy_workspace_synthesizes_official_unit_without_writing() {
        let tmp = tempfile::tempdir().expect("tmp");
        let ws = tmp.path().join("abc351");
        let unit_root = ws.join("a");
        std::fs::create_dir_all(unit_root.join("src")).expect("mkdir");
        std::fs::write(unit_root.join("src/main.rs"), "fn main() {}\n").expect("write");
        std::fs::create_dir_all(ws.join(".ac")).expect("mkdir");
        std::fs::write(
            ws.join(".ac/workspace.json"),
            r#"{"format_version":1,"contest":"abc351","problems":["a"],"tasks":{"abc351_a":"a"},"template":{"name":"rust-std","version":"1","sha256":"00"},"updated_at":0}"#,
        )
        .expect("write meta");

        let reg = registry();
        let resolved = reg
            .resolve_unit(&TargetRequest {
                cwd: Some(unit_root.clone()),
                ..req()
            })
            .expect("legacy workspace resolves");
        let problem = resolved.problem_ref().expect("official");
        assert_eq!(problem.contest(), "abc351");
        assert_eq!(problem.task(), "abc351_a");
        // Read-only resolution writes nothing.
        assert!(!unit_root.join(".ac/unit.json").exists());
    }

    #[test]
    fn resolved_target_without_binding_fields_still_deserializes() {
        // Non-regression: payloads produced before binding fields existed
        // (no unit_id/problem_ref/unit_root) must still decode.
        let old = r#"{"session":"s-1","kind":"algorithm","contest":"abc351","phase":"active","participation":"contest","subject":null}"#;
        let resolved: ResolvedTarget = serde_json::from_str(old).expect("old payload");
        assert_eq!(resolved.session.as_str(), "s-1");
        assert!(resolved.unit_id.is_none());
        assert!(resolved.problem_ref.is_none());
        assert!(resolved.unit_root.is_none());
    }

    #[test]
    fn resolved_target_without_binding_fields_keeps_legacy_json_shape() {
        let target = ResolvedTarget {
            session: SessionId::new("s-1"),
            kind: CompetitionKind::Algorithm,
            contest: Some("abc351".to_owned()),
            phase: SessionPhase::Active,
            participation: Participation::Contest,
            subject: None,
            unit_id: None,
            problem_ref: None,
            unit_root: None,
        };
        assert_eq!(
            serde_json::to_value(target).expect("serialize"),
            serde_json::json!({
                "session": "s-1",
                "kind": "algorithm",
                "contest": "abc351",
                "phase": "active",
                "participation": "contest",
                "subject": null,
            })
        );
    }

    #[test]
    fn unit_resolution_rejects_disagreeing_hints_and_explicit_session() {
        let tmp = tempfile::tempdir().expect("tmp");
        let left = tmp.path().join("left");
        let right = tmp.path().join("right");
        std::fs::create_dir_all(&left).expect("mkdir left");
        std::fs::create_dir_all(&right).expect("mkdir right");
        for (root, id) in [(&left, "left"), (&right, "right")] {
            ac_services::work_unit::write_binding(
                root,
                &WorkUnitBinding::new_local(id, UnitKind::Algorithm, None),
            )
            .expect("write binding");
        }
        let mut reg = registry();
        add(&mut reg, "s-1", &left);

        assert!(matches!(
            reg.resolve_unit(&TargetRequest {
                editing_file: Some(left.join("main.rs")),
                cwd: Some(right.clone()),
                ..req()
            }),
            Err(ResolutionError::AmbiguousWorkUnit)
        ));
        assert!(matches!(
            reg.resolve_unit(&TargetRequest {
                session: Some(SessionId::new("s-1")),
                cwd: Some(right),
                ..req()
            }),
            Err(ResolutionError::SessionWorkUnitMismatch)
        ));
    }

    #[test]
    fn list_units_hides_sessionless_official_duplicates() {
        // Issue #535: a copied/migrated workspace holding bindings for
        // the same official problem must not appear beside the session's
        // own units in project-wide discovery, while explicit path
        // resolution still reaches it.
        let tmp = tempfile::tempdir().expect("tmp");
        let ws = tmp.path().join("abc351");
        let mig = tmp.path().join("abc351-mig");
        for (root, rel) in [(&ws, "abc351/a"), (&mig, "abc351-mig/a")] {
            let unit = root.join("a");
            std::fs::create_dir_all(unit.join(".ac")).expect("mkdir");
            let binding = WorkUnitBinding::new_official(
                rel,
                UnitKind::Algorithm,
                ac_services::work_unit::OfficialAttachment::atcoder(
                    ProblemRef::new("abc351", "abc351_a").expect("ref"),
                ),
                None,
                None,
            );
            ac_services::work_unit::write_binding(&unit, &binding).expect("write");
        }
        let mut reg = registry();
        add(&mut reg, "s-1", &ws);

        let units = reg.list_units(tmp.path());
        assert_eq!(units.len(), 1, "shadowed copy must not be listed");
        assert_eq!(
            units[0].session.as_ref().map(SessionId::as_str),
            Some("s-1")
        );

        // Snapshot variant used by the save watcher agrees.
        let sessions = reg.iter().cloned().collect::<Vec<_>>();
        let watched = list_units_for_sessions(&sessions, tmp.path());
        assert_eq!(watched.len(), 1);
        assert_eq!(watched[0].unit_root, ws.join("a"));

        // Explicit path hints still resolve the shadowed copy.
        let explicit = reg
            .resolve_unit(&TargetRequest {
                cwd: Some(mig.join("a")),
                ..req()
            })
            .expect("explicit unit resolves");
        assert!(explicit.session.is_none());
        assert_eq!(explicit.problem_ref().expect("official").task(), "abc351_a");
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
