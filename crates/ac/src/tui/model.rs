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
    /// Algorithm workspace for one problem of one session.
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
            Self::Algorithm(route) => format!("algorithm:{}:{}", route.session, route.problem),
            Self::Heuristic(route) => format!(
                "heuristic:{}:{}",
                route.session,
                route.experiment.as_deref().unwrap_or("overview")
            ),
            Self::Status => "status".to_owned(),
        }
    }
}

/// Which primary tab of the Algorithm workspace is shown. `1`–`4` select
/// these in order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AlgorithmTab {
    /// Problem statement, samples and metadata.
    #[default]
    Statement,
    /// Local test runs and per-case results.
    Tests,
    /// Spec / Source / Max / IO analysis sub-surfaces.
    Analysis,
    /// Submission history and detail.
    Submissions,
}

impl AlgorithmTab {
    /// All tabs in display order.
    pub const ALL: [Self; 4] = [
        Self::Statement,
        Self::Tests,
        Self::Analysis,
        Self::Submissions,
    ];

    /// 1-based index used by the `1`–`4` keys.
    #[must_use]
    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|tab| *tab == self)
            .map_or(0, |i| i + 1)
    }

    /// Tab for a 1-based index, if in range.
    #[must_use]
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index.checked_sub(1)?).copied()
    }
}

/// Which analysis sub-surface is active inside [`AlgorithmTab::Analysis`].
/// `[` / `]` cycle these.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnalysisSub {
    /// `source.analyze` run, bounds table and bound detail.
    #[default]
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
    pub const ALL: [Self; 4] = [Self::Source, Self::Spec, Self::Max, Self::Io];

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

/// Algorithm workspace route state: which session/problem, which tab,
/// and the surface state of the active tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlgorithmRoute {
    pub session: SessionId,
    /// Task name as the daemon knows it (`"A"`, `"C"`, ...).
    pub problem: String,
    pub tab: AlgorithmTab,
    pub analysis: AnalysisSub,
    /// Sidebar (problem list) selection.
    pub problem_sel: usize,
    /// Selection/scroll/draft state of the active tab's content pane.
    pub surface: SurfaceState,
    /// Scroll offset of the statement/sample list.
    pub statement_scroll: usize,
}

/// Which primary tab of the Heuristic workspace is shown. `1`–`5`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HeuristicTab {
    /// Toolset / experiment overview.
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

impl HeuristicTab {
    /// All tabs in display order.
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
            .position(|tab| *tab == self)
            .map_or(0, |i| i + 1)
    }

    /// Tab for a 1-based index, if in range.
    #[must_use]
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index.checked_sub(1)?).copied()
    }
}

/// Heuristic workspace route state. `toolset` and `experiment` are
/// `None` until the user (or a resume) selects them; the Overview tab
/// renders the picker state in that case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeuristicRoute {
    pub session: SessionId,
    /// Selected toolset identifier (daemon-side name).
    pub toolset: Option<String>,
    /// Selected experiment identifier.
    pub experiment: Option<String>,
    /// Selected candidate within the experiment (Compare/Evaluation).
    pub candidate: Option<String>,
    pub tab: HeuristicTab,
    /// Toolset / experiment sidebar selection.
    pub sidebar_sel: usize,
    /// Selection/scroll/draft state of the active tab's content pane.
    pub surface: SurfaceState,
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

impl SurfaceState {
    /// Returns the draft text for `key`, or an empty string.
    #[must_use]
    pub fn draft(&self, key: &str) -> &str {
        self.drafts.get(key).map_or("", String::as_str)
    }

    /// Sets or clears (`None`/empty removes nothing — use [`Self::clear_draft`])
    /// the draft for `key`.
    pub fn set_draft(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.drafts.insert(key.into(), value.into());
    }

    /// Removes the draft for `key`.
    pub fn clear_draft(&mut self, key: &str) {
        self.drafts.remove(key);
    }

    /// True when any draft holds a non-empty value — used to decide
    /// whether leaving a form needs a discard confirmation.
    #[must_use]
    pub fn has_draft(&self) -> bool {
        self.drafts.values().any(|value| !value.is_empty())
    }
}

/// Which region currently owns keyboard input. Exactly one is active;
/// [`Focus::Overlay`] is only meaningful while an overlay is open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Focus {
    /// Workspace sidebar (problem list / toolsets+experiments).
    Sidebar,
    /// Primary tab strip.
    Tabs,
    /// Main content of the active tab.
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
    /// Masked credential import.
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
    /// Problems of the current session.
    Problems,
    /// Contests from discovery.
    Contests,
    /// Copy payload chooser (link / statement / samples).
    Copy,
    /// Heuristic toolsets.
    Toolsets,
    /// Heuristic experiments.
    Experiments,
    /// Seed sets (multi-select capable).
    Seeds,
    /// Candidates of an experiment.
    Candidates,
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
    /// Leave/cancel a running job where the daemon supports it.
    CancelJob,
}

/// Which entity a [`Overlay::Detail`] shows read-only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetailKind {
    /// Submission record and status history.
    Submission { id: String },
    /// Single test case input/expected/actual/stderr.
    TestCase { index: usize },
    /// Single analysis bound with full provenance.
    Bound { index: usize },
    /// Session summary (UUID and paths live here, not in lists).
    Session { id: SessionId },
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

    /// True while a fetch is in flight (Loading or Refreshing).
    #[must_use]
    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading | Self::Refreshing(_))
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
