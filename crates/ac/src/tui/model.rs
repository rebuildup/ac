//! Navigation and interaction model for the TUI v2 shell.
//!
//! [`Route`] is the single source of truth for "where the user is"; the
//! sidebar, tab strip, header and footer are all projections of it.
//! [`Focus`], [`Overlay`], [`LoadState`] and [`JobState`] are the mutually
//! exclusive presentation states from the screen contract; the reducer in
//! [`crate::tui::interaction`] is the only place they transition.
//!
//! Per-surface selection, scroll offsets, form drafts and the request
//! generation counter live here too so a route change never silently
//! drops user input.

use std::collections::BTreeMap;

use ac_session::session::SessionId;

/// Top-level destination. Only one route is active at a time; overlays
/// never replace the route, they layer on top of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// Landing screen: recent contests, discover entry, status entry.
    Home,
    /// Contest discovery: searchable list plus detail pane.
    Discover {
        /// Current search text; empty shows the unfiltered list.
        query: String,
        /// Index into the filtered list; detail follows selection.
        selection: usize,
        /// Scroll offset of the detail pane.
        detail_scroll: usize,
    },
    /// Algorithm workspace for one problem of one session or work unit.
    Algorithm(Box<AlgorithmRoute>),
    /// Heuristic workspace for one toolset/experiment of one session.
    Heuristic(Box<HeuristicRoute>),
    /// Connection, account and environment status.
    Status,
}

impl Route {
    /// Stable key used in request tags so a stale response can be matched
    /// to the context that issued it.
    #[must_use]
    pub fn target_key(&self) -> String {
        match self {
            Self::Home => "home".to_owned(),
            Self::Discover { .. } => "discover".to_owned(),
            Self::Algorithm(route) => {
                format!("algorithm:{}:{}", route.owner.key(), route.problem)
            }
            Self::Heuristic(route) => format!(
                "heuristic:{}:{}",
                route.session,
                route.experiment.as_deref().unwrap_or("overview")
            ),
            Self::Status => "status".to_owned(),
        }
    }
}

/// Which observation section of the Algorithm workspace has keyboard
/// focus. Every section stays visible on the single vertical surface
/// (#504); `1`–`4` move focus in display order — they never hide the
/// other sections.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AlgSection {
    /// Work-unit identity, limits, statement overview and freshness.
    #[default]
    Target,
    /// Spec / Source / Max / IO analysis sub-surfaces.
    Analysis,
    /// Local test runs, interactive sessions and per-case results.
    Test,
    /// Submission history and detail.
    Submit,
}

impl AlgSection {
    /// All sections in display order (top to bottom).
    pub const ALL: [Self; 4] = [Self::Target, Self::Analysis, Self::Test, Self::Submit];

    /// 1-based index used by the `1`–`4` keys.
    #[must_use]
    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|section| *section == self)
            .map_or(0, |i| i + 1)
    }

    /// Section header label on the observation surface.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Target => "Target",
            Self::Analysis => "Analysis",
            Self::Test => "Test",
            Self::Submit => "Submissions",
        }
    }
}

/// Which analysis tool is active inside [`AlgSection::Analysis`].
/// `[` / `]` cycle these; the choice is per-section state, not a route
/// tab. [`Self::Overview`] is the default read surface: a scrollable
/// digest that shows spec constraints, input shape, symbol types and
/// analysis conclusions together instead of behind exclusive tabs
/// (#532); the four tools demote to detail views.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnalysisSub {
    /// Combined digest: pipeline state + spec constraints/schema/
    /// symbols/limits + analysis conclusions in one scrollable view.
    #[default]
    Overview,
    /// `source.analyze` run, bounds table and bound detail.
    Source,
    /// Parsed problem spec symbols/constraints.
    Spec,
    /// Cost-expression solver.
    Max,
    /// Testcase generator preview/write.
    Io,
}

impl AnalysisSub {
    /// All sub-surfaces in display order.
    pub const ALL: [Self; 5] = [
        Self::Overview,
        Self::Source,
        Self::Spec,
        Self::Max,
        Self::Io,
    ];

    /// Short view label shown in the section bar (`Analysis · spec`).
    /// Names follow the screen contract's tab vocabulary (Source / Spec
    /// / Max / IO) so the bar never leaks internal enum spellings.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Source => "source",
            Self::Spec => "spec",
            Self::Max => "max",
            Self::Io => "io",
        }
    }

    /// Next sub-surface, wrapping.
    #[must_use]
    pub fn next(self) -> Self {
        let pos = Self::ALL.iter().position(|sub| *sub == self).unwrap_or(0);
        Self::ALL[(pos + 1) % Self::ALL.len()]
    }

    /// Previous sub-surface, wrapping.
    #[must_use]
    pub fn prev(self) -> Self {
        let pos = Self::ALL.iter().position(|sub| *sub == self).unwrap_or(0);
        Self::ALL[(pos + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// Owner of an Algorithm workspace route (#504): either an official
/// session or a sessionless work unit. Unit routes key every cache and
/// `state.targets` entry by the stable unit id — a fabricated session
/// id is never minted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AlgorithmOwner {
    /// Session-bound problem workspace.
    Session(SessionId),
    /// Sessionless work unit; the `ResolvedUnitTarget` JSON lives in
    /// `state.targets` under this same key.
    Unit {
        /// Stable work-unit binding id (`unit-…`).
        unit_id: String,
    },
}

impl AlgorithmOwner {
    /// Stable key shared by `state.targets` and fetch-cache scopes.
    #[must_use]
    pub fn key(&self) -> &str {
        match self {
            Self::Session(session) => session.as_str(),
            Self::Unit { unit_id } => unit_id,
        }
    }

    /// Session id for session-scoped RPCs (`session.get`, session
    /// submit resolution); `None` for sessionless units, which resolve
    /// their submit target through the work-unit binding instead
    /// (#535).
    #[must_use]
    pub fn session_id(&self) -> Option<&SessionId> {
        match self {
            Self::Session(session) => Some(session),
            Self::Unit { .. } => None,
        }
    }
}

/// Algorithm workspace route state: which session/problem, which
/// section owns keyboard focus, and the surface state of that section.
/// All sections render simultaneously on the vertical observation
/// surface (#504) — `section` selects focus/expansion, never visibility.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlgorithmRoute {
    /// Session or sessionless work unit this workspace observes.
    pub owner: AlgorithmOwner,
    /// Task name as the daemon knows it (`"A"`, `"C"`, ...).
    pub problem: String,
    pub section: AlgSection,
    pub analysis: AnalysisSub,
    /// Sidebar (problem list) selection.
    pub problem_sel: usize,
    /// Selection/scroll/draft state of the focused section's content
    /// pane. `route.surface` always mirrors the section named by the
    /// current `section` + `analysis`; switching sections swaps in the
    /// stored state from [`Self::surfaces`] instead of resetting
    /// position.
    pub surface: SurfaceState,
    /// Per-section surface states keyed by section id (see
    /// `alg_section_key` in `interaction`). Switching back to a visited
    /// section restores its selection, scroll and drafts.
    pub surfaces: BTreeMap<String, SurfaceState>,
}

/// Which observation section of the Heuristic workspace has keyboard
/// focus. `1`–`5` move focus in display order — all sections stay
/// visible on the vertical surface (#504). Overview doubles as the
/// target/context section (session, toolset, experiment, latest eval).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HeurSection {
    /// Toolset / experiment overview and evaluation status.
    #[default]
    Overview,
    /// Seed set list and define form entry.
    Seeds,
    /// Evaluation progress and candidate scores.
    Evaluation,
    /// Cross-candidate comparison and promote.
    Compare,
    /// Heuristic submission history.
    Submissions,
}

impl HeurSection {
    /// All sections in display order.
    pub const ALL: [Self; 5] = [
        Self::Overview,
        Self::Seeds,
        Self::Evaluation,
        Self::Compare,
        Self::Submissions,
    ];

    /// 1-based index used by the `1`–`5` keys.
    #[must_use]
    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|section| *section == self)
            .map_or(0, |i| i + 1)
    }

    /// Section header label on the observation surface.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Seeds => "Seeds",
            Self::Evaluation => "Evaluation",
            Self::Compare => "Compare",
            Self::Submissions => "Submissions",
        }
    }
}

/// Heuristic workspace route state. `toolset` and `experiment` are
/// `None` until the user (or a resume) selects them; the Overview
/// section renders the picker state in that case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeuristicRoute {
    pub session: SessionId,
    /// Selected toolset identifier (daemon-side name).
    pub toolset: Option<String>,
    /// Selected experiment identifier.
    pub experiment: Option<String>,
    /// Selected candidate within the experiment (Compare/Evaluation).
    pub candidate: Option<String>,
    pub section: HeurSection,
    /// Toolset / experiment sidebar selection.
    pub sidebar_sel: usize,
    /// Selection/scroll/draft state of the focused section's content
    /// pane; `route.surface` mirrors [`Self::section`] via
    /// [`Self::surfaces`], same contract as [`AlgorithmRoute`].
    pub surface: SurfaceState,
    /// Per-section surface states keyed by section id (see
    /// `heur_section_key` in `interaction`).
    pub surfaces: BTreeMap<String, SurfaceState>,
}

/// Per-surface ephemeral state: list selection, scroll offsets, search
/// query and in-progress form drafts. Route changes keep this state so
/// returning to a surface restores position.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SurfaceState {
    /// Selected row index within the active list.
    pub selection: usize,
    /// Scroll offset of the primary content pane, in rows.
    pub scroll: usize,
    /// Scroll offset of a secondary/detail pane, in rows.
    pub detail_scroll: usize,
    /// In-progress text input for the surface (filter, expression...).
    pub query: String,
    /// Named draft fields for forms and wizards. Keys are stable field
    /// identifiers defined by the owning surface; values are raw text.
    pub drafts: BTreeMap<String, String>,
}

/// Which region currently owns keyboard input. Exactly one is active;
/// [`Focus::Overlay`] is only meaningful while an overlay is open.
/// Workspace sections are not a [`Focus`] variant: the focused section
/// is carried by the route (`section` field) while [`Focus::Content`]
/// marks "a section owns input" (#504).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Focus {
    /// Workspace sidebar (problem list / toolsets+experiments).
    Sidebar,
    /// Main content of the focused section.
    #[default]
    Content,
    /// Secondary detail pane (list+detail layouts).
    Detail,
    /// The open overlay's own focus scope.
    Overlay,
}

/// Modal/popup layer over the current route. At most one is open;
/// opening replaces `None`, closing restores the previous [`Focus`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Overlay {
    /// No overlay.
    #[default]
    None,
    /// Ctrl+P command palette with the current query.
    Palette { query: String },
    /// Contextual picker (sessions, problems, copy target, ...).
    Picker(PickerKind),
    /// Multi-field form wizard.
    Form(FormKind),
    /// Destructive/committing action confirmation.
    Confirm(ConfirmKind),
    /// Credential sign-in: browser-mediated login via the local bridge
    /// (ADR-0018). Cookie paste is not offered (ADR-0019, issue #485).
    Auth,
    /// `?` help overlay with optional search query.
    Help { query: String },
    /// Read-only detail overlay (submission, test case, bound, session).
    Detail(DetailKind),
}

/// Which list a [`Overlay::Picker`] chooses from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerKind {
    /// All known sessions (Home "all sessions").
    Sessions,
    /// Copy payload chooser (link / statement / samples).
    Copy,
    /// Context switcher shown by Ctrl+B on narrow layouts.
    Sidebar,
}

/// Which form a [`Overlay::Form`] collects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FormKind {
    /// Contest join wizard (participation/division/workspace).
    Join,
    /// Single-field contest URL / ID lookup from Home or Discover.
    Lookup,
    /// Single-field problem reference (`abc486 c`, `abc486_c`, task URL)
    /// that prepares one problem workspace without the join wizard.
    GetProblem,
    /// Heuristic toolset preparation.
    Toolset,
    /// Seed set definition.
    Seed,
    /// Experiment definition.
    Experiment,
}

/// Which action a [`Overlay::Confirm`] gates. Every variant names the
/// payload the confirmation must display so the user confirms the exact
/// target, not a generic "are you sure".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfirmKind {
    /// Join a contest with the reviewed settings.
    Join,
    /// Promote a heuristic candidate to baseline.
    Promote {
        experiment: String,
        candidate: String,
    },
    /// Send an algorithm submission (preview already shown).
    SubmitAlgorithm { problem: String },
    /// Send a heuristic submission.
    SubmitHeuristic {
        experiment: String,
        candidate: String,
    },
    /// Overwrite an existing generated I/O file.
    IoWrite { path: String },
    /// Discard in-progress form drafts.
    DiscardDraft,
}

/// Which entity a [`Overlay::Detail`] shows read-only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetailKind {
    /// Submission record and status history.
    Submission { id: String },
    /// Selected case in the current problem's test run.
    TestCase { index: usize },
}

/// Async load state shared by every fetch-backed surface. `Refreshing`
/// keeps the last good value visible; `Failed` may keep it as stale.
#[derive(Clone, Debug, PartialEq)]
pub enum LoadState<T> {
    /// Nothing fetched yet and nothing known.
    Empty,
    /// First fetch in flight; render a loading note, never fake rows.
    Loading,
    /// Data is current.
    Ready(T),
    /// Re-fetch in flight; `T` stays visible and marked stale-refreshing.
    Refreshing(T),
    /// Last fetch failed. `last` preserves the previous value as stale.
    Failed {
        /// Previous good value, if any.
        last: Option<Box<T>>,
        /// Short human-readable cause for the status line.
        reason: String,
    },
}

impl<T> LoadState<T> {
    /// The currently displayable value, if any (Ready/Refreshing/Failed-with-last).
    #[must_use]
    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Ready(value) | Self::Refreshing(value) => Some(value),
            Self::Failed { last, .. } => last.as_deref(),
            Self::Empty | Self::Loading => None,
        }
    }
}

/// Which daemon job a [`JobState`] entry tracks. Jobs are keyed by kind
/// so e.g. a running analysis never masks an idle test slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum JobKind {
    /// `algorithm.test` run.
    Test,
    /// `source.analyze` run.
    SourceAnalysis,
    /// Heuristic evaluation / holdout run.
    Evaluation,
    /// Algorithm submission send+track.
    SubmitAlgorithm,
    /// Heuristic submission send+track.
    SubmitHeuristic,
    /// `spec.build` / reload.
    SpecBuild,
    /// `max.solve`.
    MaxSolve,
    /// `io.generate` preview/write.
    IoGenerate,
    /// `problem.samples` fetch.
    Samples,
    /// `contest.join` wizard submit.
    Join,
}

/// Job lifecycle mirrored from daemon status — the UI never invents a
/// success of its own; `Terminal` means the daemon reported a terminal
/// state (which may itself be success, failure or cancellation — the
/// payload distinguishes them).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum JobState {
    /// No job.
    #[default]
    Idle,
    /// Request submitted, awaiting daemon acceptance.
    Submitting,
    /// Accepted and running. Progress is shown only when the daemon
    /// reports real numbers.
    Running {
        /// Completed units, when known.
        completed: Option<usize>,
        /// Total units, when known.
        total: Option<usize>,
    },
    /// Cancel requested; waiting for the daemon's terminal state.
    Cancelling,
    /// Daemon reported a terminal state.
    Terminal,
    /// The job failed; carries the daemon's reason.
    Failed { reason: String },
}

impl JobState {
    /// True while the job occupies the worker and duplicate starts
    /// must be suppressed.
    #[must_use]
    pub fn in_flight(&self) -> bool {
        matches!(
            self,
            Self::Submitting | Self::Running { .. } | Self::Cancelling
        )
    }
}

/// One manual `ac algorithm interactive run` session observed through
/// the daemon event log (#504). The session itself runs on the
/// initiating TTY; this is the read-only projection other observing
/// clients render — lifecycle state plus a bounded send/recv tail.
/// Never a correctness claim: interactive verdicts stay `manual_*`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InteractiveSession {
    /// Client-generated session id carried by every event.
    pub id: String,
    /// Problem directory label the session targets.
    pub problem: String,
    /// Official task screen name, when the builder resolved it.
    pub task: String,
    /// Lifecycle: `running`, `eof`, `finished`, `failed`.
    pub state: String,
    /// Terminal verdict/end reason once `finished`/`failed` lands.
    pub verdict: Option<String>,
    /// Solver turns recorded by the session, when reported.
    pub turns: Option<usize>,
    /// Bounded tail of direction-tagged transcript lines
    /// (`you → solver: …`, `solver → you: …`), oldest first.
    pub tail: Vec<String>,
}

impl InteractiveSession {
    /// Maximum transcript lines retained per session.
    pub const TAIL_CAP: usize = 40;
}

/// Identifies one in-flight daemon request. Responses are matched on
/// `(target, action, generation)` — a response whose generation is older
/// than the current one may update caches but must not rewrite the view.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RequestTag {
    /// [`Route::target_key`] of the issuing route (or a global scope).
    pub target: String,
    /// Action that issued the request (registry id).
    pub action: &'static str,
    /// Generation at issue time.
    pub generation: u64,
    /// In-flight dedup key (`method` + serialized params). Empty for
    /// tags built outside [`crate::tui::interaction::issue_fetch`].
    pub dedup: String,
}

impl RequestTag {
    /// Builds a tag for `action` issued from `target` at `generation`.
    #[must_use]
    pub fn new(target: impl Into<String>, action: &'static str, generation: u64) -> Self {
        Self {
            target: target.into(),
            action,
            generation,
            dedup: String::new(),
        }
    }

    /// True when this tag belongs to the current generation — only
    /// current-generation responses may drive the visible view.
    #[must_use]
    pub fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }
}
