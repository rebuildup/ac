//! `ac tui`: the keyboard-driven contest client (Issue #102, C-12,
//! AC-04, ADR-0007 D-5).
//!
//! The TUI is a *client* in the architecture sense: every screen reads
//! and writes daemon state exclusively through `ac-ipc` methods — the
//! same contract the CLI uses. There is no TUI-specific domain state;
//! what lives here is view state (selection, scroll, screen stack) and
//! cached read models.
//!
//! Blocking `Client::call`s run on worker threads; the event loop only
//! ever sees completed results, so a slow `algorithm.test` or a
//! network fetch never freezes the UI. Progress that the daemon does
//! not push as events (`heuristic.eval.status`, `submit.status`) is
//! polled on a tick, matching the CLI's `--watch` semantics.

// T03–T06 wire the remaining surfaces; scaffold items intentionally
// precede their consumers.
#[allow(dead_code)]
mod action;
#[allow(dead_code)]
mod interaction;
mod legacy_view;
#[allow(dead_code)]
mod model;
mod ui;
mod v2;
#[allow(dead_code)]
mod view;

use std::collections::HashMap;
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use ac_ipc::Client;
use ac_session::resolve::{ResolvedTarget, SubmitRequest, SubmitTarget, TargetRequest};
use ac_session::rules::Division;
use ac_session::session::{Participation, SessionId};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use serde::Serialize;
use serde_json::{Value, json};

use crate::bound_display::{BoundClassFilter, BoundSort};
use crate::client::{self, CommandError, RunResult};
use crate::proto;

/// Event-loop tick: also the base unit for status polling.
const TICK: Duration = Duration::from_millis(100);
/// Poll cadence while daemon calls are in flight. `event::poll` only
/// wakes on terminal input, so without a short poll an idle loop would
/// hold freshly arrived IPC results for up to `TICK` — the dominant
/// term in populated-first-frame latency. 16ms matches the 60fps input
/// budget and is cheap enough to run only while calls are pending.
const RESULT_TICK: Duration = Duration::from_millis(16);
/// Poll interval for `submit.status` / `heuristic.eval.status`.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How long an action message stays in the footer.
const MESSAGE_TTL: Duration = Duration::from_secs(4);
/// Default budget for a daemon call before the TUI stops waiting and
/// surfaces a timeout (#277). The daemon may still finish the work —
/// its late result is then dropped — so the budget only bounds how
/// long a screen can sit on `loading…`. Calls that are long by design
/// opt out via [`Call::timeout`].
const CALL_TIMEOUT: Duration = Duration::from_secs(120);

/// `ac tui` entry point. Connects (spawning the daemon on demand like
/// every other command), then takes over the terminal until `q`.
///
/// # Errors
///
/// Returns the connect/terminal failure as a [`CommandError`]; the TUI
/// itself reports per-screen IPC errors inline instead of aborting.
pub fn run() -> RunResult {
    // TUI v2 migration gate: `AC_TUI_V2=1` selects the new shell while
    // surfaces land ticket by ticket; removed at T06.
    if std::env::var_os("AC_TUI_V2").is_some() {
        return v2::run();
    }
    if !io::stdout().is_terminal() {
        return Err(CommandError::failure(
            "ac tui requires an interactive terminal",
        ));
    }
    let client = client::connect()?;
    enable_raw_mode()
        .map_err(|err| CommandError::failure(format!("cannot enable raw mode: {err}")))?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)
        .map_err(|err| CommandError::failure(format!("cannot enter alternate screen: {err}")))?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)
        .map_err(|err| CommandError::failure(format!("cannot init terminal: {err}")))?;
    let result = App::new(client).run(&mut terminal);
    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
    result
}

/// Async-load state shared by list screens.
#[derive(Debug)]
enum Load {
    Loading,
    Ready,
    Failed(String),
}

/// `algorithm.test` lifecycle on the Test screen.
#[derive(Debug)]
enum TestPhase {
    Running,
    Done(Value),
    Failed(String),
}

/// Submission flow stages; `Preview` keeps the exact params `send`
/// will reuse so preview and send can never diverge (AC-04).
#[derive(Debug)]
enum SubmitStage {
    /// `session.get` → source path → `session.resolve_submit` chain.
    Resolving,
    /// `submit.preview` in flight.
    Previewing,
    Failed(String),
    /// Preview rendered; `params` is replayed verbatim on send.
    Preview {
        params: Value,
        lines: Vec<String>,
    },
    Sending,
    /// Send outcome plus the latest polled `submit.status` document.
    Outcome {
        outcome: Value,
        status: Option<Value>,
    },
}

/// `max.solve` lifecycle on the `MaxSolve` screen.
#[derive(Debug)]
enum MaxPhase {
    /// Cost expression is being typed; printable keys edit the buffer.
    Editing,
    Solving,
    /// `max.solve` report rendered; scrollable.
    Done(Value),
    Failed(String),
}

/// `io.generate` lifecycle on the `IoGenerate` screen.
#[derive(Debug)]
enum IoPhase {
    /// A preview (or write) call is in flight.
    Previewing,
    /// Last `io.generate` report rendered; scrollable.
    Ready(Value),
    Failed(String),
}

/// `source.analyze` run lifecycle on the `SourceAnalysis` screen
/// (#201, RA2-4). The run executes daemon-side; the screen only
/// submits, polls `source.analyze.status`, and renders the terminal
/// report — never re-derives analysis state itself.
#[derive(Debug)]
enum SourcePhase {
    /// Nothing submitted yet; `s` starts a run.
    Idle,
    /// `source.analyze` submit call in flight.
    Submitting,
    /// Run id known; `status` is the latest `source.analyze.status`
    /// document (the submit reply seeds it). `cancel_requested` blocks
    /// a second `x` while the daemon settles the run.
    Running {
        run: String,
        status: Option<Value>,
        cancel_requested: bool,
    },
    /// Terminal phase reached; `status` is the terminal
    /// `source.analyze.status` document with `report` attached (small
    /// reports arrive inline; large ones are reassembled by
    /// [`Call::SourceAnalyzeReport`], #265).
    Terminal { status: Value },
    /// Terminal status received but the report was too large to inline;
    /// `source.analyze.report` pages are being fetched before the
    /// report view can render. Duplicate fetches are suppressed by the
    /// pending-call table while one is in flight.
    FetchingReport { status: Value },
    /// Submit or IPC-level failure before a run existed (run-level
    /// `failed`/`cancelled` outcomes land in [`SourcePhase::Terminal`]).
    Failed(String),
}

/// Bounds-browser state of a finished `source.analyze` report (#242,
/// ADR-0012 D-3): summary → detail navigation over `report.bounds` —
/// a cost-class filter, an ordering, a detail/context pane toggle, and
/// the detail pane's scroll offset. Pure view state; the report itself
/// stays in [`SourcePhase::Terminal`].
#[derive(Debug, Default)]
struct BoundsView {
    /// Selected row of the filtered/sorted bounds table.
    sel: usize,
    /// Cost-class filter (`f` cycles all → time → space → other).
    filter: BoundClassFilter,
    /// Table ordering (`o` toggles report order ↔ by cost kind).
    sort: BoundSort,
    /// Detail pane shows the run context (provenance/binding/io) instead
    /// of the selected bound's detail.
    context: bool,
    /// Scroll offset of the detail/context pane.
    scroll: u16,
}

/// Reader styles `io.generate` accepts, in picker order.
const IO_STYLES: [&str; 4] = ["token", "scanner", "line", "proconio"];

fn io_style_name(sel: usize) -> &'static str {
    IO_STYLES[sel.min(IO_STYLES.len() - 1)]
}

/// Workspace choice inside the contest join setup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkspacePick {
    /// Let `ac` generate a fresh workspace under the data dir.
    Generate,
    /// Adopt an existing directory (e.g. a cargo-compete tree); the
    /// daemon never overwrites user files.
    Adopt,
}

/// Participation modes offered by the join setup, in cycle order.
const JOIN_PARTICIPATIONS: [Participation; 3] = [
    Participation::Practice,
    Participation::Virtual,
    Participation::Contest,
];

/// User choices collected on the Contest screen before `contest.join`
/// is issued (ADR-0012 D-1: no reliance on daemon-side defaults).
#[derive(Clone, Debug)]
struct JoinDraft {
    participation: Participation,
    /// `None` = let the daemon resolve (auto for single-division or
    /// undivided contests).
    division: Option<Division>,
    workspace: WorkspacePick,
    /// Whether the adopt-path buffer has keyboard focus.
    editing_path: bool,
    /// Raw adopt path text while `workspace == Adopt`.
    path: String,
    /// Local validation error shown in the setup panel.
    error: Option<String>,
}

impl Default for JoinDraft {
    fn default() -> Self {
        Self {
            participation: Participation::Practice,
            division: None,
            workspace: WorkspacePick::Generate,
            editing_path: false,
            path: String::new(),
            error: None,
        }
    }
}

/// Join flow stages on the Contest screen.
#[derive(Debug)]
enum JoinFlow {
    /// Join not started; `j` opens the setup panel.
    Idle,
    /// Choosing participation/division/workspace.
    Setup(JoinDraft),
    /// Frozen choices awaiting `y`/`n`.
    Confirm(JoinDraft),
    /// `contest.join` call in flight.
    Joining,
    /// Terminal display: result lines plus the joined session id when
    /// the join succeeded (used for the problems-screen shortcut).
    Done {
        lines: Vec<String>,
        session: Option<SessionId>,
        /// The failed `contest.join` call when the daemon demanded
        /// sign-in (#252): `i` opens the in-TUI credential import and
        /// a successful import retries this call. `None` otherwise.
        retry: Option<Call>,
    },
}

/// Lifecycle shared by the heuristic definition forms (toolset
/// prepare, seed define, experiment define): `Editing` collects
/// input, `Working` awaits the daemon call, `Done`/`Failed` are
/// terminal displays.
#[derive(Debug)]
enum FormPhase {
    Editing,
    Working,
    Done(Vec<String>),
    Failed(String),
}

/// Sign-in phase of the in-TUI auth screen. Browser sign-in is the
/// normal path (U07); manual cookie paste remains only as the advanced
/// compatibility fallback.
#[derive(Debug)]
enum AuthImportPhase {
    /// Explains the browser flow; Enter launches it.
    BrowserPrompt,
    /// The browser flow is waiting for the user to finish official sign-in.
    BrowserWaiting,
    /// Typing the `REVEL_SESSION` value into `input` (advanced fallback).
    Editing,
    /// `auth.import` verification/storage call in flight.
    Working,
    /// Terminal display: result lines; `ok` marks a stored credential,
    /// which makes `Enter` run the optional `retry` call.
    Done { lines: Vec<String>, ok: bool },
}

/// Choices on the toolset-prepare form (#240). Direction/kind and the
/// protocol default to the common AHC case — maximize, absolute
/// score, auto-detected protocol; the problem label is required input
/// and validated daemon-side.
#[derive(Clone, Debug, Default)]
struct ToolsetDraft {
    /// Problem label within the contest (`a`, `b`, …).
    problem: String,
    /// `true` while printable keys edit `problem`.
    editing_problem: bool,
    /// Index into [`SCORE_DIRECTIONS`].
    score_direction: usize,
    /// Index into [`SCORE_KINDS`].
    score_kind: usize,
    /// Index into [`PROTOCOL_PICKS`] (`0` = auto-detect).
    protocol: usize,
    /// Local validation error shown on the form.
    error: Option<String>,
}

/// Score-direction picker order (`d` cycles).
const SCORE_DIRECTIONS: [ac_heuristic::toolset::ScoreDirection; 2] = [
    ac_heuristic::toolset::ScoreDirection::Maximize,
    ac_heuristic::toolset::ScoreDirection::Minimize,
];

/// Score-kind picker order (`k` cycles).
const SCORE_KINDS: [ac_heuristic::toolset::ScoreKind; 2] = [
    ac_heuristic::toolset::ScoreKind::Absolute,
    ac_heuristic::toolset::ScoreKind::RelativeReference,
];

/// Protocol picker order (`p` cycles); `None` lets the daemon detect
/// the protocol from the archive (a `tester` binary implies
/// interactive).
const PROTOCOL_PICKS: [Option<ac_heuristic::toolset::ToolProtocol>; 3] = [
    None,
    Some(ac_heuristic::toolset::ToolProtocol::Batch),
    Some(ac_heuristic::toolset::ToolProtocol::Interactive),
];

/// Seed-kind picker order on the seed-define form (`k` cycles).
const SEED_KINDS: [proto::SeedKindName; 2] =
    [proto::SeedKindName::Train, proto::SeedKindName::Eval];

/// Seed-spec picker order on the seed-define form (`Tab` cycles). The
/// single `input` buffer is parsed according to the selected spec.
const SEED_SPECS: [&str; 3] = ["range", "values", "file"];

/// Solver-build picker order on the experiment-define form (`b`
/// cycles): `None` runs the pinned source directly (script solvers),
/// the rest compile it with the named [`SolverBuildMode`].
const EXPERIMENT_BUILDS: [Option<ac_heuristic::experiment::build::SolverBuildMode>; 4] = [
    None,
    Some(ac_heuristic::experiment::build::SolverBuildMode::Auto),
    Some(ac_heuristic::experiment::build::SolverBuildMode::Rustc),
    Some(ac_heuristic::experiment::build::SolverBuildMode::Cargo),
];

/// Which text field has keyboard focus on the experiment-define form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DefineField {
    /// Experiment id buffer.
    Id,
    /// `id=path` candidate list buffer.
    Candidates,
}

/// Language picker for `heuristic.submit` (`l` cycles); the daemon
/// resolves the query on the live submit form like the CLI's
/// `--language` (default `rust`).
const SUBMIT_LANGUAGES: [&str; 3] = ["rust", "c++", "python"];

/// `heuristic.submit` stages (#240): resolve → preview (selection +
/// manifest pins) → confirm → send → `submit.status` tracking. The
/// send is a real POST — the confirm step is the human boundary, same
/// contract as the algorithm submit flow.
#[derive(Debug)]
enum HeuristicSubmitStage {
    /// `session.resolve` in flight.
    Resolving,
    /// Target resolved; `heuristic.selection` + `heuristic.manifest`
    /// fetches are in flight. Either may arrive first; the preview is
    /// built once both settled. Fetch problems degrade to warning
    /// lines in `notes`, not a dead end — the daemon re-validates
    /// pins at send time.
    Previewing {
        target: ResolvedTarget,
        selection: Option<Value>,
        manifest: Option<Value>,
        notes: Vec<String>,
        selection_done: bool,
        manifest_done: bool,
    },
    /// Preview or resolve failure.
    Failed(String),
    /// Confirm screen; `y` issues `heuristic.submit` with these exact
    /// params.
    Preview {
        target: ResolvedTarget,
        experiment: String,
        candidate: Option<String>,
        language: String,
        lines: Vec<String>,
    },
    /// `heuristic.submit` call in flight.
    Sending,
    /// Send outcome plus the latest polled `submit.status` document.
    Outcome {
        outcome: Value,
        status: Option<Value>,
    },
}

/// One async piece of the heuristic submit preview: the promoted
/// selection or the reproducibility manifest.
enum PreviewPart {
    Selection(Result<Value, String>),
    Manifest(Result<Value, String>),
}

/// One screen in the navigation stack. Only the top of `back` +
/// `screen` is live; deeper entries keep their state for return.
#[derive(Debug)]
enum Screen {
    /// Root launcher: next action + recovery guidance, not the
    /// internal session table (ADR-0012 D-1).
    Home { sel: usize, state: Load },
    /// Internal session table — the resume path, reached from Home.
    Sessions {
        items: Value,
        sel: usize,
        state: Load,
    },
    /// Official contest browser (`contest.list`) with a search filter.
    Contests {
        items: Value,
        sel: usize,
        state: Load,
        /// Case-insensitive substring filter over slug and name.
        filter: String,
        /// `true` while printable keys edit `filter`.
        filtering: bool,
    },
    /// Slug/URL entry that opens a [`Screen::Contest`].
    ContestLookup {
        input: String,
        error: Option<String>,
    },
    /// One contest's detail + join flow.
    Contest {
        slug: String,
        detail: Option<Value>,
        join: JoinFlow,
    },
    /// Problems of one session (`problem.list`).
    Problems {
        session: SessionId,
        target: Option<ResolvedTarget>,
        items: Value,
        sel: usize,
        state: Load,
    },
    /// Scrollable statement (`problem.get`).
    Statement {
        session: SessionId,
        target: ResolvedTarget,
        problem: String,
        dir: String,
        lines: Vec<legacy_view::StmtLine>,
        scroll: u16,
    },
    /// Clipboard payload picker (`problem.copy`): link, statement, or
    /// sample pairs for one problem (#239).
    Copy {
        target: ResolvedTarget,
        /// Problem identifier (task screen name) the payload is for.
        problem: String,
        sel: usize,
    },
    /// `spec.get`/`spec.build` view: symbols, constraints, unparsed.
    Analysis {
        target: ResolvedTarget,
        /// Workspace directory label the analysis params resolve.
        problem: String,
        /// Last `spec.get` report; `None` until the first reply.
        spec: Option<Value>,
        error: Option<String>,
        /// A `spec.build` fetch is in flight.
        building: bool,
        scroll: u16,
    },
    /// Cost-expression input → `max.solve` → `BoundResult` (#158).
    MaxSolve {
        target: ResolvedTarget,
        problem: String,
        /// Editable cost expression (`ac-max` DSL).
        cost: String,
        phase: MaxPhase,
        scroll: u16,
    },
    /// `io.generate` style picker + skeleton preview + write (#158).
    IoGenerate {
        target: ResolvedTarget,
        problem: String,
        /// Index into [`IO_STYLES`].
        style_sel: usize,
        phase: IoPhase,
        scroll: u16,
    },
    /// `source.analyze` run + report (#201, RA2-4): submit on `s`,
    /// poll status, cancel with `x`, render the terminal report.
    /// `bounds` is the finished-report bounds browser (#242).
    SourceAnalysis {
        target: ResolvedTarget,
        /// Workspace directory label the analysis params resolve.
        problem: String,
        phase: SourcePhase,
        scroll: u16,
        bounds: BoundsView,
    },
    /// `algorithm.test` run + report.
    Test {
        target: ResolvedTarget,
        problem: Option<String>,
        phase: TestPhase,
        case_sel: usize,
    },
    /// Submit preview → confirm → send → status polling.
    Submit {
        session: SessionId,
        /// Task screen name (e.g. `abc351_a`) for the submit form.
        task: String,
        /// Workspace directory label the source lives under.
        dir: String,
        stage: SubmitStage,
    },
    /// `submit.list` for one session.
    Submissions {
        target: ResolvedTarget,
        items: Value,
        sel: usize,
        state: Load,
    },
    /// One submission's `submit.status`, polled while open.
    Submission {
        id: String,
        data: Option<Value>,
        error: Option<String>,
    },
    /// `heuristic.experiments` list; `session` scopes the list to one
    /// heuristic session when set (#240).
    Experiments {
        session: Option<String>,
        items: Value,
        sel: usize,
        state: Load,
    },
    /// One experiment: record + eval progress + compare/promote.
    /// `session` scopes the owning heuristic session when the screen
    /// was reached through the AHC flow (#240); `None` for the
    /// algorithm-side global list.
    Experiment {
        id: String,
        session: Option<String>,
        record: Option<Value>,
        eval_status: Option<Value>,
        compare: Option<Value>,
        notice: Option<String>,
        cand_sel: usize,
    },
    /// AHC launcher (#240, ADR-0012 D-1): heuristic-kind sessions and
    /// contest discovery, independent of the algorithm Home actions.
    HeuristicHome { sel: usize, state: Load },
    /// Heuristic-kind sessions only — the AHC resume path (UC-14).
    HeuristicSessions {
        items: Value,
        sel: usize,
        state: Load,
    },
    /// One heuristic session's console: session info, persisted
    /// toolsets, and the entry points into seeds/experiments/submit.
    /// Re-entering refetches everything, which is also the restart
    /// resume path — daemon-side eval runs recover on their own.
    HeuristicHub {
        session: SessionId,
        /// Latest `session.get` document (contest binding, phase).
        detail: Option<Value>,
        /// `heuristic.toolsets.list` document for the session's contest.
        toolsets: Value,
        /// `heuristic.experiments` document scoped to this session.
        experiments: Value,
        /// Selected toolset row.
        sel: usize,
        state: Load,
        notice: Option<String>,
    },
    /// `heuristic.toolsets.prepare` form: acquire/build/persist the
    /// official evaluation toolset for one contest problem.
    ToolsetPrepare {
        /// Contest slug the tools belong to (e.g. `ahc001`).
        contest: String,
        draft: ToolsetDraft,
        phase: FormPhase,
    },
    /// Seed sets of one toolset (`heuristic.seeds.list`); `Space`
    /// toggles rows into `selected` for the next experiment define.
    HeuristicSeeds {
        session: SessionId,
        toolset: String,
        items: Value,
        sel: usize,
        selected: Vec<String>,
        state: Load,
        notice: Option<String>,
    },
    /// `heuristic.seeds.define` form: train/eval kind + range /
    /// values / file spec parsed from one input buffer.
    SeedDefine {
        toolset: String,
        /// Index into [`SEED_KINDS`].
        kind: usize,
        /// Index into [`SEED_SPECS`].
        spec: usize,
        input: String,
        /// `true` while printable keys edit `input`.
        editing: bool,
        phase: FormPhase,
    },
    /// `heuristic.experiments.define` form: experiment id, `id=path`
    /// candidate list, solver-build mode, and the seed sets toggled on
    /// the previous screen.
    ExperimentDefine {
        session: SessionId,
        toolset: String,
        seed_sets: Vec<String>,
        id: String,
        candidates: String,
        /// Index into [`EXPERIMENT_BUILDS`].
        build: usize,
        editing: Option<DefineField>,
        phase: FormPhase,
        /// Experiment id returned by a successful define; `Enter`
        /// opens its detail screen.
        defined: Option<String>,
    },
    /// `heuristic.submit` preview → confirm → send → `submit.status`
    /// tracking for one experiment's promoted (or named) candidate.
    HeuristicSubmit {
        session: SessionId,
        experiment: String,
        /// `None` submits the promoted selection.
        candidate: Option<String>,
        /// Index into [`SUBMIT_LANGUAGES`].
        language: usize,
        stage: HeuristicSubmitStage,
    },
    /// `heuristic.submissions`: submission records linked to one
    /// experiment, for official-result association.
    HeuristicSubmissions {
        experiment: String,
        items: Value,
        sel: usize,
        state: Load,
    },
    /// Auth + daemon status panel.
    Status {
        auth: Option<Value>,
        ping: Option<Value>,
        sessions: usize,
        error: Option<String>,
    },
    /// In-TUI sign-in (#252/U07): browser-mediated official login is
    /// primary; advanced paste uses the same daemon verify-then-store
    /// import. `Enter` pops after success — running `retry` first when
    /// one is attached (the failed `contest.join`).
    AuthImport {
        /// Raw pasted value; the daemon accepts the bare value or a
        /// `REVEL_SESSION=`/`Cookie:`-prefixed paste.
        input: String,
        /// Local validation error shown under the input.
        error: Option<String>,
        phase: AuthImportPhase,
        /// Call re-issued after a successful import (`contest.join`
        /// retry); `None` from the Status screen.
        retry: Option<Call>,
    },
}

/// Deferred action produced by [`App::key_action`]: screen mutations
/// happen inside the match; anything needing `&mut self` is returned
/// and executed afterwards.
#[derive(Debug)]
enum Nav {
    None,
    Push(Screen),
    Pop,
    /// Pop the current screen, then issue `call` — used by the
    /// credential-import screen to retry the failed join (#252).
    PopCall(Call),
    Call(Call),
    Calls(Vec<Call>),
    /// Re-run the current screen's entry calls (refresh).
    Refresh,
    /// Resolve-then-list for the Problems screen.
    EnsureTarget(SessionId),
}

/// Every daemon call the TUI can have in flight. The variant travels
/// with its result so `handle_result` knows which screen/state it
/// belongs to — no response is matched by position or timing.
#[derive(Clone, Debug)]
enum Call {
    Ping,
    AuthStatus,
    SessionList,
    SessionGet {
        id: SessionId,
    },
    SessionResolve {
        session: SessionId,
    },
    ContestList,
    ContestShow {
        slug: String,
    },
    ContestJoin {
        slug: String,
        participation: Participation,
        division: Option<Division>,
        /// `Some` adopts an existing directory; `None` generates one.
        workspace: Option<PathBuf>,
    },
    /// Local browser-mediated official login. This is not a daemon
    /// method: browser cookie candidates are verified inside the login
    /// worker, and only the sanitized auth report crosses back to the UI.
    BrowserLogin,
    /// `auth.import`: verify-then-store a pasted `REVEL_SESSION`
    /// cookie value (#252/U07). The value crosses IPC
    /// to the daemon, which owns the live session client — never argv
    /// or logs.
    AuthImport {
        cookie: String,
    },
    ProblemList {
        target: ResolvedTarget,
    },
    ProblemGet {
        target: ResolvedTarget,
        problem: String,
    },
    /// `problem.copy`: fetch one clipboard payload kind for a problem.
    ProblemCopy {
        target: ResolvedTarget,
        problem: String,
        kind: proto::CopyKind,
    },
    /// `problem.samples`: persist official samples — one problem or
    /// every problem in the session (`all`).
    ProblemSamples {
        target: ResolvedTarget,
        problem: Option<String>,
        all: bool,
    },
    /// `session.get` issued only to locate the workspace root for the
    /// external-editor flow (#239); the result never reaches a screen.
    EditorResolve {
        session: SessionId,
        /// Workspace directory label of the problem being edited.
        dir: String,
    },
    SpecGet {
        target: ResolvedTarget,
        problem: String,
    },
    SpecBuild {
        target: ResolvedTarget,
        problem: String,
    },
    MaxSolve {
        target: ResolvedTarget,
        problem: String,
        cost: String,
    },
    IoGenerate {
        target: ResolvedTarget,
        problem: String,
        style: String,
        write: bool,
    },
    SourceAnalyze {
        target: ResolvedTarget,
        problem: String,
    },
    SourceAnalyzeStatus {
        run: String,
    },
    /// `source.analyze.report`: reassemble a report too large for the
    /// status frame (#265). Unlike the other calls this one loops over
    /// daemon pages inside the worker and returns the joined report.
    SourceAnalyzeReport {
        run: String,
    },
    SourceAnalyzeCancel {
        run: String,
    },
    AlgorithmTest {
        target: ResolvedTarget,
        problem: Option<String>,
    },
    SubmitResolve {
        session: SessionId,
        source: PathBuf,
    },
    SubmitPreview {
        params: Value,
    },
    SubmitSend {
        params: Value,
    },
    SubmitStatus {
        id: String,
    },
    SubmitList {
        target: ResolvedTarget,
    },
    Experiments {
        /// Restrict the list to one session; all experiments when `None`.
        session: Option<String>,
    },
    EvalStart {
        experiment: String,
        /// Evaluate only holdout (`eval`-kind) seed sets.
        holdout: bool,
    },
    EvalStatus {
        experiment: String,
    },
    EvalCancel {
        experiment: String,
    },
    Compare {
        experiment: String,
    },
    Promote {
        experiment: String,
        candidate: String,
    },
    Selection {
        experiment: String,
    },
    /// `heuristic.toolsets.list`, optionally scoped to one contest.
    ToolsetsList {
        contest: Option<String>,
    },
    /// `heuristic.toolsets.prepare`: acquire/build/persist the
    /// official evaluation toolset.
    ToolsetPrepare {
        contest: String,
        problem: String,
        score_direction: ac_heuristic::toolset::ScoreDirection,
        score_kind: ac_heuristic::toolset::ScoreKind,
        protocol: Option<ac_heuristic::toolset::ToolProtocol>,
    },
    /// `heuristic.seeds.list` of one toolset.
    SeedsList {
        toolset: String,
    },
    /// `heuristic.seeds.define`: resolve and persist a seed set.
    SeedDefine {
        toolset: String,
        kind: proto::SeedKindName,
        spec: proto::SeedSpecParams,
    },
    /// `heuristic.experiments.define`: pin the reproducibility
    /// manifest for a new experiment.
    ExperimentDefine {
        params: proto::HeuristicExperimentDefineParams,
    },
    /// `heuristic.manifest`: recall an experiment's reproducibility
    /// manifest (submit-preview source pins).
    HeuristicManifest {
        experiment: String,
    },
    /// `heuristic.submit`: submit the promoted (or named) candidate's
    /// pinned source through the submission pipeline.
    HeuristicSubmit {
        target: ResolvedTarget,
        experiment: String,
        candidate: Option<String>,
        language: String,
        problem: Option<String>,
    },
    /// `heuristic.submissions`: submission records linked to an
    /// experiment.
    HeuristicSubmissions {
        experiment: String,
    },
}

fn encode_params<T: Serialize>(params: &T) -> Value {
    serde_json::to_value(params).unwrap_or(Value::Null)
}

impl Call {
    fn method(&self) -> &'static str {
        match self {
            Self::Ping => proto::PING,
            Self::AuthStatus => proto::AUTH_STATUS,
            Self::SessionList => proto::SESSION_LIST,
            Self::SessionGet { .. } | Self::EditorResolve { .. } => proto::SESSION_GET,
            Self::SessionResolve { .. } => proto::SESSION_RESOLVE,
            Self::ContestList => proto::CONTEST_LIST,
            Self::ContestShow { .. } => proto::CONTEST_SHOW,
            Self::ContestJoin { .. } => proto::CONTEST_JOIN,
            // `BrowserLogin` is intercepted in `spawn_call` before IPC.
            Self::BrowserLogin => "browser.login",
            Self::AuthImport { .. } => proto::AUTH_IMPORT,
            Self::ProblemList { .. } => proto::PROBLEM_LIST,
            Self::ProblemGet { .. } => proto::PROBLEM_GET,
            Self::ProblemCopy { .. } => proto::PROBLEM_COPY,
            Self::ProblemSamples { .. } => proto::PROBLEM_SAMPLES,
            Self::SpecGet { .. } => proto::SPEC_GET,
            Self::SpecBuild { .. } => proto::SPEC_BUILD,
            Self::MaxSolve { .. } => proto::MAX_SOLVE,
            Self::IoGenerate { .. } => proto::IO_GENERATE,
            Self::SourceAnalyze { .. } => proto::SOURCE_ANALYZE,
            Self::SourceAnalyzeStatus { .. } => proto::SOURCE_ANALYZE_STATUS,
            Self::SourceAnalyzeReport { .. } => proto::SOURCE_ANALYZE_REPORT,
            Self::SourceAnalyzeCancel { .. } => proto::SOURCE_ANALYZE_CANCEL,
            Self::AlgorithmTest { .. } => proto::ALGORITHM_TEST,
            Self::SubmitResolve { .. } => proto::SESSION_RESOLVE_SUBMIT,
            Self::SubmitPreview { .. } => proto::SUBMIT_PREVIEW,
            Self::SubmitSend { .. } => proto::SUBMIT_SEND,
            Self::SubmitStatus { .. } => proto::SUBMIT_STATUS,
            Self::SubmitList { .. } => proto::SUBMIT_LIST,
            Self::Experiments { .. } => proto::HEURISTIC_EXPERIMENTS,
            Self::EvalStart { .. } => proto::HEURISTIC_EVAL,
            Self::EvalStatus { .. } => proto::HEURISTIC_EVAL_STATUS,
            Self::EvalCancel { .. } => proto::HEURISTIC_EVAL_CANCEL,
            Self::Compare { .. } => proto::HEURISTIC_COMPARE,
            Self::Promote { .. } => proto::HEURISTIC_PROMOTE,
            Self::Selection { .. } => proto::HEURISTIC_SELECTION,
            Self::ToolsetsList { .. } => proto::HEURISTIC_TOOLSETS_LIST,
            Self::ToolsetPrepare { .. } => proto::HEURISTIC_TOOLSETS_PREPARE,
            Self::SeedsList { .. } => proto::HEURISTIC_SEEDS_LIST,
            Self::SeedDefine { .. } => proto::HEURISTIC_SEEDS_DEFINE,
            Self::ExperimentDefine { .. } => proto::HEURISTIC_EXPERIMENTS_DEFINE,
            Self::HeuristicManifest { .. } => proto::HEURISTIC_MANIFEST,
            Self::HeuristicSubmit { .. } => proto::HEURISTIC_SUBMIT,
            Self::HeuristicSubmissions { .. } => proto::HEURISTIC_SUBMISSIONS,
        }
    }

    /// How long the TUI waits on this call before reporting a timeout
    /// (#277). `None` waits indefinitely:
    ///
    /// - `ping` is the daemon liveness probe — a hang *is* the signal,
    ///   and timing it out would misreport a busy-but-alive daemon as
    ///   down and trigger a reconnect.
    /// - The remaining calls are long by design (official toolset
    ///   download/build, compile+run of a whole test suite, sample
    ///   fetches across every problem, multi-page report assembly) or
    ///   report progress through their own screens.
    fn timeout(&self) -> Option<Duration> {
        match self {
            Self::Ping
            | Self::BrowserLogin
            | Self::ToolsetPrepare { .. }
            | Self::AlgorithmTest { .. }
            | Self::SourceAnalyzeReport { .. }
            | Self::ProblemSamples { all: true, .. } => None,
            _ => Some(CALL_TIMEOUT),
        }
    }

    /// Params for the static-analysis calls (`spec.*`, `max.solve`,
    /// `io.generate`); `None` for every other [`Call`].
    fn analysis_params(&self) -> Option<Value> {
        Some(match self {
            Self::SpecGet { target, problem } => encode_params(&proto::SpecGetParams {
                target: target.clone(),
                problem: Some(problem.clone()),
            }),
            Self::SpecBuild { target, problem } => encode_params(&proto::SpecBuildParams {
                target: target.clone(),
                problem: Some(problem.clone()),
                lang: None,
                refresh: false,
            }),
            Self::MaxSolve {
                target,
                problem,
                cost,
            } => encode_params(&proto::MaxSolveParams {
                target: target.clone(),
                problem: Some(problem.clone()),
                cost: cost.clone(),
                name: None,
            }),
            Self::IoGenerate {
                target,
                problem,
                style,
                write,
            } => encode_params(&proto::IoGenerateParams {
                target: target.clone(),
                problem: Some(problem.clone()),
                style: Some(style.clone()),
                write: *write,
            }),
            Self::SourceAnalyze { target, problem } => encode_params(&proto::SourceAnalyzeParams {
                target: target.clone(),
                problem: Some(problem.clone()),
                timeout_secs: None,
                job_timeout_secs: None,
            }),
            _ => return None,
        })
    }

    #[allow(clippy::too_many_lines)]
    fn params(&self) -> Value {
        if let Some(params) = self.analysis_params() {
            return params;
        }
        match self {
            Self::Ping
            | Self::BrowserLogin
            | Self::AuthStatus
            | Self::SessionList
            | Self::ContestList => Value::Null,
            Self::Experiments { session } => encode_params(&proto::HeuristicExperimentsParams {
                session: session.clone(),
            }),
            Self::SessionGet { id } => json!({ "id": id.as_str() }),
            Self::SessionResolve { session } => encode_params(&TargetRequest {
                session: Some(session.clone()),
                cwd: None,
                editing_file: None,
            }),
            Self::ContestShow { slug } => json!({ "slug": slug }),
            Self::ContestJoin {
                slug,
                participation,
                division,
                workspace,
            } => encode_params(&proto::ContestJoinParams {
                slug: slug.clone(),
                id: None,
                kind: None,
                participation: Some(*participation),
                division: *division,
                workspace: workspace.clone(),
                account: None,
            }),
            Self::AuthImport { cookie } => encode_params(&proto::AuthImportParams {
                cookie: cookie.clone(),
            }),
            Self::ProblemList { target } => encode_params(&proto::ProblemListParams {
                target: target.clone(),
            }),
            Self::ProblemGet { target, problem } => encode_params(&proto::ProblemParams {
                target: target.clone(),
                problem: problem.clone(),
                lang: None,
            }),
            Self::ProblemCopy {
                target,
                problem,
                kind,
            } => encode_params(&proto::ProblemCopyParams {
                target: target.clone(),
                problem: problem.clone(),
                kind: *kind,
                lang: None,
            }),
            Self::ProblemSamples {
                target,
                problem,
                all,
            } => encode_params(&proto::ProblemSamplesParams {
                target: target.clone(),
                problem: problem.clone(),
                all: *all,
                refresh: false,
                lang: None,
            }),
            Self::EditorResolve { session, .. } => json!({ "id": session.as_str() }),
            Self::SpecGet { .. }
            | Self::SpecBuild { .. }
            | Self::MaxSolve { .. }
            | Self::IoGenerate { .. }
            | Self::SourceAnalyze { .. } => {
                unreachable!("analysis params are handled by `analysis_params`")
            }
            Self::SourceAnalyzeStatus { run } | Self::SourceAnalyzeCancel { run } => {
                encode_params(&proto::SourceAnalyzeRunParams { run: run.clone() })
            }
            Self::SourceAnalyzeReport { run } => encode_params(&proto::SourceAnalyzeReportParams {
                run: run.clone(),
                offset: 0,
                max_bytes: None,
            }),
            Self::AlgorithmTest { target, problem } => encode_params(&proto::AlgorithmTestParams {
                target: target.clone(),
                problem: problem.clone(),
                cases: Vec::new(),
                samples: true,
                stdin: None,
                stdin_file: None,
                comparator: None,
                epsilon: None,
                release: false,
                language: None,
                profile: None,
                timeout_ms: None,
            }),
            Self::SubmitResolve { session, source } => encode_params(&SubmitRequest {
                session: Some(session.clone()),
                source: Some(source.clone()),
                cwd: None,
                editing_file: None,
            }),
            Self::SubmitPreview { params } | Self::SubmitSend { params } => params.clone(),
            Self::SubmitStatus { id } => json!({ "id": id }),
            Self::SubmitList { target } => encode_params(&proto::SubmitListParams {
                target: target.clone(),
            }),
            Self::EvalStart {
                experiment,
                holdout,
            } => encode_params(&proto::HeuristicEvalParams {
                experiment: experiment.clone(),
                holdout: *holdout,
                candidates: Vec::new(),
            }),
            Self::EvalStatus { experiment }
            | Self::EvalCancel { experiment }
            | Self::Selection { experiment } => encode_params(&proto::HeuristicExperimentParams {
                experiment: experiment.clone(),
            }),
            Self::Compare { experiment } => encode_params(&proto::HeuristicCompareParams {
                experiment: experiment.clone(),
                baseline: None,
                baseline_experiment: None,
            }),
            Self::Promote {
                experiment,
                candidate,
            } => encode_params(&proto::HeuristicPromoteParams {
                experiment: experiment.clone(),
                candidate: candidate.clone(),
            }),
            Self::ToolsetsList { contest } => encode_params(&proto::HeuristicToolsetsParams {
                contest: contest.clone(),
            }),
            Self::ToolsetPrepare {
                contest,
                problem,
                score_direction,
                score_kind,
                protocol,
            } => encode_params(&proto::HeuristicToolsetPrepareParams {
                contest: contest.clone(),
                problem: problem.clone(),
                score_direction: *score_direction,
                score_kind: *score_kind,
                protocol: *protocol,
                time_limit_ms: None,
                memory_limit_mb: None,
                seeds_version: None,
                archive_url: None,
                expected_sha256: None,
                rebuild: false,
                web_visualizer: None,
            }),
            Self::SeedsList { toolset } => encode_params(&proto::HeuristicSeedsParams {
                toolset: toolset.clone(),
                kind: None,
            }),
            Self::SeedDefine {
                toolset,
                kind,
                spec,
            } => encode_params(&proto::HeuristicSeedDefineParams {
                toolset: toolset.clone(),
                kind: *kind,
                spec: spec.clone(),
            }),
            Self::ExperimentDefine { params } => encode_params(params),
            Self::HeuristicManifest { experiment } => {
                encode_params(&proto::HeuristicManifestParams {
                    experiment: experiment.clone(),
                })
            }
            Self::HeuristicSubmissions { experiment } => {
                encode_params(&proto::HeuristicExperimentParams {
                    experiment: experiment.clone(),
                })
            }
            Self::HeuristicSubmit {
                target,
                experiment,
                candidate,
                language,
                problem,
            } => encode_params(&proto::HeuristicSubmitParams {
                target: target.clone(),
                experiment: experiment.clone(),
                candidate: candidate.clone(),
                language: language.clone(),
                problem: problem.clone(),
                division: None,
            }),
        }
    }
}

/// An in-flight call plus the client generation it was issued on.
/// After a reconnect the generation bumps, so late results from the
/// dead connection are recognized as stale and dropped (#149).
#[derive(Debug)]
struct PendingCall {
    call: Call,
    generation: u64,
    /// Issue time; compared against [`Call::timeout`] by
    /// [`App::expire_calls`].
    issued_at: Instant,
}

/// The running TUI: one daemon client, a screen stack, and the
/// in-flight call table.
struct App {
    client: Client,
    /// Establishes a fresh daemon connection for reconnects —
    /// `client::connect` (connect-or-spawn) in production, injectable
    /// in tests.
    connect: Arc<dyn Fn() -> Result<Client, CommandError> + Send + Sync>,
    /// At most one reconnect attempt is in flight at a time.
    reconnecting: bool,
    /// Bumped on each successful reconnect; tags [`PendingCall`]s.
    client_gen: u64,
    /// Reconnect attempt results, kept off the call channel because
    /// they carry a [`Client`], not a daemon reply.
    connect_result: Receiver<Result<Client, String>>,
    connect_tx: Sender<Result<Client, String>>,
    /// Current screen; `back` holds the screens beneath it.
    screen: Screen,
    back: Vec<Screen>,
    pending: HashMap<u64, PendingCall>,
    next_call: u64,
    results: Receiver<(u64, Result<Value, String>)>,
    result_tx: Sender<(u64, Result<Value, String>)>,
    /// Resolved targets cached per session so re-entry skips
    /// `session.resolve`.
    targets: HashMap<String, ResolvedTarget>,
    /// Latest `auth.status` document, shared by header and Status.
    auth: Option<Value>,
    /// Latest `ping` document; `None` after a failed probe.
    ping: Option<Value>,
    /// Session count from the last `session.list`, for the Status screen.
    session_count: usize,
    message: Option<String>,
    message_at: Instant,
    last_poll: Instant,
    /// Event-loop iteration counter; drives the running-state spinner.
    frames: u64,
    /// Set whenever app state may have changed; gates `terminal.draw`
    /// so an idle TUI emits no output between the 5s safety redraws.
    dirty: bool,
    /// Resolved solution-file path waiting for the terminal suspend in
    /// [`App::run`] — set by [`Call::EditorResolve`] results (#239).
    editor_request: Option<PathBuf>,
    quit: bool,
}

impl App {
    fn new(client: Client) -> Self {
        let (result_tx, results) = channel();
        let (connect_tx, connect_result) = channel();
        Self {
            client,
            connect: Arc::new(client::connect),
            reconnecting: false,
            client_gen: 0,
            connect_result,
            connect_tx,
            screen: Screen::Home {
                sel: 0,
                state: Load::Loading,
            },
            back: Vec::new(),
            pending: HashMap::new(),
            next_call: 0,
            results,
            result_tx,
            targets: HashMap::new(),
            auth: None,
            ping: None,
            session_count: 0,
            message: None,
            message_at: Instant::now(),
            last_poll: Instant::now(),
            frames: 0,
            dirty: true,
            editor_request: None,
            quit: false,
        }
    }

    fn run(&mut self, terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> RunResult {
        self.screen_entered();
        while !self.quit {
            self.frames = self.frames.wrapping_add(1);
            self.drain_results();
            self.drain_connect();
            self.expire_calls();
            self.tick();
            self.run_pending_editor(terminal);
            // Skip redraws while nothing changed: ratatui still emits
            // cursor/style trailer bytes on every draw, which would
            // otherwise keep the pty busy forever on an idle screen.
            // `frames % 50` forces a safety redraw every ~5s; animated
            // screens (the analyze spinner) redraw every tick.
            if self.dirty || self.animating() || self.frames % 50 == 0 {
                terminal
                    .draw(|frame| ui::draw(frame, self))
                    .map_err(|err| CommandError::failure(format!("terminal draw failed: {err}")))?;
                self.dirty = false;
            }
            let poll = if self.pending.is_empty() {
                TICK
            } else {
                RESULT_TICK
            };
            if event::poll(poll)
                .map_err(|err| CommandError::failure(format!("terminal poll failed: {err}")))?
            {
                if let Event::Key(key) = event::read()
                    .map_err(|err| CommandError::failure(format!("terminal read failed: {err}")))?
                {
                    if key.kind == KeyEventKind::Press {
                        self.handle_key(key);
                    }
                }
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Async IPC plumbing
    // ------------------------------------------------------------------

    /// Runs `call` on a worker thread; the result arrives on `results`
    /// tagged with the call's correlation id.
    fn spawn_call(&mut self, call: Call) {
        let id = self.next_call;
        self.next_call += 1;
        let browser_login = matches!(call, Call::BrowserLogin);
        let method = call.method().to_string();
        let params = call.params();
        // `source.analyze.report` pages inside the worker so one
        // logical call still yields one joined report (#265); the
        // pending entry keeps the original `Call` for result routing.
        let report_run = match &call {
            Call::SourceAnalyzeReport { run } => Some(run.clone()),
            _ => None,
        };
        self.pending.insert(
            id,
            PendingCall {
                call,
                generation: self.client_gen,
                issued_at: Instant::now(),
            },
        );
        let client = self.client.clone();
        let tx = self.result_tx.clone();
        thread::spawn(move || {
            // `from_call` appends `ac daemon restart` guidance when the
            // daemon rejects the method itself — the stale-binary case
            // (#93). Resource `not_found`s pass through unchanged.
            let result = if browser_login {
                crate::browser_auth::login_session(
                    None,
                    crate::auth::import_cookie_candidate,
                    false,
                )
                .map_err(|err| err.to_string())
            } else {
                match report_run {
                    Some(run) => {
                        client::source_analyze_report(&client, &run).map_err(|err| err.to_string())
                    }
                    None => client
                        .call(&method, params)
                        .map_err(|err| CommandError::from_call(&method, err).to_string()),
                }
            };
            let _ = tx.send((id, result));
        });
    }

    /// True while the current screen animates every tick (the
    /// `source.analyze` spinner), so the draw gate must not idle.
    fn animating(&self) -> bool {
        matches!(
            &self.screen,
            Screen::SourceAnalysis {
                phase: SourcePhase::Running { .. },
                ..
            }
        )
    }

    /// Surfaces a timeout for calls that outlive their [`Call::timeout`]
    /// budget (#277): the pending entry is removed and the call's own
    /// error path runs, so a wedged daemon fetch can no longer pin a
    /// screen on `loading…` forever. The worker may still deliver
    /// later; with no pending entry its result is ignored.
    fn expire_calls(&mut self) {
        let expired: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, pending)| {
                pending
                    .call
                    .timeout()
                    .is_some_and(|timeout| pending.issued_at.elapsed() >= timeout)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            if let Some(pending) = self.pending.remove(&id) {
                let secs = pending
                    .call
                    .timeout()
                    .map_or(0, |timeout| timeout.as_secs());
                self.handle_result(
                    pending.call,
                    Err(format!(
                        "timed out after {secs}s; the daemon may still be working — retry to check"
                    )),
                );
            }
        }
    }

    fn drain_results(&mut self) {
        while let Ok((id, result)) = self.results.try_recv() {
            if let Some(pending) = self.pending.remove(&id) {
                // Results from a client superseded by a reconnect are
                // stale: the screen reload issued on reconnect covers
                // whatever they carried.
                if pending.generation == self.client_gen {
                    self.handle_result(pending.call, result);
                }
            }
        }
    }

    /// Collects finished reconnect attempts. On success the dead
    /// client is closed and swapped for the fresh connection, the
    /// generation bumps, and the current screen reloads on the new
    /// connection. On failure the TUI stays `daemon down`; the next
    /// failed `ping` poll starts another attempt (#149).
    fn drain_connect(&mut self) {
        while let Ok(result) = self.connect_result.try_recv() {
            self.reconnecting = false;
            let Ok(client) = result else {
                continue;
            };
            let old = std::mem::replace(&mut self.client, client);
            old.close();
            self.client_gen += 1;
            self.note("daemon reconnected");
            self.screen_entered();
        }
    }

    /// Starts a reconnect attempt after the daemon connection died
    /// (#149). `connect` is the same connect-or-spawn path every CLI
    /// command uses, so a restarted — or freshly spawned — daemon is
    /// picked up without restarting the TUI. The attempt runs on a
    /// worker thread because the spawn budget can take seconds; at
    /// most one attempt is in flight.
    fn try_reconnect(&mut self) {
        if self.reconnecting {
            return;
        }
        self.reconnecting = true;
        let connect = Arc::clone(&self.connect);
        let tx = self.connect_tx.clone();
        thread::spawn(move || {
            let result = connect().map_err(|err| err.to_string());
            let _ = tx.send(result);
        });
    }

    /// Runs the deferred external-editor launch (#239). The TUI owns
    /// the terminal — raw mode plus the alternate screen — so the
    /// editor can only start once both are suspended, and the same
    /// state is restored before the next draw. Keys pressed inside the
    /// editor (e.g. `Esc`) are drained so they cannot leak into the
    /// TUI keymap as stale events.
    fn run_pending_editor(&mut self, terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) {
        let Some(file) = self.editor_request.take() else {
            return;
        };
        let _ = disable_raw_mode();
        let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
        let outcome = crate::cli::open_in_editor(&file);
        let _ = enable_raw_mode();
        let _ = execute!(terminal.backend_mut(), EnterAlternateScreen);
        let _ = terminal.clear();
        // Drop input the editor left in the tty queue.
        while event::poll(Duration::ZERO).unwrap_or(false) {
            let _ = event::read();
        }
        match outcome {
            Ok(editor) => self.note(format!("edited {} in {editor}", file.display())),
            Err(err) => self.note(format!("editor failed: {err}")),
        }
    }

    /// Periodic work: status polling for screens that track daemon
    /// progress, plus footer-message expiry.
    fn tick(&mut self) {
        if self.message.is_some() && self.message_at.elapsed() > MESSAGE_TTL {
            self.message = None;
            self.dirty = true;
        }
        if self.last_poll.elapsed() < POLL_INTERVAL {
            return;
        }
        self.last_poll = Instant::now();
        // Keep the header's daemon indicator honest on every screen;
        // `ping` is local IPC, so the 2s cadence is cheap.
        self.spawn_call(Call::Ping);
        match &self.screen {
            Screen::Submission { id, data, .. } => {
                let terminal = data.as_ref().is_some_and(submission_terminal);
                if !terminal {
                    self.spawn_call(Call::SubmitStatus { id: id.clone() });
                }
            }
            Screen::Experiment { id, .. } => {
                self.spawn_call(Call::EvalStatus {
                    experiment: id.clone(),
                });
            }
            Screen::SourceAnalysis {
                phase: SourcePhase::Running { run, .. },
                ..
            } => {
                self.spawn_call(Call::SourceAnalyzeStatus { run: run.clone() });
            }
            Screen::SourceAnalysis {
                phase: SourcePhase::FetchingReport { status },
                ..
            } => {
                let run = status["run"].as_str().map(str::to_string);
                let in_flight = run.as_ref().is_some_and(|run| {
                    self.pending.values().any(|pending| {
                        matches!(&pending.call, Call::SourceAnalyzeReport { run: pending_run } if pending_run == run)
                    })
                });
                if let Some(run) = run.filter(|_| !in_flight) {
                    self.spawn_call(Call::SourceAnalyzeReport { run });
                }
            }
            // The heuristic submit outcome tracks the same
            // `submit.status` lifecycle as the algorithm submit.
            Screen::Submit {
                stage: SubmitStage::Outcome { outcome, status },
                ..
            }
            | Screen::HeuristicSubmit {
                stage: HeuristicSubmitStage::Outcome { outcome, status },
                ..
            } => {
                let sub_id = outcome["submission"]["id"].as_str().map(str::to_string);
                let terminal = status.as_ref().is_some_and(submission_terminal);
                if let Some(id) = sub_id {
                    if !terminal {
                        self.spawn_call(Call::SubmitStatus { id });
                    }
                }
            }
            _ => {}
        }
    }

    fn note(&mut self, message: impl Into<String>) {
        self.dirty = true;
        self.message = Some(message.into());
        self.message_at = Instant::now();
    }

    // ------------------------------------------------------------------
    // Screen navigation
    // ------------------------------------------------------------------

    fn push(&mut self, screen: Screen) {
        let old = std::mem::replace(&mut self.screen, screen);
        self.back.push(old);
        self.screen_entered();
    }

    fn pop(&mut self) {
        if let Some(previous) = self.back.pop() {
            self.screen = previous;
            self.screen_entered();
        } else {
            self.quit = true;
        }
    }

    /// Issues the entry calls for the now-current screen. Calls are
    /// collected first so no screen borrow is held across `spawn_call`.
    #[allow(clippy::too_many_lines)]
    fn screen_entered(&mut self) {
        self.dirty = true;
        let mut resolve_session = None;
        let calls: Vec<Call> = match &self.screen {
            Screen::Home { .. }
            | Screen::Sessions { .. }
            | Screen::HeuristicHome { .. }
            | Screen::HeuristicSessions { .. } => {
                vec![Call::SessionList, Call::AuthStatus, Call::Ping]
            }
            Screen::HeuristicHub { session, .. } => vec![
                Call::SessionGet {
                    id: session.clone(),
                },
                Call::Experiments {
                    session: Some(session.as_str().to_string()),
                },
            ],
            Screen::HeuristicSeeds { toolset, .. } => vec![Call::SeedsList {
                toolset: toolset.clone(),
            }],
            Screen::HeuristicSubmissions { experiment, .. } => {
                vec![Call::HeuristicSubmissions {
                    experiment: experiment.clone(),
                }]
            }
            // The submit preview chain starts with target resolution;
            // selection + manifest fetches follow its result. Other
            // stages fall through to the no-entry-calls arm below.
            Screen::HeuristicSubmit {
                session,
                stage: HeuristicSubmitStage::Resolving,
                ..
            } => vec![Call::SessionResolve {
                session: session.clone(),
            }],
            Screen::Contests { .. } => vec![Call::ContestList],
            Screen::Contest { slug, .. } => vec![Call::ContestShow { slug: slug.clone() }],
            Screen::Problems { session, .. } => {
                resolve_session = Some(session.clone());
                Vec::new()
            }
            Screen::Statement {
                target, problem, ..
            } => vec![Call::ProblemGet {
                target: target.clone(),
                problem: problem.clone(),
            }],
            Screen::Analysis {
                target, problem, ..
            } => vec![Call::SpecGet {
                target: target.clone(),
                problem: problem.clone(),
            }],
            // `max.solve` waits for cost input; `source.analyze` never
            // auto-submits — a Charon compile is too expensive to spend
            // on every visit, so the screen waits for an explicit `s`.
            // `ContestLookup` is pure text input — nothing to fetch.
            // `Copy` waits for a row selection before `problem.copy`.
            Screen::MaxSolve { .. }
            | Screen::SourceAnalysis { .. }
            | Screen::ContestLookup { .. }
            | Screen::Copy { .. }
            | Screen::ToolsetPrepare { .. }
            | Screen::SeedDefine { .. }
            | Screen::ExperimentDefine { .. }
            | Screen::AuthImport { .. }
            // Non-resolving submit stages issue their own calls on key
            // actions; nothing to fetch on entry.
            | Screen::HeuristicSubmit { .. } => Vec::new(),
            Screen::IoGenerate {
                target,
                problem,
                style_sel,
                ..
            } => vec![Call::IoGenerate {
                target: target.clone(),
                problem: problem.clone(),
                style: io_style_name(*style_sel).to_string(),
                write: false,
            }],
            Screen::Test {
                target, problem, ..
            } => vec![Call::AlgorithmTest {
                target: target.clone(),
                problem: problem.clone(),
            }],
            Screen::Submit { session, .. } => vec![Call::SessionGet {
                id: session.clone(),
            }],
            Screen::Submissions { target, .. } => vec![Call::SubmitList {
                target: target.clone(),
            }],
            Screen::Submission { id, .. } => vec![Call::SubmitStatus { id: id.clone() }],
            Screen::Experiments { session, .. } => vec![Call::Experiments {
                session: session.clone(),
            }],
            Screen::Experiment { id, .. } => vec![
                Call::Selection {
                    experiment: id.clone(),
                },
                Call::EvalStatus {
                    experiment: id.clone(),
                },
            ],
            Screen::Status { .. } => vec![Call::AuthStatus, Call::Ping],
        };
        for call in calls {
            self.spawn_call(call);
        }
        if let Some(session) = resolve_session {
            self.ensure_target(&session);
        }
    }

    /// Resolves (or reuses the cached) target for `session`, then loads
    /// its problem list. Used by the Problems screen.
    fn ensure_target(&mut self, session: &SessionId) {
        if let Some(target) = self.targets.get(session.as_str()).cloned() {
            self.spawn_call(Call::ProblemList { target });
            return;
        }
        self.spawn_call(Call::SessionResolve {
            session: session.clone(),
        });
    }

    // ------------------------------------------------------------------
    // Result handling
    // ------------------------------------------------------------------

    #[allow(clippy::too_many_lines)]
    fn handle_result(&mut self, call: Call, result: Result<Value, String>) {
        self.dirty = true;
        match call {
            Call::Ping => match result {
                Ok(value) => self.ping = Some(value),
                Err(err) => {
                    // The header already shows "daemon down"; only
                    // surface a message on the up→down transition so a
                    // dead daemon does not spam the footer every poll.
                    let was_up = self.ping.is_some();
                    self.ping = None;
                    if was_up {
                        self.note(format!("daemon unreachable: {err}"));
                    }
                    // A failed ping means this client cannot reach the
                    // daemon — start (or keep waiting on) a reconnect
                    // so a restarted daemon is picked up transparently.
                    self.try_reconnect();
                }
            },
            Call::AuthStatus => match result {
                Ok(value) => {
                    self.auth = Some(value.clone());
                    if let Screen::Status { auth, .. } = &mut self.screen {
                        *auth = Some(value);
                    }
                }
                Err(err) => {
                    if let Screen::Status { error, .. } = &mut self.screen {
                        *error = Some(err.clone());
                    }
                    self.note(format!("auth.status failed: {err}"));
                }
            },
            Call::BrowserLogin => match result {
                Ok(value) => {
                    self.spawn_call(Call::AuthStatus);
                    let account = value["account"]
                        .as_str()
                        .map_or_else(|| "account".to_string(), str::to_string);
                    if let Screen::AuthImport { phase, error, .. } = &mut self.screen {
                        *phase = AuthImportPhase::Done {
                            lines: vec![
                                format!("credentials stored — signed in as {account}"),
                                "press Enter to continue".to_string(),
                            ],
                            ok: true,
                        };
                        *error = None;
                    }
                }
                Err(err) => {
                    if let Screen::AuthImport { phase, error, .. } = &mut self.screen {
                        *phase = AuthImportPhase::BrowserPrompt;
                        *error = Some(err.clone());
                    } else {
                        self.note(format!("browser sign-in failed: {err}"));
                    }
                }
            },
            Call::AuthImport { .. } => {
                // The credential changed daemon-side either way worth
                // reporting: refresh `auth.status` so the header and
                // Status screen reflect the new state (#252).
                self.spawn_call(Call::AuthStatus);
                let phase = match &result {
                    Ok(value) => {
                        let account = value["account"]
                            .as_str()
                            .map_or_else(|| "account".to_string(), str::to_string);
                        AuthImportPhase::Done {
                            lines: vec![
                                format!("credentials stored — signed in as {account}"),
                                "press Enter to continue".to_string(),
                            ],
                            ok: true,
                        }
                    }
                    Err(err) => {
                        // Same CLI-guidance strip as the join failure —
                        // inside the import screen `ac auth import` is
                        // not a useful suggestion (#252).
                        let guidance = format!("; {}", crate::auth::REAUTH_GUIDANCE);
                        let detail = err.strip_suffix(guidance.as_str()).unwrap_or(err.as_str());
                        AuthImportPhase::Done {
                            lines: vec![
                                format!("import failed: {detail}"),
                                "press Enter to return to browser sign-in".to_string(),
                            ],
                            ok: false,
                        }
                    }
                };
                if let Screen::AuthImport { phase: slot, .. } = &mut self.screen {
                    *slot = phase;
                } else if let Err(err) = &result {
                    // The screen was popped mid-flight; the outcome
                    // still matters, so surface it in the footer.
                    self.note(format!("auth.import failed: {err}"));
                }
            }
            Call::SessionList => match result {
                Ok(value) => {
                    self.session_count = value["sessions"].as_array().map_or(0, Vec::len);
                    match &mut self.screen {
                        Screen::Sessions { items, state, .. }
                        | Screen::HeuristicSessions { items, state, .. } => {
                            *items = value;
                            *state = Load::Ready;
                        }
                        Screen::Home { state, .. } | Screen::HeuristicHome { state, .. } => {
                            *state = Load::Ready;
                        }
                        _ => {}
                    }
                    if let Screen::Status { sessions, .. } = &mut self.screen {
                        *sessions = self.session_count;
                    }
                }
                Err(err) => match &mut self.screen {
                    Screen::Sessions { state, .. }
                    | Screen::HeuristicSessions { state, .. }
                    | Screen::Home { state, .. }
                    | Screen::HeuristicHome { state, .. } => {
                        *state = Load::Failed(err.clone());
                    }
                    _ => {}
                },
            },
            Call::SessionGet { id } => {
                if matches!(self.screen, Screen::HeuristicHub { .. }) {
                    self.hub_session_loaded(&id, result);
                } else {
                    self.submit_session_loaded(result);
                }
            }
            Call::SessionResolve { session } => {
                if matches!(
                    self.screen,
                    Screen::HeuristicSubmit {
                        stage: HeuristicSubmitStage::Resolving,
                        ..
                    }
                ) {
                    self.heuristic_resolve_result(&session, result);
                } else {
                    self.session_resolved(&session, result);
                }
            }
            Call::ContestList => match result {
                Ok(value) => {
                    if let Screen::Contests { items, state, .. } = &mut self.screen {
                        *items = value;
                        *state = Load::Ready;
                    }
                }
                Err(err) => {
                    if let Screen::Contests { state, .. } = &mut self.screen {
                        *state = Load::Failed(err.clone());
                    }
                }
            },
            Call::ContestShow { slug } => {
                if let Screen::Contest {
                    slug: current,
                    detail,
                    ..
                } = &mut self.screen
                {
                    // A late result for a contest the user already left
                    // must not overwrite the current detail (#277).
                    if *current == slug {
                        match result {
                            Ok(value) => *detail = Some(value),
                            Err(err) => *detail = Some(json!({ "error": err })),
                        }
                    }
                }
            }
            Call::ContestJoin {
                slug,
                participation,
                division,
                workspace,
            } => {
                let mut navigate = None;
                match result {
                    Ok(value) => {
                        let lines = join_result_lines(&value);
                        let session = value["session"]["id"]
                            .as_str()
                            .map(|id| SessionId::new(id.to_string()));
                        if let Screen::Contest {
                            slug: current,
                            join,
                            ..
                        } = &mut self.screen
                        {
                            if *current == slug {
                                navigate = session.clone().map(|session| Screen::Problems {
                                    session,
                                    target: None,
                                    items: Value::Null,
                                    sel: 0,
                                    state: Load::Loading,
                                });
                                *join = JoinFlow::Done {
                                    lines,
                                    session,
                                    retry: None,
                                };
                            }
                        }
                    }
                    Err(err) => {
                        // Auth-required failures get the in-TUI import
                        // path (#252): `i` opens the cookie screen and a
                        // successful import retries this exact call —
                        // no `ac auth import` CLI step required.
                        let auth_required = is_auth_required(&err);
                        // The daemon appends its CLI-centric re-auth
                        // guidance to auth errors; the TUI offers the
                        // in-app import instead, so the suffix is
                        // stripped from the displayed detail (#252).
                        let guidance = format!("; {}", crate::auth::REAUTH_GUIDANCE);
                        let detail = err.strip_suffix(guidance.as_str()).unwrap_or(&err);
                        let mut lines = vec![format!("join failed: {detail}")];
                        let retry = if auth_required {
                            lines.push(
                                "press i to paste your REVEL_SESSION cookie — \
                                 the daemon verifies and stores it, then Enter retries"
                                    .to_string(),
                            );
                            lines.push("or press j to rejoin as practice/virtual".to_string());
                            Some(Call::ContestJoin {
                                slug: slug.clone(),
                                participation,
                                division,
                                workspace: workspace.clone(),
                            })
                        } else {
                            if participation == Participation::Contest {
                                lines.push(
                                    "official entry needs a signed-in AtCoder account — \
                                     sign in with i on the status screen, or rejoin as \
                                     practice/virtual"
                                        .to_string(),
                                );
                            }
                            None
                        };
                        if let Screen::Contest {
                            slug: current,
                            join,
                            ..
                        } = &mut self.screen
                        {
                            if *current == slug {
                                *join = JoinFlow::Done {
                                    lines,
                                    session: None,
                                    retry,
                                };
                            }
                        }
                    }
                }
                self.spawn_call(Call::SessionList);
                if let Some(screen) = navigate {
                    self.push(screen);
                }
            }
            Call::ProblemList { target } => match result {
                Ok(value) => {
                    if let Screen::Problems {
                        session,
                        target: slot,
                        items,
                        state,
                        ..
                    } = &mut self.screen
                    {
                        if session.as_str() == target.session.as_str() {
                            if slot.is_none() {
                                *slot = Some(target);
                            }
                            *items = value;
                            *state = Load::Ready;
                        }
                    }
                }
                Err(err) => {
                    if let Screen::Problems { state, .. } = &mut self.screen {
                        *state = Load::Failed(err.clone());
                    }
                }
            },
            Call::ProblemGet { problem, .. } => match result {
                Ok(value) => {
                    if let Screen::Statement {
                        lines,
                        problem: current,
                        ..
                    } = &mut self.screen
                    {
                        if *current == problem {
                            *lines = legacy_view::statement_lines(&value);
                        }
                    }
                }
                Err(err) => self.note(format!("problem.get failed: {err}")),
            },
            Call::ProblemCopy { problem, .. } => match result {
                Ok(value) => {
                    // The daemon returns the exact payload in `text`;
                    // the clipboard write mirrors `ac problem copy` —
                    // byte-identical, never re-rendered (#239).
                    let text = value["text"].as_str().unwrap_or_default().to_owned();
                    match crate::clipboard::copy(&text) {
                        Ok(()) => {
                            let kind = value["kind"].as_str().unwrap_or("payload");
                            let problem = value["problem"]
                                .as_str()
                                .map_or_else(|| problem.clone(), str::to_string);
                            let url = value["url"].as_str().unwrap_or_default();
                            if kind == "link" && !url.is_empty() {
                                self.note(format!("copied link: {url}"));
                            } else {
                                self.note(format!(
                                    "copied {kind} for {problem} ({} bytes)",
                                    text.len()
                                ));
                            }
                        }
                        Err(err) => self.note(format!("clipboard copy failed: {err}")),
                    }
                }
                Err(err) => self.note(format!("problem.copy failed: {err}")),
            },
            Call::ProblemSamples { .. } => match result {
                Ok(value) => self.note(samples_summary(&value)),
                Err(err) => self.note(format!("problem.samples failed: {err}")),
            },
            Call::EditorResolve { session, dir } => {
                self.editor_resolved(result, &session, &dir);
            }
            Call::SpecGet { target, problem } => {
                if let Screen::Analysis {
                    target: screen_target,
                    problem: screen_problem,
                    spec,
                    error,
                    ..
                } = &mut self.screen
                {
                    if *screen_target == target && *screen_problem == problem {
                        match result {
                            Ok(value) => {
                                *spec = Some(value);
                                *error = None;
                            }
                            Err(err) => {
                                *spec = None;
                                *error = Some(err);
                            }
                        }
                    }
                }
            }
            Call::SpecBuild { target, problem } => {
                // `note`/`spawn_call` need `&mut self`, so the screen
                // borrow ends before they run.
                let mut built = None;
                let mut failed = None;
                if let Screen::Analysis {
                    target: screen_target,
                    problem: screen_problem,
                    building,
                    ..
                } = &mut self.screen
                {
                    if *screen_target == target && *screen_problem == problem {
                        *building = false;
                        match result {
                            Ok(value) => {
                                let counts = format!(
                                    "unparsed={} symbols={} constraints={}",
                                    value["unparsed"].as_u64().unwrap_or(0),
                                    value["symbols"].as_u64().unwrap_or(0),
                                    value["constraints"].as_u64().unwrap_or(0),
                                );
                                built = Some(counts);
                            }
                            Err(err) => failed = Some(err),
                        }
                    }
                }
                if let Some(counts) = built {
                    self.note(format!("spec built ({counts})"));
                    self.spawn_call(Call::SpecGet {
                        target: target.clone(),
                        problem: problem.clone(),
                    });
                }
                if let Some(err) = failed {
                    self.note(format!("spec.build failed: {err}"));
                }
            }
            Call::MaxSolve {
                target, problem, ..
            } => {
                if let Screen::MaxSolve {
                    target: screen_target,
                    problem: screen_problem,
                    phase,
                    ..
                } = &mut self.screen
                {
                    if *screen_target == target
                        && *screen_problem == problem
                        && matches!(phase, MaxPhase::Solving)
                    {
                        match result {
                            Ok(value) => *phase = MaxPhase::Done(value),
                            Err(err) => *phase = MaxPhase::Failed(err),
                        }
                    }
                }
            }
            Call::IoGenerate {
                target,
                problem,
                style,
                ..
            } => {
                if let Screen::IoGenerate {
                    target: screen_target,
                    problem: screen_problem,
                    style_sel,
                    phase,
                    ..
                } = &mut self.screen
                {
                    if *screen_target == target
                        && *screen_problem == problem
                        && io_style_name(*style_sel) == style
                    {
                        match result {
                            Ok(value) => *phase = IoPhase::Ready(value),
                            Err(err) => *phase = IoPhase::Failed(err),
                        }
                    }
                }
            }
            Call::SourceAnalyze { target, problem } => {
                if let Screen::SourceAnalysis {
                    target: screen_target,
                    problem: screen_problem,
                    phase,
                    ..
                } = &mut self.screen
                {
                    if *screen_target == target
                        && *screen_problem == problem
                        && matches!(phase, SourcePhase::Submitting)
                    {
                        match result {
                            Ok(value) => {
                                if let Some(run) = value["run"].as_str().map(str::to_string) {
                                    // The submit reply doubles as the
                                    // first status document; polling
                                    // takes over from the next tick.
                                    *phase = SourcePhase::Running {
                                        run,
                                        status: Some(value),
                                        cancel_requested: false,
                                    };
                                } else {
                                    *phase = SourcePhase::Failed(
                                        "daemon returned no analysis run id".to_string(),
                                    );
                                }
                            }
                            Err(err) => *phase = SourcePhase::Failed(err),
                        }
                    }
                }
            }
            Call::SourceAnalyzeStatus { run } => {
                let Screen::SourceAnalysis { phase, .. } = &mut self.screen else {
                    return;
                };
                // `note` needs `&mut self`, so it is collected and
                // emitted after the screen borrow ends.
                let mut note = None;
                if let SourcePhase::Running {
                    run: current,
                    status,
                    ..
                } = phase
                {
                    if *current == run {
                        match result {
                            Ok(value) => {
                                // Stale-result safety: only a status
                                // document for *this* run may update
                                // the screen — never another run's
                                // report.
                                if value["run"].as_str() == Some(run.as_str()) {
                                    if value["status"]
                                        .as_str()
                                        .is_some_and(legacy_view::source_terminal)
                                    {
                                        // Reports too large for one IPC
                                        // frame arrive via paged
                                        // `source.analyze.report`
                                        // fetches (#265).
                                        if value["report"].is_null()
                                            && value["report_bytes"].as_u64().unwrap_or(0) > 0
                                        {
                                            *phase = SourcePhase::FetchingReport { status: value };
                                        } else {
                                            *phase = SourcePhase::Terminal { status: value };
                                        }
                                    } else {
                                        *status = Some(value);
                                    }
                                }
                            }
                            Err(err) => {
                                if err.contains("unknown analysis run") {
                                    // Daemon restart drops the
                                    // in-memory run registry — polling
                                    // can never succeed.
                                    *phase = SourcePhase::Failed(format!(
                                        "analysis run {run} is gone (the daemon may have \
                                         restarted) — press r to rerun"
                                    ));
                                } else {
                                    note = Some(format!("source.analyze.status failed: {err}"));
                                }
                            }
                        }
                    }
                }
                if let Some(message) = note {
                    self.note(message);
                }
            }
            Call::SourceAnalyzeReport { run } => {
                let Screen::SourceAnalysis { phase, .. } = &mut self.screen else {
                    return;
                };
                if !matches!(phase, SourcePhase::FetchingReport { .. }) {
                    return;
                }
                let SourcePhase::FetchingReport { mut status } =
                    std::mem::replace(phase, SourcePhase::Failed(String::new()))
                else {
                    unreachable!("phase checked above");
                };
                if status["run"].as_str() != Some(run.as_str()) {
                    *phase = SourcePhase::FetchingReport { status };
                    return;
                }
                match result {
                    Ok(report) => {
                        status["report"] = report;
                        *phase = SourcePhase::Terminal { status };
                    }
                    Err(err) => {
                        status["report_error"] = json!(err.clone());
                        *phase = SourcePhase::Terminal { status };
                        self.note(format!("source.analyze.report failed: {err}"));
                    }
                }
            }
            Call::SourceAnalyzeCancel { run } => {
                let Screen::SourceAnalysis { phase, .. } = &mut self.screen else {
                    return;
                };
                let mut note = None;
                if let SourcePhase::Running {
                    run: current,
                    cancel_requested,
                    ..
                } = phase
                {
                    if *current == run {
                        match result {
                            Ok(_) => *cancel_requested = true,
                            Err(err) => {
                                note = Some(format!("source.analyze.cancel failed: {err}"));
                            }
                        }
                    }
                }
                if let Some(message) = note {
                    self.note(message);
                }
            }
            Call::AlgorithmTest { .. } => match result {
                Ok(value) => {
                    if let Screen::Test { phase, .. } = &mut self.screen {
                        *phase = TestPhase::Done(value);
                    }
                }
                Err(err) => {
                    if let Screen::Test { phase, .. } = &mut self.screen {
                        *phase = TestPhase::Failed(err.clone());
                    }
                }
            },
            Call::SubmitResolve { .. } => self.submit_resolved(result),
            Call::SubmitPreview { params } => match result {
                Ok(value) => {
                    let mut pinned = params.clone();
                    pinned["expected_sha256"] = value["submission"]["source"]["sha256"].clone();
                    pinned["expected_byte_length"] =
                        value["submission"]["source"]["byte_length"].clone();
                    if let Screen::Submit { stage, .. } = &mut self.screen {
                        *stage = SubmitStage::Preview {
                            params: pinned,
                            lines: legacy_view::submit_preview_lines(&value),
                        };
                    }
                }
                Err(err) => self.submit_failed(&err),
            },
            Call::SubmitSend { .. } => match result {
                Ok(value) => {
                    if let Screen::Submit { stage, .. } = &mut self.screen {
                        *stage = SubmitStage::Outcome {
                            outcome: value.clone(),
                            status: None,
                        };
                    }
                    if let Some(id) = value["submission"]["id"].as_str() {
                        self.spawn_call(Call::SubmitStatus { id: id.to_string() });
                    }
                }
                Err(err) => self.submit_failed(&err),
            },
            Call::SubmitStatus { id } => match result {
                Ok(value) => match &mut self.screen {
                    Screen::Submit {
                        stage: SubmitStage::Outcome { status, .. },
                        ..
                    }
                    | Screen::HeuristicSubmit {
                        stage: HeuristicSubmitStage::Outcome { status, .. },
                        ..
                    } => {
                        *status = Some(value);
                    }
                    Screen::Submission {
                        id: screen_id,
                        data,
                        error,
                        ..
                    } if *screen_id == id => {
                        *data = Some(value);
                        *error = None;
                    }
                    _ => {}
                },
                Err(err) => {
                    if let Screen::Submission { error, .. } = &mut self.screen {
                        *error = Some(err.clone());
                    } else {
                        self.note(format!("submit.status failed: {err}"));
                    }
                }
            },
            Call::SubmitList { .. } => match result {
                Ok(value) => {
                    if let Screen::Submissions { items, state, .. } = &mut self.screen {
                        *items = value;
                        *state = Load::Ready;
                    }
                }
                Err(err) => {
                    if let Screen::Submissions { state, .. } = &mut self.screen {
                        *state = Load::Failed(err.clone());
                    }
                }
            },
            Call::Experiments { .. } => match result {
                Ok(value) => {
                    if let Screen::Experiments { items, state, .. } = &mut self.screen {
                        *items = value.clone();
                        *state = Load::Ready;
                    }
                    if let Screen::HeuristicHub {
                        experiments, state, ..
                    } = &mut self.screen
                    {
                        *experiments = value;
                        if matches!(state, Load::Loading) {
                            *state = Load::Ready;
                        }
                    }
                }
                Err(err) => {
                    if let Screen::Experiments { state, .. } = &mut self.screen {
                        *state = Load::Failed(err.clone());
                    } else if let Screen::HeuristicHub { state, .. } = &mut self.screen {
                        *state = Load::Failed(err.clone());
                    }
                }
            },
            Call::ToolsetsList { .. } => match result {
                Ok(value) => {
                    if let Screen::HeuristicHub {
                        toolsets, state, ..
                    } = &mut self.screen
                    {
                        *toolsets = value;
                        if matches!(state, Load::Loading) {
                            *state = Load::Ready;
                        }
                    }
                }
                Err(err) => {
                    if let Screen::HeuristicHub { state, .. } = &mut self.screen {
                        *state = Load::Failed(err.clone());
                    } else {
                        self.note(format!("heuristic.toolsets.list failed: {err}"));
                    }
                }
            },
            Call::ToolsetPrepare { .. } => {
                self.toolset_prepare_result(result);
            }
            Call::SeedsList { .. } => match result {
                Ok(value) => {
                    if let Screen::HeuristicSeeds { items, state, .. } = &mut self.screen {
                        *items = value;
                        *state = Load::Ready;
                    }
                }
                Err(err) => {
                    if let Screen::HeuristicSeeds { state, .. } = &mut self.screen {
                        *state = Load::Failed(err.clone());
                    } else {
                        self.note(format!("heuristic.seeds.list failed: {err}"));
                    }
                }
            },
            Call::SeedDefine { toolset, .. } => {
                self.seed_define_result(toolset, result);
            }
            Call::ExperimentDefine { .. } => {
                self.experiment_define_result(result);
            }
            Call::HeuristicManifest { experiment } => {
                self.heuristic_manifest_result(&experiment, result);
            }
            Call::HeuristicSubmit { .. } => {
                self.heuristic_submit_result(result);
            }
            Call::HeuristicSubmissions { .. } => match result {
                Ok(value) => {
                    if let Screen::HeuristicSubmissions { items, state, .. } = &mut self.screen {
                        *items = value;
                        *state = Load::Ready;
                    }
                }
                Err(err) => {
                    if let Screen::HeuristicSubmissions { state, .. } = &mut self.screen {
                        *state = Load::Failed(err.clone());
                    } else {
                        self.note(format!("heuristic.submissions failed: {err}"));
                    }
                }
            },
            Call::EvalStart { .. }
            | Call::EvalStatus { .. }
            | Call::EvalCancel { .. }
            | Call::Compare { .. }
            | Call::Promote { .. }
            | Call::Selection { .. } => {
                self.heuristic_result(&call, result);
            }
        }
    }

    /// `session.get` inside the submit chain: derive the source path
    /// from the session workspace + problem dir, then resolve the
    /// submit target.
    fn submit_session_loaded(&mut self, result: Result<Value, String>) {
        let Screen::Submit { session, dir, .. } = &self.screen else {
            return;
        };
        let session = session.clone();
        let dir = dir.clone();
        match result {
            Ok(record) => {
                let Some(root) = record["workspace_root"].as_str() else {
                    self.submit_fail_stage("session has no workspace_root");
                    return;
                };
                let root = PathBuf::from(root);
                let problem_dir = root.join(&dir);
                match existing_solution_source(&problem_dir) {
                    Some(source) => self.spawn_call(Call::SubmitResolve { session, source }),
                    None => self.submit_fail_stage(format!(
                        "no source file under {} — create src/main.rs first",
                        problem_dir.display()
                    )),
                }
            }
            Err(err) => {
                if let Screen::Submit { stage, .. } = &mut self.screen {
                    *stage = SubmitStage::Failed(submit_stage_error(&err));
                }
            }
        }
    }

    /// `session.resolve_submit` result: wrap the target with the
    /// language/problem overrides into `submit.preview` params.
    fn submit_resolved(&mut self, result: Result<Value, String>) {
        let Screen::Submit { task, .. } = &self.screen else {
            return;
        };
        let task = task.clone();
        match result {
            Ok(value) => {
                let target: SubmitTarget = match serde_json::from_value(value) {
                    Ok(target) => target,
                    Err(err) => {
                        self.submit_fail_stage(format!("cannot decode submit target: {err}"));
                        return;
                    }
                };
                let language = crate::cli::language_for_path(&target.source)
                    .unwrap_or("rust")
                    .to_string();
                let params = serde_json::to_value(proto::SubmitParams {
                    target,
                    language,
                    problem: Some(task),
                    expected_sha256: None,
                    expected_byte_length: None,
                })
                .unwrap_or(Value::Null);
                if let Screen::Submit { stage, .. } = &mut self.screen {
                    *stage = SubmitStage::Previewing;
                }
                self.spawn_call(Call::SubmitPreview { params });
            }
            Err(err) => {
                if let Screen::Submit { stage, .. } = &mut self.screen {
                    *stage = SubmitStage::Failed(submit_stage_error(&err));
                }
            }
        }
    }

    fn submit_failed(&mut self, err: &str) {
        if let Screen::Submit { stage, .. } = &mut self.screen {
            *stage = SubmitStage::Failed(submit_stage_error(err));
        }
    }

    fn submit_fail_stage(&mut self, message: impl Into<String>) {
        if let Screen::Submit { stage, .. } = &mut self.screen {
            *stage = SubmitStage::Failed(message.into());
        }
    }

    /// `session.get` result for the editor flow (#239): locate the
    /// solution file under the session workspace and queue the launch —
    /// the actual editor spawn happens in [`App::run_pending_editor`]
    /// once the terminal is suspended. The file may not exist yet; the
    /// conventional `src/main.rs` path is used so the editor creates it.
    fn editor_resolved(&mut self, result: Result<Value, String>, session: &SessionId, dir: &str) {
        match result {
            Ok(record) => {
                let Some(root) = record["workspace_root"].as_str().map(PathBuf::from) else {
                    self.note(format!(
                        "session {session} has no workspace_root — cannot locate the solution file"
                    ));
                    return;
                };
                let problem_dir = root.join(dir);
                let file = existing_solution_source(&problem_dir)
                    .unwrap_or_else(|| problem_dir.join("src").join("main.rs"));
                self.editor_request = Some(file);
            }
            Err(err) => self.note(format!("cannot resolve workspace for {session}: {err}")),
        }
    }

    /// Heuristic calls share one result path: successes update the
    /// experiment screen and queue a status refresh; failures surface
    /// as a notice. `heuristic.selection` additionally feeds the
    /// submit-preview stage of [`Screen::HeuristicSubmit`].
    fn heuristic_result(&mut self, call: &Call, result: Result<Value, String>) {
        let experiment = match &call {
            Call::EvalStart { experiment, .. }
            | Call::EvalStatus { experiment }
            | Call::EvalCancel { experiment }
            | Call::Compare { experiment }
            | Call::Promote { experiment, .. }
            | Call::Selection { experiment } => experiment.clone(),
            _ => return,
        };
        match result {
            Ok(value) => {
                if matches!(call, Call::Selection { .. }) {
                    self.preview_part(&experiment, PreviewPart::Selection(Ok(value.clone())));
                }
                if let Screen::Experiment {
                    id,
                    eval_status,
                    compare,
                    notice,
                    record,
                    ..
                } = &mut self.screen
                {
                    if *id == experiment {
                        match call {
                            Call::EvalStatus { .. } => *eval_status = Some(value),
                            Call::Compare { .. } => *compare = Some(value),
                            Call::Promote { .. } => {
                                if let Some(candidate) = value["candidate"].as_str() {
                                    if let Some(record) = record.as_mut() {
                                        record["promoted_candidate"] = json!(candidate);
                                    }
                                }
                                *notice = Some(format!(
                                    "promoted {}",
                                    value["candidate"].as_str().unwrap_or("?")
                                ));
                            }
                            Call::Selection { .. } => {
                                if let Some(candidate) = value["candidate"].as_str() {
                                    if let Some(record) = record.as_mut() {
                                        if !candidate.is_empty() {
                                            record["promoted_candidate"] = json!(candidate);
                                        }
                                    }
                                }
                            }
                            Call::EvalStart { .. } => {
                                *notice = Some(format!(
                                    "eval started ({})",
                                    value["status"].as_str().unwrap_or("running")
                                ));
                            }
                            Call::EvalCancel { .. } => {
                                *notice = Some("eval cancel requested".to_string());
                            }
                            _ => {}
                        }
                    }
                }
                // After mutating actions, refresh progress once.
                if matches!(
                    call,
                    Call::EvalStart { .. } | Call::EvalCancel { .. } | Call::Promote { .. }
                ) {
                    self.spawn_call(Call::EvalStatus { experiment });
                }
            }
            Err(err) => {
                if matches!(call, Call::Selection { .. }) {
                    self.preview_part(&experiment, PreviewPart::Selection(Err(err.clone())));
                }
                if let Screen::Experiment { notice, .. } = &mut self.screen {
                    *notice = Some(err);
                } else {
                    self.note(err);
                }
            }
        }
    }

    /// `session.resolve` result for the Problems screen.
    fn session_resolved(&mut self, session: &SessionId, result: Result<Value, String>) {
        match result {
            Ok(value) => {
                let target: ResolvedTarget = match serde_json::from_value(value) {
                    Ok(target) => target,
                    Err(err) => {
                        self.note(format!("cannot decode target: {err}"));
                        return;
                    }
                };
                self.targets
                    .insert(session.as_str().to_string(), target.clone());
                if let Screen::Problems {
                    session: screen_session,
                    target: slot,
                    state,
                    ..
                } = &mut self.screen
                {
                    if *screen_session == *session && slot.is_none() {
                        *slot = Some(target.clone());
                        *state = Load::Loading;
                        self.spawn_call(Call::ProblemList { target });
                    }
                }
            }
            Err(err) => {
                if let Screen::Problems { state, .. } = &mut self.screen {
                    *state = Load::Failed(err.clone());
                }
            }
        }
    }

    /// `session.get` result for the heuristic hub (#240): store the
    /// session document, mark the screen ready, then scope the
    /// toolset list to the session's contest binding (all toolsets
    /// when the session has none).
    fn hub_session_loaded(&mut self, id: &SessionId, result: Result<Value, String>) {
        match result {
            Ok(value) => {
                let mut contest = None;
                let mut matched = false;
                if let Screen::HeuristicHub {
                    session,
                    detail,
                    state,
                    ..
                } = &mut self.screen
                {
                    if *session == *id {
                        matched = true;
                        contest = value["contest"]["slug"].as_str().map(str::to_string);
                        *detail = Some(value);
                        *state = Load::Ready;
                    }
                }
                if matched {
                    self.spawn_call(Call::ToolsetsList { contest });
                }
            }
            Err(err) => {
                if let Screen::HeuristicHub { state, .. } = &mut self.screen {
                    *state = Load::Failed(err.clone());
                } else {
                    self.note(format!("session.get failed: {err}"));
                }
            }
        }
    }

    /// `heuristic.toolsets.prepare` result: the form shows the
    /// prepared toolset summary; the hub picks it up on re-entry.
    fn toolset_prepare_result(&mut self, result: Result<Value, String>) {
        match result {
            Ok(value) => {
                let lines = legacy_view::toolset_prepare_lines(&value);
                if let Screen::ToolsetPrepare { phase, .. } = &mut self.screen {
                    *phase = FormPhase::Done(lines.clone());
                }
                self.note(format!(
                    "toolset {} ready",
                    value["toolset"]["id"].as_str().unwrap_or("?")
                ));
            }
            Err(err) => {
                if let Screen::ToolsetPrepare { phase, .. } = &mut self.screen {
                    *phase = FormPhase::Failed(err);
                } else {
                    self.note(format!("heuristic.toolsets.prepare failed: {err}"));
                }
            }
        }
    }

    /// `heuristic.seeds.define` result: the form shows the persisted
    /// seed set; a successful define also refreshes the seeds list so
    /// the previous screen is current when the user pops back.
    fn seed_define_result(&mut self, toolset: String, result: Result<Value, String>) {
        match result {
            Ok(value) => {
                let lines = legacy_view::seed_define_lines(&value);
                if let Screen::SeedDefine { phase, .. } = &mut self.screen {
                    *phase = FormPhase::Done(lines);
                }
                self.spawn_call(Call::SeedsList { toolset });
            }
            Err(err) => {
                if let Screen::SeedDefine { phase, .. } = &mut self.screen {
                    *phase = FormPhase::Failed(err);
                } else {
                    self.note(format!("heuristic.seeds.define failed: {err}"));
                }
            }
        }
    }

    /// `heuristic.experiments.define` result: the form shows the
    /// defined experiment summary and remembers its id so `Enter`
    /// opens the experiment screen.
    fn experiment_define_result(&mut self, result: Result<Value, String>) {
        match result {
            Ok(value) => {
                let lines = legacy_view::experiment_define_lines(&value);
                let defined = value["experiment"]["id"].as_str().map(str::to_string);
                if let Screen::ExperimentDefine {
                    phase,
                    defined: slot,
                    ..
                } = &mut self.screen
                {
                    *phase = FormPhase::Done(lines);
                    slot.clone_from(&defined);
                }
                self.note(format!(
                    "experiment {} defined",
                    defined.as_deref().unwrap_or("?")
                ));
            }
            Err(err) => {
                if let Screen::ExperimentDefine { phase, .. } = &mut self.screen {
                    *phase = FormPhase::Failed(err);
                } else {
                    self.note(format!("heuristic.experiments.define failed: {err}"));
                }
            }
        }
    }

    /// `session.resolve` result inside the heuristic submit flow:
    /// store the target and fetch the selection + manifest documents
    /// that build the preview.
    fn heuristic_resolve_result(&mut self, session: &SessionId, result: Result<Value, String>) {
        let Screen::HeuristicSubmit { experiment, .. } = &self.screen else {
            return;
        };
        let experiment = experiment.clone();
        match result {
            Ok(value) => {
                let target: ResolvedTarget = match serde_json::from_value(value) {
                    Ok(target) => target,
                    Err(err) => {
                        self.heuristic_submit_stage(HeuristicSubmitStage::Failed(format!(
                            "cannot decode target: {err}"
                        )));
                        return;
                    }
                };
                self.targets
                    .insert(session.as_str().to_string(), target.clone());
                if let Screen::HeuristicSubmit { stage, .. } = &mut self.screen {
                    *stage = HeuristicSubmitStage::Previewing {
                        target,
                        selection: None,
                        manifest: None,
                        notes: Vec::new(),
                        selection_done: false,
                        manifest_done: false,
                    };
                }
                self.spawn_call(Call::Selection {
                    experiment: experiment.clone(),
                });
                self.spawn_call(Call::HeuristicManifest {
                    experiment: experiment.clone(),
                });
            }
            Err(err) => {
                self.heuristic_submit_stage(HeuristicSubmitStage::Failed(submit_stage_error(&err)));
            }
        }
    }

    /// One preview part (`heuristic.selection` or `heuristic.manifest`)
    /// for the submit flow. Once both settled the confirm preview is
    /// built; part failures become warning lines, not dead ends.
    fn preview_part(&mut self, experiment: &str, part: PreviewPart) {
        enum Settled {
            No,
            Yes {
                target: ResolvedTarget,
                selection: Option<Value>,
                manifest: Option<Value>,
                notes: Vec<String>,
            },
        }
        let mut settled = Settled::No;
        if let Screen::HeuristicSubmit {
            experiment: screen_exp,
            stage,
            ..
        } = &mut self.screen
        {
            if *screen_exp == experiment {
                if let HeuristicSubmitStage::Previewing {
                    target,
                    selection,
                    manifest,
                    notes,
                    selection_done,
                    manifest_done,
                } = stage
                {
                    match part {
                        PreviewPart::Selection(result) => {
                            *selection_done = true;
                            match result {
                                Ok(value) => *selection = Some(value),
                                Err(err) => notes.push(format!("selection unavailable: {err}")),
                            }
                        }
                        PreviewPart::Manifest(result) => {
                            *manifest_done = true;
                            match result {
                                Ok(value) => *manifest = Some(value),
                                Err(err) => notes.push(format!("manifest unavailable: {err}")),
                            }
                        }
                    }
                    if *selection_done && *manifest_done {
                        settled = Settled::Yes {
                            target: target.clone(),
                            selection: selection.clone(),
                            manifest: manifest.clone(),
                            notes: notes.clone(),
                        };
                    }
                }
            }
        }
        let Settled::Yes {
            target,
            selection,
            manifest,
            notes,
        } = settled
        else {
            return;
        };
        // Re-read the submit parameters outside the stage borrow.
        let (candidate, language) = match &self.screen {
            Screen::HeuristicSubmit {
                candidate,
                language,
                ..
            } => (candidate.clone(), *language),
            _ => return,
        };
        let language = SUBMIT_LANGUAGES[language.min(SUBMIT_LANGUAGES.len() - 1)].to_string();
        let lines = legacy_view::heuristic_submit_lines(
            experiment,
            &target,
            selection.as_ref(),
            manifest.as_ref(),
            &notes,
            &language,
        );
        self.heuristic_submit_stage(HeuristicSubmitStage::Preview {
            target,
            experiment: experiment.to_string(),
            candidate,
            language,
            lines,
        });
    }

    /// `heuristic.manifest` result routed into [`Self::preview_part`].
    fn heuristic_manifest_result(&mut self, experiment: &str, result: Result<Value, String>) {
        self.preview_part(experiment, PreviewPart::Manifest(result));
    }

    fn heuristic_submit_stage(&mut self, stage: HeuristicSubmitStage) {
        if let Screen::HeuristicSubmit { stage: slot, .. } = &mut self.screen {
            *slot = stage;
        }
    }

    /// `heuristic.submit` result: the outcome carries the submission
    /// record; `submit.status` polling takes over for result tracking.
    fn heuristic_submit_result(&mut self, result: Result<Value, String>) {
        match result {
            Ok(value) => {
                self.heuristic_submit_stage(HeuristicSubmitStage::Outcome {
                    outcome: value.clone(),
                    status: None,
                });
                if let Some(id) = value["submission"]["id"].as_str() {
                    self.spawn_call(Call::SubmitStatus { id: id.to_string() });
                }
            }
            Err(err) => {
                self.heuristic_submit_stage(HeuristicSubmitStage::Failed(submit_stage_error(&err)));
            }
        }
    }

    // ------------------------------------------------------------------
    // Key handling
    // ------------------------------------------------------------------

    fn handle_key(&mut self, key: KeyEvent) {
        self.dirty = true;
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        // While a text buffer has focus every printable key — `q`
        // included — is text input, not a command.
        let typing = matches!(
            &self.screen,
            Screen::MaxSolve {
                phase: MaxPhase::Editing,
                ..
            } | Screen::ContestLookup { .. }
        ) || matches!(
            &self.screen,
            Screen::Contests {
                filtering: true,
                ..
            }
        ) || matches!(
            &self.screen,
            Screen::Contest {
                join: JoinFlow::Setup(draft),
                ..
            } if draft.editing_path
        ) || matches!(
            &self.screen,
            Screen::AuthImport {
                phase: AuthImportPhase::Editing,
                ..
            }
        );
        if !typing && quit_key(&key) {
            self.quit = true;
            return;
        }
        match key_action(
            &mut self.screen,
            self.auth.as_ref(),
            self.ping.as_ref(),
            self.session_count,
            key,
        ) {
            Nav::None => {}
            Nav::Push(screen) => self.push(screen),
            Nav::Pop => self.pop(),
            Nav::PopCall(call) => {
                self.pop();
                self.spawn_call(call);
            }
            Nav::Call(call) => self.spawn_call(call),
            Nav::Calls(calls) => {
                for call in calls {
                    self.spawn_call(call);
                }
            }
            Nav::Refresh => self.screen_entered(),
            Nav::EnsureTarget(session) => self.ensure_target(&session),
        }
    }
}

/// Maps a key press to screen-state mutations (applied in place)
/// plus at most one deferred [`Nav`] action.
///
/// A free function rather than an [`App`] method so the whole keymap
/// is unit-testable without a live daemon [`Client`]; `auth`, `ping`,
/// and `session_count` are the only app state the keymap reads.
#[allow(clippy::too_many_lines)]
fn key_action(
    screen: &mut Screen,
    auth: Option<&Value>,
    ping: Option<&Value>,
    session_count: usize,
    key: KeyEvent,
) -> Nav {
    match screen {
        Screen::Home { sel, .. } => {
            let len = HOME_ACTIONS;
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    *sel = sel.saturating_sub(1);
                    Nav::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *sel = (*sel + 1).min(len.saturating_sub(1));
                    Nav::None
                }
                KeyCode::Enter => home_action(*sel, auth, ping, session_count),
                KeyCode::Char('c') => home_action(0, auth, ping, session_count),
                KeyCode::Char('u') => home_action(1, auth, ping, session_count),
                KeyCode::Char('r') => home_action(2, auth, ping, session_count),
                KeyCode::Char('i') => home_action(3, auth, ping, session_count),
                KeyCode::Char('h') => home_action(4, auth, ping, session_count),
                KeyCode::Char('a') => home_action(5, auth, ping, session_count),
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            }
        }
        Screen::Sessions { items, sel, .. } => match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                *sel = sel.saturating_sub(1);
                Nav::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *sel = (*sel + 1).min(
                    items["sessions"]
                        .as_array()
                        .map_or(0, Vec::len)
                        .saturating_sub(1),
                );
                Nav::None
            }
            KeyCode::Enter => session_id_at(items, *sel).map_or(Nav::None, |id| {
                Nav::Push(Screen::Problems {
                    session: id,
                    target: None,
                    items: Value::Null,
                    sel: 0,
                    state: Load::Loading,
                })
            }),
            KeyCode::Char('c') => Nav::Push(contests_screen()),
            KeyCode::Char('h') => Nav::Push(Screen::Experiments {
                session: None,
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            }),
            KeyCode::Char('a') => Nav::Push(Screen::HeuristicSessions {
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            }),
            KeyCode::Char('i') => Nav::Push(Screen::Status {
                auth: auth.cloned(),
                ping: ping.cloned(),
                sessions: session_count,
                error: None,
            }),
            KeyCode::Char('r') => Nav::Call(Call::SessionList),
            KeyCode::Esc => Nav::Pop,
            _ => Nav::None,
        },
        Screen::Contests {
            items,
            sel,
            filter,
            filtering,
            ..
        } => {
            if *filtering {
                match key.code {
                    KeyCode::Char(c)
                        if !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        if filter.len() < 128 {
                            filter.push(c);
                        }
                        *sel = 0;
                        Nav::None
                    }
                    KeyCode::Backspace => {
                        filter.pop();
                        *sel = 0;
                        Nav::None
                    }
                    KeyCode::Up => {
                        *sel = sel.saturating_sub(1);
                        Nav::None
                    }
                    KeyCode::Down => {
                        let len = filtered_contest_len(items, filter);
                        *sel = (*sel + 1).min(len.saturating_sub(1));
                        Nav::None
                    }
                    KeyCode::Enter => {
                        contest_slug_at(items, *sel, filter).map_or(Nav::None, |slug| {
                            Nav::Push(Screen::Contest {
                                slug,
                                detail: None,
                                join: JoinFlow::Idle,
                            })
                        })
                    }
                    KeyCode::Esc => {
                        *filtering = false;
                        Nav::None
                    }
                    _ => Nav::None,
                }
            } else {
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        *sel = sel.saturating_sub(1);
                        Nav::None
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        let len = filtered_contest_len(items, filter);
                        *sel = (*sel + 1).min(len.saturating_sub(1));
                        Nav::None
                    }
                    KeyCode::Enter => {
                        contest_slug_at(items, *sel, filter).map_or(Nav::None, |slug| {
                            Nav::Push(Screen::Contest {
                                slug,
                                detail: None,
                                join: JoinFlow::Idle,
                            })
                        })
                    }
                    KeyCode::Char('/') => {
                        *filtering = true;
                        Nav::None
                    }
                    KeyCode::Char('r') => Nav::Call(Call::ContestList),
                    KeyCode::Esc => Nav::Pop,
                    _ => Nav::None,
                }
            }
        }
        Screen::ContestLookup { input, error } => match key.code {
            KeyCode::Enter => {
                let trimmed = input.trim();
                if trimmed.is_empty() {
                    *error = Some("enter a contest slug or URL".to_string());
                    Nav::None
                } else {
                    match crate::cli::contest_slug_arg(trimmed) {
                        Ok(slug) if !slug.contains('/') => Nav::Push(Screen::Contest {
                            slug,
                            detail: None,
                            join: JoinFlow::Idle,
                        }),
                        Ok(_) => {
                            *error = Some(format!("invalid contest slug `{trimmed}`"));
                            Nav::None
                        }
                        Err(err) => {
                            *error = Some(err.to_string());
                            Nav::None
                        }
                    }
                }
            }
            KeyCode::Backspace => {
                input.pop();
                *error = None;
                Nav::None
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if input.len() < 256 {
                    input.push(c);
                }
                *error = None;
                Nav::None
            }
            KeyCode::Esc => Nav::Pop,
            _ => Nav::None,
        },
        Screen::Contest { slug, detail, join } => match join {
            JoinFlow::Idle => match key.code {
                KeyCode::Char('j') => {
                    *join = JoinFlow::Setup(JoinDraft::default());
                    Nav::None
                }
                KeyCode::Char('r') => Nav::Refresh,
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
            JoinFlow::Setup(draft) if draft.editing_path => match key.code {
                // `e` stays typable: paths routinely contain it, so only
                // Enter/Esc end the edit (#252 — `e` used to swallow the
                // rest of the path as commands).
                KeyCode::Enter | KeyCode::Esc => {
                    draft.editing_path = false;
                    Nav::None
                }
                KeyCode::Backspace => {
                    draft.path.pop();
                    Nav::None
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    if draft.path.len() < 512 {
                        draft.path.push(c);
                    }
                    Nav::None
                }
                _ => Nav::None,
            },
            JoinFlow::Setup(draft) => {
                let divisions = offered_divisions(detail.as_ref());
                match key.code {
                    KeyCode::Char('p') => {
                        let pos = JOIN_PARTICIPATIONS
                            .iter()
                            .position(|p| *p == draft.participation)
                            .unwrap_or(0);
                        draft.participation =
                            JOIN_PARTICIPATIONS[(pos + 1) % JOIN_PARTICIPATIONS.len()];
                        draft.error = None;
                        Nav::None
                    }
                    KeyCode::Char('d') if !divisions.is_empty() => {
                        // Cycle auto → each offered division → auto.
                        let options = division_options(&divisions);
                        let pos = options
                            .iter()
                            .position(|d| *d == draft.division)
                            .unwrap_or(0);
                        draft.division = options[(pos + 1) % options.len()];
                        draft.error = None;
                        Nav::None
                    }
                    KeyCode::Char('w') => {
                        draft.workspace = match draft.workspace {
                            WorkspacePick::Generate => WorkspacePick::Adopt,
                            WorkspacePick::Adopt => WorkspacePick::Generate,
                        };
                        draft.editing_path =
                            draft.workspace == WorkspacePick::Adopt && draft.path.is_empty();
                        draft.error = None;
                        Nav::None
                    }
                    KeyCode::Char('e') if draft.workspace == WorkspacePick::Adopt => {
                        draft.editing_path = true;
                        Nav::None
                    }
                    KeyCode::Enter | KeyCode::Char('y') => {
                        match join_draft_ready(draft) {
                            Ok(()) => {
                                let confirm = draft.clone();
                                *join = JoinFlow::Confirm(confirm);
                            }
                            Err(err) => draft.error = Some(err),
                        }
                        Nav::None
                    }
                    KeyCode::Char('n') | KeyCode::Esc => {
                        *join = JoinFlow::Idle;
                        Nav::None
                    }
                    KeyCode::Char('r') => Nav::Refresh,
                    _ => Nav::None,
                }
            }
            JoinFlow::Confirm(draft) => match key.code {
                KeyCode::Enter | KeyCode::Char('y') => {
                    let workspace = match draft.workspace {
                        WorkspacePick::Generate => None,
                        WorkspacePick::Adopt => {
                            let path = draft.path.trim();
                            match std::path::absolute(path) {
                                Ok(path) => Some(path),
                                Err(err) => {
                                    draft.error =
                                        Some(format!("cannot resolve workspace path: {err}"));
                                    return Nav::None;
                                }
                            }
                        }
                    };
                    let call = Call::ContestJoin {
                        slug: slug.clone(),
                        participation: draft.participation,
                        division: draft.division,
                        workspace,
                    };
                    *join = JoinFlow::Joining;
                    Nav::Call(call)
                }
                KeyCode::Char('n') | KeyCode::Esc => {
                    let setup = draft.clone();
                    *join = JoinFlow::Setup(setup);
                    Nav::None
                }
                _ => Nav::None,
            },
            // The call cannot be cancelled; leaving just hides the
            // result — the session is still created daemon-side.
            JoinFlow::Joining => match key.code {
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
            JoinFlow::Done { session, retry, .. } => match key.code {
                KeyCode::Enter => session.clone().map_or(Nav::None, |session| {
                    Nav::Push(Screen::Problems {
                        session,
                        target: None,
                        items: Value::Null,
                        sel: 0,
                        state: Load::Loading,
                    })
                }),
                // Auth-required join failure: in-TUI credential import
                // with this join as the post-import retry (#252).
                KeyCode::Char('i') => retry.clone().map_or(Nav::None, |call| {
                    Nav::Push(Screen::AuthImport {
                        input: String::new(),
                        error: None,
                        phase: AuthImportPhase::BrowserPrompt,
                        retry: Some(call),
                    })
                }),
                KeyCode::Char('j') => {
                    *join = JoinFlow::Setup(JoinDraft::default());
                    Nav::None
                }
                KeyCode::Char('r') => Nav::Refresh,
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
        },
        Screen::Problems {
            session,
            target,
            items,
            sel,
            state,
        } => match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                *sel = sel.saturating_sub(1);
                Nav::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *sel = (*sel + 1).min(
                    items["problems"]
                        .as_array()
                        .map_or(0, Vec::len)
                        .saturating_sub(1),
                );
                Nav::None
            }
            KeyCode::Enter => match (target.clone(), problem_at(items, *sel)) {
                (Some(target), Some((task, dir))) => Nav::Push(Screen::Statement {
                    session: session.clone(),
                    target,
                    problem: task,
                    dir,
                    lines: Vec::new(),
                    scroll: 0,
                }),
                _ => Nav::None,
            },
            KeyCode::Char('t') => match (target.clone(), problem_at(items, *sel)) {
                (Some(target), Some((_, dir))) => Nav::Push(Screen::Test {
                    target,
                    problem: Some(dir),
                    phase: TestPhase::Running,
                    case_sel: 0,
                }),
                _ => Nav::None,
            },
            KeyCode::Char('u') => problem_at(items, *sel).map_or(Nav::None, |(task, dir)| {
                Nav::Push(Screen::Submit {
                    session: session.clone(),
                    task,
                    dir,
                    stage: SubmitStage::Resolving,
                })
            }),
            // `e` resolves the workspace root, then suspends the TUI
            // for the external editor (#239).
            KeyCode::Char('e') => problem_at(items, *sel).map_or(Nav::None, |(_, dir)| {
                Nav::Call(Call::EditorResolve {
                    session: session.clone(),
                    dir,
                })
            }),
            KeyCode::Char('c') => match (target.clone(), problem_at(items, *sel)) {
                (Some(target), Some((task, _))) => Nav::Push(Screen::Copy {
                    target,
                    problem: task,
                    sel: 0,
                }),
                _ => Nav::None,
            },
            // `g` persists official samples for every problem in the
            // session (`problem.samples --all`).
            KeyCode::Char('g') => target.clone().map_or(Nav::None, |target| {
                Nav::Call(Call::ProblemSamples {
                    target,
                    problem: None,
                    all: true,
                })
            }),
            KeyCode::Char('l') => target.clone().map_or(Nav::None, |target| {
                Nav::Push(Screen::Submissions {
                    target,
                    items: Value::Null,
                    sel: 0,
                    state: Load::Loading,
                })
            }),
            KeyCode::Char('a') => match (target.clone(), problem_at(items, *sel)) {
                (Some(target), Some((_, dir))) => Nav::Push(Screen::Analysis {
                    target,
                    problem: dir,
                    spec: None,
                    error: None,
                    building: false,
                    scroll: 0,
                }),
                _ => Nav::None,
            },
            KeyCode::Char('s') => match (target.clone(), problem_at(items, *sel)) {
                (Some(target), Some((_, dir))) => Nav::Push(Screen::SourceAnalysis {
                    target,
                    problem: dir,
                    phase: SourcePhase::Idle,
                    scroll: 0,
                    bounds: BoundsView::default(),
                }),
                _ => Nav::None,
            },
            KeyCode::Char('r') => {
                *state = Load::Loading;
                Nav::EnsureTarget(session.clone())
            }
            KeyCode::Esc => Nav::Pop,
            _ => Nav::None,
        },
        Screen::Statement {
            session,
            target,
            problem,
            dir,
            scroll,
            ..
        } => match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                *scroll = scroll.saturating_sub(1);
                Nav::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *scroll = scroll.saturating_add(1);
                Nav::None
            }
            KeyCode::PageUp => {
                *scroll = scroll.saturating_sub(10);
                Nav::None
            }
            KeyCode::PageDown => {
                *scroll = scroll.saturating_add(10);
                Nav::None
            }
            KeyCode::Char('t') => Nav::Push(Screen::Test {
                target: target.clone(),
                problem: Some(dir.clone()),
                phase: TestPhase::Running,
                case_sel: 0,
            }),
            KeyCode::Char('u') => Nav::Push(Screen::Submit {
                session: session.clone(),
                task: problem.clone(),
                dir: dir.clone(),
                stage: SubmitStage::Resolving,
            }),
            KeyCode::Char('e') => Nav::Call(Call::EditorResolve {
                session: session.clone(),
                dir: dir.clone(),
            }),
            KeyCode::Char('c') => Nav::Push(Screen::Copy {
                target: target.clone(),
                problem: problem.clone(),
                sel: 0,
            }),
            KeyCode::Char('g') => Nav::Call(Call::ProblemSamples {
                target: target.clone(),
                problem: None,
                all: true,
            }),
            KeyCode::Char('a') => Nav::Push(Screen::Analysis {
                target: target.clone(),
                problem: dir.clone(),
                spec: None,
                error: None,
                building: false,
                scroll: 0,
            }),
            KeyCode::Char('s') => Nav::Push(Screen::SourceAnalysis {
                target: target.clone(),
                problem: dir.clone(),
                phase: SourcePhase::Idle,
                scroll: 0,
                bounds: BoundsView::default(),
            }),
            KeyCode::Char('r') => Nav::Call(Call::ProblemGet {
                target: target.clone(),
                problem: problem.clone(),
            }),
            KeyCode::Esc => Nav::Pop,
            _ => Nav::None,
        },
        Screen::Copy {
            target,
            problem,
            sel,
        } => match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                *sel = sel.saturating_sub(1);
                Nav::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *sel = (*sel + 1).min(COPY_KINDS.len().saturating_sub(1));
                Nav::None
            }
            KeyCode::Enter => Nav::Call(Call::ProblemCopy {
                target: target.clone(),
                problem: problem.clone(),
                kind: COPY_KINDS[(*sel).min(COPY_KINDS.len() - 1)],
            }),
            KeyCode::Esc => Nav::Pop,
            _ => Nav::None,
        },
        Screen::Analysis {
            target,
            problem,
            error,
            building,
            scroll,
            ..
        } => match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                *scroll = scroll.saturating_sub(1);
                Nav::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *scroll = scroll.saturating_add(1);
                Nav::None
            }
            KeyCode::PageUp => {
                *scroll = scroll.saturating_sub(10);
                Nav::None
            }
            KeyCode::PageDown => {
                *scroll = scroll.saturating_add(10);
                Nav::None
            }
            KeyCode::Char('b') if !*building => {
                *building = true;
                Nav::Call(Call::SpecBuild {
                    target: target.clone(),
                    problem: problem.clone(),
                })
            }
            KeyCode::Char('r') => {
                *error = None;
                Nav::Call(Call::SpecGet {
                    target: target.clone(),
                    problem: problem.clone(),
                })
            }
            KeyCode::Char('m') => Nav::Push(Screen::MaxSolve {
                target: target.clone(),
                problem: problem.clone(),
                cost: String::new(),
                phase: MaxPhase::Editing,
                scroll: 0,
            }),
            KeyCode::Char('i') => Nav::Push(Screen::IoGenerate {
                target: target.clone(),
                problem: problem.clone(),
                style_sel: 0,
                phase: IoPhase::Previewing,
                scroll: 0,
            }),
            KeyCode::Char('s') => Nav::Push(Screen::SourceAnalysis {
                target: target.clone(),
                problem: problem.clone(),
                phase: SourcePhase::Idle,
                scroll: 0,
                bounds: BoundsView::default(),
            }),
            KeyCode::Esc => Nav::Pop,
            _ => Nav::None,
        },
        Screen::SourceAnalysis {
            target,
            problem,
            phase,
            scroll,
            bounds,
        } => {
            // A finished report hands keys to the bounds browser (#242):
            // the summary table owns selection/filter/sort and the
            // detail pane owns PgUp/PgDn — document scroll does not
            // apply in this phase.
            if matches!(
                phase,
                SourcePhase::Terminal { status }
                    if status["status"].as_str() == Some("finished")
                        && status["report"].is_object()
            ) {
                return source_finished_key(&key, phase, bounds, target, problem);
            }
            // Scroll keys apply to every settled view; `s`/`r` submit a
            // fresh run from any non-running phase, `x` cancels the
            // tracked run while it is in flight.
            let scroll_action = |scroll: &mut u16, key: &KeyEvent| match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    *scroll = scroll.saturating_sub(1);
                    Nav::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *scroll = scroll.saturating_add(1);
                    Nav::None
                }
                KeyCode::PageUp => {
                    *scroll = scroll.saturating_sub(10);
                    Nav::None
                }
                KeyCode::PageDown => {
                    *scroll = scroll.saturating_add(10);
                    Nav::None
                }
                _ => Nav::None,
            };
            let scrolled = scroll_action(scroll, &key);
            if !matches!(scrolled, Nav::None) {
                return scrolled;
            }
            match phase {
                SourcePhase::Running {
                    run,
                    cancel_requested,
                    ..
                } => match key.code {
                    KeyCode::Char('x') if !*cancel_requested => {
                        Nav::Call(Call::SourceAnalyzeCancel { run: run.clone() })
                    }
                    KeyCode::Esc => Nav::Pop,
                    _ => Nav::None,
                },
                SourcePhase::Submitting => match key.code {
                    KeyCode::Esc => Nav::Pop,
                    _ => Nav::None,
                },
                _ => match key.code {
                    KeyCode::Char('s' | 'r') => {
                        *phase = SourcePhase::Submitting;
                        Nav::Call(Call::SourceAnalyze {
                            target: target.clone(),
                            problem: problem.clone(),
                        })
                    }
                    KeyCode::Esc => Nav::Pop,
                    _ => Nav::None,
                },
            }
        }
        Screen::MaxSolve {
            target,
            problem,
            cost,
            phase,
            scroll,
        } => match phase {
            MaxPhase::Editing => match key.code {
                KeyCode::Enter => {
                    if cost.trim().is_empty() {
                        Nav::None
                    } else {
                        *phase = MaxPhase::Solving;
                        Nav::Call(Call::MaxSolve {
                            target: target.clone(),
                            problem: problem.clone(),
                            cost: cost.clone(),
                        })
                    }
                }
                KeyCode::Backspace => {
                    cost.pop();
                    Nav::None
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    if cost.len() < 512 {
                        cost.push(c);
                    }
                    Nav::None
                }
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
            MaxPhase::Solving => match key.code {
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
            MaxPhase::Done(_) | MaxPhase::Failed(_) => match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    *scroll = scroll.saturating_sub(1);
                    Nav::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *scroll = scroll.saturating_add(1);
                    Nav::None
                }
                KeyCode::PageUp => {
                    *scroll = scroll.saturating_sub(10);
                    Nav::None
                }
                KeyCode::PageDown => {
                    *scroll = scroll.saturating_add(10);
                    Nav::None
                }
                KeyCode::Char('e') => {
                    *phase = MaxPhase::Editing;
                    Nav::None
                }
                KeyCode::Char('r') if !cost.trim().is_empty() => {
                    *phase = MaxPhase::Solving;
                    Nav::Call(Call::MaxSolve {
                        target: target.clone(),
                        problem: problem.clone(),
                        cost: cost.clone(),
                    })
                }
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
        },
        Screen::IoGenerate {
            target,
            problem,
            style_sel,
            phase,
            scroll,
        } => {
            let preview = |phase: &mut IoPhase, style_sel: usize| {
                *phase = IoPhase::Previewing;
                Nav::Call(Call::IoGenerate {
                    target: target.clone(),
                    problem: problem.clone(),
                    style: io_style_name(style_sel).to_string(),
                    write: false,
                })
            };
            match key.code {
                KeyCode::Tab => {
                    *style_sel = (*style_sel + 1) % IO_STYLES.len();
                    preview(phase, *style_sel)
                }
                KeyCode::BackTab => {
                    *style_sel = (*style_sel + IO_STYLES.len() - 1) % IO_STYLES.len();
                    preview(phase, *style_sel)
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    *scroll = scroll.saturating_sub(1);
                    Nav::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *scroll = scroll.saturating_add(1);
                    Nav::None
                }
                KeyCode::PageUp => {
                    *scroll = scroll.saturating_sub(10);
                    Nav::None
                }
                KeyCode::PageDown => {
                    *scroll = scroll.saturating_add(10);
                    Nav::None
                }
                KeyCode::Char('w') => {
                    *phase = IoPhase::Previewing;
                    Nav::Call(Call::IoGenerate {
                        target: target.clone(),
                        problem: problem.clone(),
                        style: io_style_name(*style_sel).to_string(),
                        write: true,
                    })
                }
                KeyCode::Char('r') => preview(phase, *style_sel),
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            }
        }
        Screen::Test {
            target,
            problem,
            phase,
            case_sel,
            ..
        } => match key.code {
            KeyCode::Char('r') => {
                *phase = TestPhase::Running;
                *case_sel = 0;
                Nav::Call(Call::AlgorithmTest {
                    target: target.clone(),
                    problem: problem.clone(),
                })
            }
            KeyCode::Up | KeyCode::Char('k') if matches!(phase, TestPhase::Done(_)) => {
                *case_sel = case_sel.saturating_sub(1);
                Nav::None
            }
            KeyCode::Down | KeyCode::Char('j') if matches!(phase, TestPhase::Done(_)) => {
                if let TestPhase::Done(report) = phase {
                    let len = report["cases"].as_array().map_or(0, Vec::len);
                    *case_sel = (*case_sel + 1).min(len.saturating_sub(1));
                }
                Nav::None
            }
            KeyCode::Esc => Nav::Pop,
            _ => Nav::None,
        },
        Screen::Submit { stage, .. } => match key.code {
            KeyCode::Enter | KeyCode::Char('y') => {
                if let SubmitStage::Preview { params, .. } = stage {
                    let params = params.clone();
                    *stage = SubmitStage::Sending;
                    Nav::Call(Call::SubmitSend { params })
                } else {
                    Nav::None
                }
            }
            // Auth-required failures offer the in-TUI cookie import —
            // the daemon's CLI-centric `ac auth import` suffix is
            // stripped from the displayed error (#252 pattern).
            KeyCode::Char('i') if matches!(stage, SubmitStage::Failed(err) if is_auth_required(err)) => {
                Nav::Push(Screen::AuthImport {
                    input: String::new(),
                    error: None,
                    phase: AuthImportPhase::BrowserPrompt,
                    retry: None,
                })
            }
            KeyCode::Esc => Nav::Pop,
            _ => Nav::None,
        },
        Screen::Submissions {
            target, items, sel, ..
        } => match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                *sel = sel.saturating_sub(1);
                Nav::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *sel = (*sel + 1).min(
                    items["submissions"]
                        .as_array()
                        .map_or(0, Vec::len)
                        .saturating_sub(1),
                );
                Nav::None
            }
            KeyCode::Enter => submission_id_at(items, *sel).map_or(Nav::None, |id| {
                Nav::Push(Screen::Submission {
                    id,
                    data: None,
                    error: None,
                })
            }),
            KeyCode::Char('r') => Nav::Call(Call::SubmitList {
                target: target.clone(),
            }),
            KeyCode::Esc => Nav::Pop,
            _ => Nav::None,
        },
        Screen::Submission { id, .. } => match key.code {
            KeyCode::Char('r') => Nav::Call(Call::SubmitStatus { id: id.clone() }),
            KeyCode::Esc => Nav::Pop,
            _ => Nav::None,
        },
        Screen::Experiments {
            session,
            items,
            sel,
            ..
        } => match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                *sel = sel.saturating_sub(1);
                Nav::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *sel = (*sel + 1).min(
                    items["experiments"]
                        .as_array()
                        .map_or(0, Vec::len)
                        .saturating_sub(1),
                );
                Nav::None
            }
            KeyCode::Enter => experiment_at(items, *sel).map_or(Nav::None, |(id, record)| {
                Nav::Push(Screen::Experiment {
                    id,
                    session: session.clone(),
                    record: Some(record),
                    eval_status: None,
                    compare: None,
                    notice: None,
                    cand_sel: 0,
                })
            }),
            KeyCode::Char('r') => Nav::Call(Call::Experiments {
                session: session.clone(),
            }),
            KeyCode::Esc => Nav::Pop,
            _ => Nav::None,
        },
        Screen::Experiment {
            id,
            session,
            record,
            compare,
            notice,
            cand_sel,
            ..
        } => {
            let candidates = record
                .as_ref()
                .and_then(|r| r["candidates"].as_array())
                .map(|c| {
                    c.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    *cand_sel = cand_sel.saturating_sub(1);
                    Nav::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *cand_sel = (*cand_sel + 1).min(candidates.len().saturating_sub(1));
                    Nav::None
                }
                KeyCode::Char('e') => Nav::Call(Call::EvalStart {
                    experiment: id.clone(),
                    holdout: false,
                }),
                // `E` evaluates only the holdout (eval-kind) seed sets.
                KeyCode::Char('E') => Nav::Call(Call::EvalStart {
                    experiment: id.clone(),
                    holdout: true,
                }),
                // `u` opens the heuristic submit preview; only
                // reachable when the experiment carries a session
                // (the AHC flow), since `heuristic.submit` resolves
                // contest/account through the session target.
                KeyCode::Char('u') => session.clone().map_or(Nav::None, |session| {
                    Nav::Push(Screen::HeuristicSubmit {
                        session: SessionId::new(session),
                        experiment: id.clone(),
                        candidate: None,
                        language: 0,
                        stage: HeuristicSubmitStage::Resolving,
                    })
                }),
                KeyCode::Char('x') => Nav::Call(Call::EvalCancel {
                    experiment: id.clone(),
                }),
                KeyCode::Char('c') => {
                    *compare = None;
                    Nav::Call(Call::Compare {
                        experiment: id.clone(),
                    })
                }
                KeyCode::Char('p') => candidates.get(*cand_sel).map_or(Nav::None, |c| {
                    Nav::Call(Call::Promote {
                        experiment: id.clone(),
                        candidate: c.clone(),
                    })
                }),
                KeyCode::Char('l') => Nav::Push(Screen::HeuristicSubmissions {
                    experiment: id.clone(),
                    items: Value::Null,
                    sel: 0,
                    state: Load::Loading,
                }),
                KeyCode::Char('r') => {
                    *notice = None;
                    Nav::Calls(vec![
                        Call::EvalStatus {
                            experiment: id.clone(),
                        },
                        Call::Selection {
                            experiment: id.clone(),
                        },
                    ])
                }
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            }
        }
        // --------------------------------------------------------------
        // AHC (heuristic) flow — independent screens and keymap (#240).
        // --------------------------------------------------------------
        Screen::HeuristicHome { sel, .. } => {
            let len = HEURISTIC_HOME_ACTIONS;
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    *sel = sel.saturating_sub(1);
                    Nav::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *sel = (*sel + 1).min(len.saturating_sub(1));
                    Nav::None
                }
                KeyCode::Enter => heuristic_home_action(*sel, auth, ping, session_count),
                KeyCode::Char('s') => heuristic_home_action(0, auth, ping, session_count),
                KeyCode::Char('c') => heuristic_home_action(1, auth, ping, session_count),
                KeyCode::Char('e') => heuristic_home_action(2, auth, ping, session_count),
                KeyCode::Char('i') => heuristic_home_action(3, auth, ping, session_count),
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            }
        }
        Screen::HeuristicSessions { items, sel, .. } => {
            let len = heuristic_session_count(items);
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    *sel = sel.saturating_sub(1);
                    Nav::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *sel = (*sel + 1).min(len.saturating_sub(1));
                    Nav::None
                }
                KeyCode::Enter => heuristic_session_id_at(items, *sel)
                    .map_or(Nav::None, |id| Nav::Push(heuristic_hub_screen(id))),
                KeyCode::Char('c') => Nav::Push(contests_screen()),
                KeyCode::Char('i') => Nav::Push(Screen::Status {
                    auth: auth.cloned(),
                    ping: ping.cloned(),
                    sessions: session_count,
                    error: None,
                }),
                KeyCode::Char('r') => Nav::Call(Call::SessionList),
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            }
        }
        Screen::HeuristicHub {
            session,
            detail,
            toolsets,
            sel,
            state,
            notice,
            ..
        } => {
            let len = toolsets["toolsets"].as_array().map_or(0, Vec::len);
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    *sel = sel.saturating_sub(1);
                    Nav::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *sel = (*sel + 1).min(len.saturating_sub(1));
                    Nav::None
                }
                KeyCode::Enter => toolset_id_at(toolsets, *sel).map_or(Nav::None, |toolset| {
                    Nav::Push(Screen::HeuristicSeeds {
                        session: session.clone(),
                        toolset,
                        items: Value::Null,
                        sel: 0,
                        selected: Vec::new(),
                        state: Load::Loading,
                        notice: None,
                    })
                }),
                // `d` defines a new seed set on the selected toolset.
                KeyCode::Char('d') => toolset_id_at(toolsets, *sel).map_or(Nav::None, |toolset| {
                    Nav::Push(Screen::SeedDefine {
                        toolset,
                        kind: 0,
                        spec: 0,
                        input: String::new(),
                        editing: false,
                        phase: FormPhase::Editing,
                    })
                }),
                // `e` opens the session-scoped experiment list.
                KeyCode::Char('e') => Nav::Push(Screen::Experiments {
                    session: Some(session.as_str().to_string()),
                    items: Value::Null,
                    sel: 0,
                    state: Load::Loading,
                }),
                // `p` prepares the official toolset for the session's
                // contest problem; sessions without a contest binding
                // cannot prepare (the contest is required input).
                KeyCode::Char('p') => {
                    if let Some(contest) =
                        detail.as_ref().and_then(|d| d["contest"]["slug"].as_str())
                    {
                        Nav::Push(Screen::ToolsetPrepare {
                            contest: contest.to_string(),
                            draft: ToolsetDraft::default(),
                            phase: FormPhase::Editing,
                        })
                    } else {
                        *notice = Some(
                            "session has no contest binding — toolset prepare needs one"
                                .to_string(),
                        );
                        Nav::None
                    }
                }
                KeyCode::Char('r') => {
                    *state = Load::Loading;
                    Nav::Refresh
                }
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            }
        }
        Screen::ToolsetPrepare {
            contest,
            draft,
            phase,
        } => match phase {
            FormPhase::Editing => {
                if draft.editing_problem {
                    match key.code {
                        KeyCode::Enter | KeyCode::Char('e') | KeyCode::Esc => {
                            draft.editing_problem = false;
                            Nav::None
                        }
                        KeyCode::Backspace => {
                            draft.problem.pop();
                            Nav::None
                        }
                        KeyCode::Char(c)
                            if !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            if draft.problem.len() < 64 {
                                draft.problem.push(c);
                            }
                            Nav::None
                        }
                        _ => Nav::None,
                    }
                } else {
                    match key.code {
                        KeyCode::Char('e') => {
                            draft.editing_problem = true;
                            Nav::None
                        }
                        KeyCode::Char('d') => {
                            draft.score_direction =
                                (draft.score_direction + 1) % SCORE_DIRECTIONS.len();
                            Nav::None
                        }
                        KeyCode::Char('k') => {
                            draft.score_kind = (draft.score_kind + 1) % SCORE_KINDS.len();
                            Nav::None
                        }
                        KeyCode::Char('p') => {
                            draft.protocol = (draft.protocol + 1) % PROTOCOL_PICKS.len();
                            Nav::None
                        }
                        KeyCode::Enter => {
                            let problem = draft.problem.trim().to_string();
                            if problem.is_empty() {
                                draft.error = Some("problem label is required (press e)".into());
                                return Nav::None;
                            }
                            draft.error = None;
                            *phase = FormPhase::Working;
                            Nav::Call(Call::ToolsetPrepare {
                                contest: contest.clone(),
                                problem,
                                score_direction: SCORE_DIRECTIONS[draft.score_direction],
                                score_kind: SCORE_KINDS[draft.score_kind],
                                protocol: PROTOCOL_PICKS[draft.protocol],
                            })
                        }
                        KeyCode::Esc => Nav::Pop,
                        _ => Nav::None,
                    }
                }
            }
            FormPhase::Working => match key.code {
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
            FormPhase::Done(_) | FormPhase::Failed(_) => match key.code {
                // Back to the form to adjust inputs and retry.
                KeyCode::Char('e') => {
                    *phase = FormPhase::Editing;
                    Nav::None
                }
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
        },
        Screen::HeuristicSeeds {
            session,
            toolset,
            items,
            sel,
            selected,
            state,
            ..
        } => {
            let len = items["seed_sets"].as_array().map_or(0, Vec::len);
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    *sel = sel.saturating_sub(1);
                    Nav::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *sel = (*sel + 1).min(len.saturating_sub(1));
                    Nav::None
                }
                // `Space` toggles the row into the experiment-define
                // seed-set selection.
                KeyCode::Char(' ') => {
                    if let Some(id) = seed_set_id_at(items, *sel) {
                        if let Some(pos) = selected.iter().position(|s| *s == id) {
                            selected.remove(pos);
                        } else {
                            selected.push(id);
                        }
                    }
                    Nav::None
                }
                KeyCode::Enter => Nav::Push(Screen::ExperimentDefine {
                    session: session.clone(),
                    toolset: toolset.clone(),
                    seed_sets: selected.clone(),
                    id: String::new(),
                    candidates: String::new(),
                    build: 0,
                    editing: None,
                    phase: FormPhase::Editing,
                    defined: None,
                }),
                KeyCode::Char('d') => Nav::Push(Screen::SeedDefine {
                    toolset: toolset.clone(),
                    kind: 0,
                    spec: 0,
                    input: String::new(),
                    editing: false,
                    phase: FormPhase::Editing,
                }),
                KeyCode::Char('r') => {
                    *state = Load::Loading;
                    Nav::Call(Call::SeedsList {
                        toolset: toolset.clone(),
                    })
                }
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            }
        }
        Screen::SeedDefine {
            toolset,
            kind,
            spec,
            input,
            editing,
            phase,
        } => match phase {
            FormPhase::Editing => {
                if *editing {
                    match key.code {
                        KeyCode::Enter | KeyCode::Char('e') | KeyCode::Esc => {
                            *editing = false;
                            Nav::None
                        }
                        KeyCode::Backspace => {
                            input.pop();
                            Nav::None
                        }
                        KeyCode::Char(c)
                            if !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            if input.len() < 512 {
                                input.push(c);
                            }
                            Nav::None
                        }
                        _ => Nav::None,
                    }
                } else {
                    match key.code {
                        KeyCode::Char('e') => {
                            *editing = true;
                            Nav::None
                        }
                        KeyCode::Char('k') => {
                            *kind = (*kind + 1) % SEED_KINDS.len();
                            Nav::None
                        }
                        KeyCode::Tab => {
                            *spec = (*spec + 1) % SEED_SPECS.len();
                            Nav::None
                        }
                        KeyCode::Enter => match parse_seed_spec(*spec, input) {
                            Ok(spec_params) => {
                                *phase = FormPhase::Working;
                                Nav::Call(Call::SeedDefine {
                                    toolset: toolset.clone(),
                                    kind: SEED_KINDS[*kind],
                                    spec: spec_params,
                                })
                            }
                            Err(err) => {
                                *phase = FormPhase::Failed(err);
                                Nav::None
                            }
                        },
                        KeyCode::Esc => Nav::Pop,
                        _ => Nav::None,
                    }
                }
            }
            FormPhase::Working => match key.code {
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
            FormPhase::Done(_) | FormPhase::Failed(_) => match key.code {
                KeyCode::Char('e') => {
                    *phase = FormPhase::Editing;
                    Nav::None
                }
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
        },
        Screen::ExperimentDefine {
            session,
            toolset,
            seed_sets,
            id,
            candidates,
            build,
            editing,
            phase,
            defined,
        } => match phase {
            FormPhase::Editing => match editing {
                Some(field) => {
                    let buffer = match field {
                        DefineField::Id => id,
                        DefineField::Candidates => candidates,
                    };
                    match key.code {
                        // `Tab` moves to the next field; `Enter`/`Esc`
                        // leave text entry.
                        KeyCode::Tab => {
                            *editing = Some(match field {
                                DefineField::Id => DefineField::Candidates,
                                DefineField::Candidates => DefineField::Id,
                            });
                            Nav::None
                        }
                        KeyCode::Enter | KeyCode::Esc => {
                            *editing = None;
                            Nav::None
                        }
                        KeyCode::Backspace => {
                            buffer.pop();
                            Nav::None
                        }
                        KeyCode::Char(c)
                            if !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            if buffer.len() < 1024 {
                                buffer.push(c);
                            }
                            Nav::None
                        }
                        _ => Nav::None,
                    }
                }
                None => match key.code {
                    KeyCode::Tab | KeyCode::Char('i') => {
                        *editing = Some(DefineField::Id);
                        Nav::None
                    }
                    KeyCode::Char('c') => {
                        *editing = Some(DefineField::Candidates);
                        Nav::None
                    }
                    KeyCode::Char('b') => {
                        *build = (*build + 1) % EXPERIMENT_BUILDS.len();
                        Nav::None
                    }
                    KeyCode::Enter => {
                        match build_experiment_params(
                            session, toolset, seed_sets, id, candidates, *build,
                        ) {
                            Ok(params) => {
                                *phase = FormPhase::Working;
                                Nav::Call(Call::ExperimentDefine { params })
                            }
                            Err(err) => {
                                *phase = FormPhase::Failed(err);
                                Nav::None
                            }
                        }
                    }
                    KeyCode::Esc => Nav::Pop,
                    _ => Nav::None,
                },
            },
            FormPhase::Working => match key.code {
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
            FormPhase::Done(_) | FormPhase::Failed(_) => match key.code {
                // `Enter` opens the defined experiment; `e` edits and
                // retries the form.
                KeyCode::Enter => defined.clone().map_or(Nav::None, |id| {
                    Nav::Push(Screen::Experiment {
                        id,
                        session: Some(session.as_str().to_string()),
                        record: None,
                        eval_status: None,
                        compare: None,
                        notice: None,
                        cand_sel: 0,
                    })
                }),
                KeyCode::Char('e') => {
                    *phase = FormPhase::Editing;
                    Nav::None
                }
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
        },
        Screen::HeuristicSubmit {
            session,
            language,
            stage,
            ..
        } => match stage {
            HeuristicSubmitStage::Resolving
            | HeuristicSubmitStage::Previewing { .. }
            | HeuristicSubmitStage::Sending => match key.code {
                KeyCode::Char('l') if !matches!(stage, HeuristicSubmitStage::Sending) => {
                    *language = (*language + 1) % SUBMIT_LANGUAGES.len();
                    Nav::None
                }
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
            HeuristicSubmitStage::Failed(_) => match key.code {
                KeyCode::Char('r') => {
                    *stage = HeuristicSubmitStage::Resolving;
                    Nav::Call(Call::SessionResolve {
                        session: session.clone(),
                    })
                }
                KeyCode::Char('i') if matches!(stage, HeuristicSubmitStage::Failed(err) if is_auth_required(err)) => {
                    Nav::Push(Screen::AuthImport {
                        input: String::new(),
                        error: None,
                        phase: AuthImportPhase::BrowserPrompt,
                        retry: None,
                    })
                }
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
            HeuristicSubmitStage::Preview { .. } => match key.code {
                KeyCode::Enter | KeyCode::Char('y') => {
                    let HeuristicSubmitStage::Preview {
                        target,
                        experiment: exp,
                        candidate: cand,
                        language: lang,
                        ..
                    } = stage
                    else {
                        return Nav::None;
                    };
                    let call = Call::HeuristicSubmit {
                        target: target.clone(),
                        experiment: exp.clone(),
                        candidate: cand.clone(),
                        language: lang.clone(),
                        problem: None,
                    };
                    *stage = HeuristicSubmitStage::Sending;
                    Nav::Call(call)
                }
                // `l` cycles the frozen language string stored on the
                // preview stage (the screen-level index already did
                // its job while the preview was being built).
                KeyCode::Char('l') => {
                    if let HeuristicSubmitStage::Preview { language: lang, .. } = stage {
                        let pos = SUBMIT_LANGUAGES
                            .iter()
                            .position(|l| *l == lang.as_str())
                            .unwrap_or(0);
                        *lang = SUBMIT_LANGUAGES[(pos + 1) % SUBMIT_LANGUAGES.len()].to_string();
                    }
                    Nav::None
                }
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
            HeuristicSubmitStage::Outcome { outcome, .. } => match key.code {
                KeyCode::Char('r') => outcome["submission"]["id"]
                    .as_str()
                    .map_or(Nav::None, |id| {
                        Nav::Call(Call::SubmitStatus { id: id.to_string() })
                    }),
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
        },
        Screen::HeuristicSubmissions {
            experiment,
            items,
            sel,
            state,
            ..
        } => {
            let len = items["submissions"].as_array().map_or(0, Vec::len);
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    *sel = sel.saturating_sub(1);
                    Nav::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *sel = (*sel + 1).min(len.saturating_sub(1));
                    Nav::None
                }
                KeyCode::Enter => submission_id_at(items, *sel).map_or(Nav::None, |id| {
                    Nav::Push(Screen::Submission {
                        id,
                        data: None,
                        error: None,
                    })
                }),
                KeyCode::Char('r') => {
                    *state = Load::Loading;
                    Nav::Call(Call::HeuristicSubmissions {
                        experiment: experiment.clone(),
                    })
                }
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            }
        }
        Screen::Status { .. } => match key.code {
            KeyCode::Char('i') => Nav::Push(Screen::AuthImport {
                input: String::new(),
                error: None,
                phase: AuthImportPhase::BrowserPrompt,
                retry: None,
            }),
            KeyCode::Char('r') => Nav::Calls(vec![Call::AuthStatus, Call::Ping]),
            KeyCode::Esc => Nav::Pop,
            _ => Nav::None,
        },
        Screen::AuthImport {
            input,
            error,
            phase,
            retry,
        } => match phase {
            AuthImportPhase::BrowserPrompt => match key.code {
                KeyCode::Enter | KeyCode::Char('y') => {
                    *error = None;
                    *phase = AuthImportPhase::BrowserWaiting;
                    Nav::Call(Call::BrowserLogin)
                }
                KeyCode::Char('a') => {
                    *error = None;
                    *phase = AuthImportPhase::Editing;
                    Nav::None
                }
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
            AuthImportPhase::BrowserWaiting | AuthImportPhase::Working => match key.code {
                // Leaving hides the wait but cannot cancel the browser
                // flow already opened by the user, nor the daemon call.
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
            AuthImportPhase::Editing => match key.code {
                KeyCode::Enter => {
                    let cookie = input.trim().to_string();
                    if cookie.is_empty() {
                        *error = Some("paste the REVEL_SESSION cookie value first".to_string());
                        Nav::None
                    } else {
                        *error = None;
                        *phase = AuthImportPhase::Working;
                        Nav::Call(Call::AuthImport { cookie })
                    }
                }
                KeyCode::Backspace => {
                    input.pop();
                    *error = None;
                    Nav::None
                }
                KeyCode::Esc => Nav::Pop,
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    // Cookie values are a few hundred bytes; the cap is
                    // generous and only guards against runaway input.
                    if input.len() < 4096 {
                        input.push(c);
                    }
                    *error = None;
                    Nav::None
                }
                _ => Nav::None,
            },
            AuthImportPhase::Done { ok, .. } => match key.code {
                KeyCode::Enter | KeyCode::Char('y') => {
                    if *ok {
                        match retry.clone() {
                            // Successful import + attached retry (the
                            // failed join): pop back and re-issue it.
                            Some(call) => Nav::PopCall(call),
                            None => Nav::Pop,
                        }
                    } else {
                        // Verification failed: return to the normal
                        // browser path; `a` there reaches advanced paste.
                        *phase = AuthImportPhase::BrowserPrompt;
                        Nav::None
                    }
                }
                KeyCode::Esc => Nav::Pop,
                _ => Nav::None,
            },
        },
    }
}

/// Key handling of a finished `source.analyze` report (#242): the
/// bounds summary table owns `↑↓`/`jk` selection, `f` cycles the
/// time/space/other filter, `o` toggles the ordering, `Tab` switches
/// the detail pane between the selected bound and the run context, and
/// `PgUp`/`PgDn` scroll that pane. `s`/`r` still submit a fresh run —
/// the browser selection resets but the filter/order survive.
fn source_finished_key(
    key: &KeyEvent,
    phase: &mut SourcePhase,
    bounds: &mut BoundsView,
    target: &ResolvedTarget,
    problem: &str,
) -> Nav {
    if matches!(key.code, KeyCode::Char('s' | 'r')) {
        *phase = SourcePhase::Submitting;
        bounds.sel = 0;
        bounds.scroll = 0;
        bounds.context = false;
        return Nav::Call(Call::SourceAnalyze {
            target: target.clone(),
            problem: problem.to_owned(),
        });
    }
    let SourcePhase::Terminal { status } = phase else {
        return Nav::None;
    };
    let count =
        legacy_view::source_bound_entries(&status["report"], bounds.filter, bounds.sort).len();
    match key.code {
        KeyCode::Esc => Nav::Pop,
        KeyCode::Char('f') => {
            bounds.filter = bounds.filter.next();
            bounds.sel = 0;
            bounds.scroll = 0;
            Nav::None
        }
        KeyCode::Char('o') => {
            bounds.sort = bounds.sort.next();
            bounds.sel = 0;
            bounds.scroll = 0;
            Nav::None
        }
        KeyCode::Tab => {
            bounds.context = !bounds.context;
            bounds.scroll = 0;
            Nav::None
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if count == 0 {
                bounds.scroll = bounds.scroll.saturating_sub(1);
            } else {
                bounds.sel = bounds.sel.saturating_sub(1);
            }
            Nav::None
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if count == 0 {
                bounds.scroll = bounds.scroll.saturating_add(1);
            } else {
                bounds.sel = (bounds.sel + 1).min(count.saturating_sub(1));
            }
            Nav::None
        }
        KeyCode::PageUp => {
            bounds.scroll = bounds.scroll.saturating_sub(10);
            Nav::None
        }
        KeyCode::PageDown => {
            bounds.scroll = bounds.scroll.saturating_add(10);
            Nav::None
        }
        _ => Nav::None,
    }
}

impl App {
    // ------------------------------------------------------------------
    // Header/footer text
    // ------------------------------------------------------------------

    fn screen_title(&self) -> &'static str {
        screen_title(&self.screen)
    }

    fn status_summary(&self) -> String {
        let daemon = if self.ping.is_some() {
            "daemon up"
        } else {
            "daemon down"
        };
        let auth = self
            .auth
            .as_ref()
            .and_then(|a| a["state"].as_str())
            .unwrap_or("auth ?");
        format!("  {daemon} · {auth}")
    }

    fn key_hints(&self) -> &'static str {
        key_hints(&self.screen)
    }
}

/// `q` quits the app from any screen (handled in [`App::handle_key`],
/// not the per-screen keymap); `Esc` stays "back" everywhere and exits
/// at the root. Modifier chords are excluded so `C-q`/`M-q` keep their
/// terminal meaning.
fn quit_key(key: &KeyEvent) -> bool {
    key.code == KeyCode::Char('q')
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

/// Header title for `screen`.
fn screen_title(screen: &Screen) -> &'static str {
    match screen {
        Screen::Home { .. } => "home",
        Screen::Sessions { .. } => "sessions",
        Screen::Contests { .. } => "contests",
        Screen::ContestLookup { .. } | Screen::Contest { .. } => "contest",
        Screen::Problems { .. } => "problems",
        Screen::Statement { .. } => "statement",
        Screen::Copy { .. } => "copy",
        Screen::Analysis { .. } => "analysis",
        Screen::MaxSolve { .. } => "max solve",
        Screen::IoGenerate { .. } => "io generate",
        Screen::SourceAnalysis { .. } => "source analysis",
        Screen::Test { .. } => "test",
        Screen::Submit { .. } => "submit",
        Screen::Submissions { .. } => "submissions",
        Screen::Submission { .. } => "submission",
        Screen::Experiments { .. } => "experiments",
        Screen::Experiment { .. } => "experiment",
        Screen::HeuristicHome { .. } => "ahc home",
        Screen::HeuristicSessions { .. } => "ahc sessions",
        Screen::HeuristicHub { .. } => "ahc session",
        Screen::ToolsetPrepare { .. } => "toolset prepare",
        Screen::HeuristicSeeds { .. } => "ahc seeds",
        Screen::SeedDefine { .. } => "seed define",
        Screen::ExperimentDefine { .. } => "experiment define",
        Screen::HeuristicSubmit { .. } => "ahc submit",
        Screen::HeuristicSubmissions { .. } => "ahc submissions",
        Screen::Status { .. } => "status",
        Screen::AuthImport { .. } => "sign in",
    }
}

/// Footer hint text for `screen`. Every screen lists `q quit` — the
/// quit key is global — and `Esc back` wherever popping is meaningful.
#[allow(clippy::too_many_lines)]
fn key_hints(screen: &Screen) -> &'static str {
    match screen {
        Screen::Home { .. } => {
            "↑↓/jk select · Enter open · c contest · u url · r resume · i status · h experiments · q quit"
        }
        Screen::Sessions { .. } => {
            "↑↓/jk move · Enter problems · c contests · h experiments · i status · r refresh · Esc/q quit"
        }
        Screen::Contests { filtering, .. } => {
            if *filtering {
                "type filter · ↑↓ move · Enter open · Esc done · q quit"
            } else {
                "↑↓/jk move · Enter detail · / filter · r refresh · Esc back · q quit"
            }
        }
        Screen::ContestLookup { .. } => "type slug or URL · Enter open · Esc back · C-c quit",
        Screen::Contest { join, .. } => match join {
            JoinFlow::Idle => "j join · r refresh · Esc back · q quit",
            JoinFlow::Setup(draft) if draft.editing_path => "type path · Enter/Esc done · C-c quit",
            JoinFlow::Setup(_) => {
                "p mode · d division · w workspace · e path · Enter/y next · n cancel · r refresh · q quit"
            }
            JoinFlow::Confirm(_) => "y confirm join · n back · q quit",
            JoinFlow::Joining => "joining… · q quit",
            JoinFlow::Done { retry: Some(_), .. } => {
                "i sign in · j rejoin · r refresh · Esc back · q quit"
            }
            JoinFlow::Done { .. } => "Enter problems · j rejoin · r refresh · Esc back · q quit",
        },
        Screen::Problems { .. } => {
            "↑↓/jk move · Enter statement · e edit · c copy · g samples · t test · u submit · l subs · a analysis · s source · r refresh · Esc back · q quit"
        }
        Screen::Statement { .. } => {
            "↑↓/jk/PgUp/PgDn scroll · e edit · c copy · g samples · t test · u submit · a analysis · s source · r refresh · Esc back · q quit"
        }
        Screen::Copy { .. } => "↑↓/jk choose · Enter copy to clipboard · Esc back · q quit",
        Screen::Analysis { .. } => {
            "↑↓/jk/PgUp/PgDn scroll · b build spec · r reload · m max · i io · Esc back · q quit"
        }
        Screen::MaxSolve {
            phase: MaxPhase::Editing,
            ..
        } => "type cost expr · Enter solve · Esc back · C-c quit",
        Screen::MaxSolve { phase, .. } => match phase {
            MaxPhase::Solving => "solving… · Esc back · q quit",
            _ => "↑↓/jk/PgUp/PgDn scroll · e edit · r resolve · Esc back · q quit",
        },
        Screen::IoGenerate { .. } => {
            "Tab style · ↑↓/jk/PgUp/PgDn scroll · w write · r refresh · Esc back · q quit"
        }
        Screen::SourceAnalysis { phase, .. } => match phase {
            SourcePhase::Running { .. } => "↑↓/jk/PgUp/PgDn scroll · x cancel · Esc back · q quit",
            SourcePhase::Submitting => "submitting… · Esc back · q quit",
            SourcePhase::FetchingReport { .. } => "fetching report… · Esc back · q quit",
            SourcePhase::Terminal { status }
                if status["status"].as_str() == Some("finished")
                    && status["report"].is_object() =>
            {
                "↑↓/jk bound · PgUp/PgDn detail · f filter · o sort · Tab context · s rerun · Esc back · q quit"
            }
            _ => "↑↓/jk/PgUp/PgDn scroll · s run analysis · Esc back · q quit",
        },
        Screen::Test { .. } => "↑↓/jk case · r rerun · Esc back · q quit",
        Screen::Submit { stage, .. } => match stage {
            SubmitStage::Failed(err) if is_auth_required(err) => "i sign in · Esc back · q quit",
            SubmitStage::Failed(_) => "Esc back · q quit",
            _ => "Enter/y send · Esc back · q quit",
        },
        Screen::Submissions { .. } | Screen::HeuristicSubmissions { .. } => {
            "↑↓/jk move · Enter status · r refresh · Esc back · q quit"
        }
        Screen::Submission { .. } => "r refresh · Esc back (auto-polls) · q quit",
        Screen::Experiments { .. } => "↑↓/jk move · Enter detail · r refresh · Esc back · q quit",
        Screen::Experiment { .. } => {
            "↑↓/jk candidate · e eval · E holdout · u submit · l subs · x cancel · c compare · p promote · r refresh · Esc back · q quit"
        }
        Screen::HeuristicHome { .. } => {
            "↑↓/jk select · Enter open · s sessions · c contest · e experiments · i status · Esc/q quit"
        }
        Screen::HeuristicSessions { .. } => {
            "↑↓/jk move · Enter session · c contests · i status · r refresh · Esc/q quit"
        }
        Screen::HeuristicHub { .. } => {
            "↑↓/jk toolset · Enter seeds · d seed define · e experiments · p toolset · r refresh · Esc back · q quit"
        }
        Screen::ToolsetPrepare { phase, .. } => match phase {
            FormPhase::Editing => {
                "e problem · d direction · k score · p protocol · Enter prepare · Esc back · q quit"
            }
            FormPhase::Working => "preparing toolset… · Esc back · q quit",
            _ => "e edit/retry · Esc back · q quit",
        },
        Screen::HeuristicSeeds { .. } => {
            "↑↓/jk move · Space select · Enter define experiment · d seed define · r refresh · Esc back · q quit"
        }
        Screen::SeedDefine { phase, editing, .. } => match phase {
            FormPhase::Editing if *editing => "type spec · Enter/e done · Esc cancel edit · q quit",
            FormPhase::Editing => {
                "e spec input · k kind · Tab spec · Enter define · Esc back · q quit"
            }
            FormPhase::Working => "defining seed set… · Esc back · q quit",
            _ => "e edit/retry · Esc back · q quit",
        },
        Screen::ExperimentDefine { phase, editing, .. } => match phase {
            FormPhase::Editing if editing.is_some() => {
                "type · Tab next field · Enter/e done · Esc cancel · q quit"
            }
            FormPhase::Editing => {
                "Tab/i id · c candidates · b build · Enter define · Esc back · q quit"
            }
            FormPhase::Working => "defining experiment… · Esc back · q quit",
            _ => "Enter open experiment · e edit/retry · Esc back · q quit",
        },
        Screen::HeuristicSubmit { stage, .. } => match stage {
            HeuristicSubmitStage::Resolving => "resolving session… · Esc back · q quit",
            HeuristicSubmitStage::Previewing { .. } => {
                "loading selection + manifest… · l language · Esc back · q quit"
            }
            HeuristicSubmitStage::Failed(err) if is_auth_required(err) => {
                "r retry · i sign in · Esc back · q quit"
            }
            HeuristicSubmitStage::Failed(_) => "r retry · Esc back · q quit",
            HeuristicSubmitStage::Preview { .. } => {
                "y/Enter submit · l language · Esc back · q quit"
            }
            HeuristicSubmitStage::Sending => "submitting… · Esc back · q quit",
            HeuristicSubmitStage::Outcome { .. } => "r status · Esc back (auto-polls) · q quit",
        },
        Screen::Status { .. } => "i sign in · r refresh · Esc back · q quit",
        Screen::AuthImport { phase, .. } => match phase {
            AuthImportPhase::BrowserPrompt => {
                "Enter open official login · a paste fallback · Esc back · q quit"
            }
            AuthImportPhase::BrowserWaiting => {
                "finish sign-in; userscript delivers the session · Esc back · q quit"
            }
            AuthImportPhase::Editing => {
                "advanced: paste REVEL_SESSION cookie · Enter import · Esc back · C-c quit"
            }
            AuthImportPhase::Working => "verifying… · Esc back · q quit",
            AuthImportPhase::Done { ok, .. } => {
                if *ok {
                    "Enter continue · Esc back · q quit"
                } else {
                    "Enter paste again · Esc back · q quit"
                }
            }
        },
    }
}

/// Whether a `submit.status` payload has reached a terminal state —
/// polling stops once the daemon reports `final` or `not_accepted`.
fn submission_terminal(value: &Value) -> bool {
    matches!(
        value["submission"]["state"].as_str(),
        Some("final" | "not_accepted")
    )
}

// ---------------------------------------------------------------------------
// Row selectors: pull display fields out of the cached list documents.
// ---------------------------------------------------------------------------

/// Number of rows on the Home launcher.
const HOME_ACTIONS: usize = 6;

/// Fresh [`Screen::Contests`] for every entry point.
fn contests_screen() -> Screen {
    Screen::Contests {
        items: Value::Null,
        sel: 0,
        state: Load::Loading,
        filter: String::new(),
        filtering: false,
    }
}

/// Home launcher row → navigation. Row order matches
/// [`legacy_view::home_action_rows`]: find contest, open by URL/slug, resume,
/// status, experiments.
fn home_action(
    index: usize,
    auth: Option<&Value>,
    ping: Option<&Value>,
    session_count: usize,
) -> Nav {
    match index {
        0 => Nav::Push(contests_screen()),
        1 => Nav::Push(Screen::ContestLookup {
            input: String::new(),
            error: None,
        }),
        2 => Nav::Push(Screen::Sessions {
            items: Value::Null,
            sel: 0,
            state: Load::Loading,
        }),
        3 => Nav::Push(Screen::Status {
            auth: auth.cloned(),
            ping: ping.cloned(),
            sessions: session_count,
            error: None,
        }),
        4 => Nav::Push(Screen::Experiments {
            session: None,
            items: Value::Null,
            sel: 0,
            state: Load::Loading,
        }),
        // The AHC launcher is an independent root (#240); its own
        // session table and contest entry stay inside the heuristic
        // flow rather than sharing the algorithm screens' keys.
        _ => Nav::Push(Screen::HeuristicHome {
            sel: 0,
            state: Load::Loading,
        }),
    }
}

/// Count of `contest.list` entries matching `filter` (empty = all).
fn filtered_contest_len(items: &Value, filter: &str) -> usize {
    items["contests"].as_array().map_or(0, |contests| {
        contests
            .iter()
            .filter(|c| legacy_view::contest_matches(c, filter))
            .count()
    })
}

/// Slug of the `sel`-th contest matching `filter`.
fn contest_slug_at(items: &Value, sel: usize, filter: &str) -> Option<String> {
    items["contests"]
        .as_array()?
        .iter()
        .filter(|c| legacy_view::contest_matches(c, filter))
        .nth(sel)?
        .get("id")?
        .as_str()
        .map(str::to_string)
}

/// Divisions the contest offers, parsed from `contest.show`'s
/// `rules.divisions` labels (`With AI` / `Human Only`).
fn offered_divisions(detail: Option<&Value>) -> Vec<Division> {
    let Some(divisions) = detail.and_then(|d| d["rules"]["divisions"].as_array()) else {
        return Vec::new();
    };
    divisions
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|label| {
            let label = label.to_lowercase();
            if label.contains("with ai") || label.contains("with_ai") {
                Some(Division::WithAi)
            } else if label.contains("human") {
                Some(Division::HumanOnly)
            } else {
                None
            }
        })
        .collect()
}

/// Cycle options for the division picker: `None` (daemon auto) plus
/// each offered division, deduplicated.
fn division_options(offered: &[Division]) -> Vec<Option<Division>> {
    let mut options = vec![None];
    for division in offered {
        let wrapped = Some(*division);
        if !options.contains(&wrapped) {
            options.push(wrapped);
        }
    }
    options
}

/// Validates a [`JoinDraft`] before it moves to the confirm step.
fn join_draft_ready(draft: &JoinDraft) -> Result<(), String> {
    if draft.workspace == WorkspacePick::Adopt && draft.path.trim().is_empty() {
        return Err("adopt mode needs a directory path — press e to enter it".to_string());
    }
    Ok(())
}

fn session_id_at(items: &Value, sel: usize) -> Option<SessionId> {
    items["sessions"]
        .as_array()?
        .get(sel)?
        .get("id")?
        .as_str()
        .map(SessionId::new)
}

/// `(task screen name, workspace dir)` for the selected problem row.
fn problem_at(items: &Value, sel: usize) -> Option<(String, String)> {
    let problem = items["problems"].as_array()?.get(sel)?;
    let task = problem.get("task")?.as_str()?.to_string();
    let dir = problem.get("dir")?.as_str()?.to_string();
    Some((task, dir))
}

/// The solution file under a problem directory: `src/main.rs` when it
/// exists, else `main.rs` (cargo-compete layouts differ). Shared by
/// the submit flow and the external-editor flow (#239).
fn existing_solution_source(problem_dir: &std::path::Path) -> Option<PathBuf> {
    [
        problem_dir.join("src").join("main.rs"),
        problem_dir.join("main.rs"),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

/// Clipboard payload kinds the copy picker offers, in row order
/// (`problem.copy` kinds: link needs no statement fetch).
const COPY_KINDS: [proto::CopyKind; 3] = [
    proto::CopyKind::Link,
    proto::CopyKind::Statement,
    proto::CopyKind::Samples,
];

/// `problem.samples` wire report → one-line footer summary: how many
/// problems were written and how many sample pairs total, plus the
/// first per-problem failure when the batch had one.
fn samples_summary(value: &Value) -> String {
    let Some(problems) = value["problems"].as_array() else {
        return "samples: unexpected report shape".to_string();
    };
    if problems.is_empty() {
        return "samples: no problems in session".to_string();
    }
    let mut ok = 0usize;
    let mut pairs = 0u64;
    let mut first_error = None;
    for outcome in problems {
        if let Some(error) = outcome["error"].as_str() {
            if first_error.is_none() {
                first_error = Some(format!(
                    "{}: {error}",
                    outcome["problem"].as_str().unwrap_or("?")
                ));
            }
        } else {
            ok += 1;
            pairs += outcome["samples"].as_u64().unwrap_or(0);
        }
    }
    let summary = format!(
        "samples: {ok}/{} problems, {pairs} sample pairs",
        problems.len()
    );
    match first_error {
        Some(error) => format!("{summary} — first failure: {error}"),
        None => summary,
    }
}

fn submission_id_at(items: &Value, sel: usize) -> Option<String> {
    items["submissions"]
        .as_array()?
        .get(sel)?
        .get("id")?
        .as_str()
        .map(str::to_string)
}

fn experiment_at(items: &Value, sel: usize) -> Option<(String, Value)> {
    items["experiments"]
        .as_array()?
        .get(sel)
        .and_then(|e| e.get("id")?.as_str().map(|id| (id.to_string(), e.clone())))
}

// ---------------------------------------------------------------------------
// AHC (heuristic) flow helpers (#240)
// ---------------------------------------------------------------------------

/// Number of rows on the heuristic Home launcher.
const HEURISTIC_HOME_ACTIONS: usize = 4;

/// Fresh [`Screen::HeuristicHub`] for a session id.
fn heuristic_hub_screen(session: SessionId) -> Screen {
    Screen::HeuristicHub {
        session,
        detail: None,
        toolsets: Value::Null,
        experiments: Value::Null,
        sel: 0,
        state: Load::Loading,
        notice: None,
    }
}

/// Heuristic Home launcher row → navigation. Row order matches
/// [`legacy_view::heuristic_home_action_rows`]: resume session, find contest,
/// experiments, status.
fn heuristic_home_action(
    index: usize,
    auth: Option<&Value>,
    ping: Option<&Value>,
    session_count: usize,
) -> Nav {
    match index {
        0 => Nav::Push(Screen::HeuristicSessions {
            items: Value::Null,
            sel: 0,
            state: Load::Loading,
        }),
        1 => Nav::Push(contests_screen()),
        2 => Nav::Push(Screen::Experiments {
            session: None,
            items: Value::Null,
            sel: 0,
            state: Load::Loading,
        }),
        _ => Nav::Push(Screen::Status {
            auth: auth.cloned(),
            ping: ping.cloned(),
            sessions: session_count,
            error: None,
        }),
    }
}

/// Sessions whose `kind` is `heuristic` — the AHC resume list.
fn heuristic_sessions(items: &Value) -> impl Iterator<Item = &Value> {
    items["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["kind"].as_str() == Some("heuristic"))
}

fn heuristic_session_count(items: &Value) -> usize {
    heuristic_sessions(items).count()
}

/// Id of the `sel`-th heuristic session row.
fn heuristic_session_id_at(items: &Value, sel: usize) -> Option<SessionId> {
    heuristic_sessions(items)
        .nth(sel)?
        .get("id")?
        .as_str()
        .map(SessionId::new)
}

/// Toolset id of the `sel`-th `heuristic.toolsets.list` row.
fn toolset_id_at(items: &Value, sel: usize) -> Option<String> {
    items["toolsets"]
        .as_array()?
        .get(sel)?
        .get("id")?
        .as_str()
        .map(str::to_string)
}

/// Seed-set id of the `sel`-th `heuristic.seeds.list` row.
fn seed_set_id_at(items: &Value, sel: usize) -> Option<String> {
    items["seed_sets"]
        .as_array()?
        .get(sel)?
        .get("id")?
        .as_str()
        .map(str::to_string)
}

/// Parses the seed-define form's single input buffer into a
/// [`proto::SeedSpecParams`] according to the picked spec kind:
/// `range` = `START END STEP` (whitespace separated), `values` =
/// comma-separated u64s, `file` = a path.
fn parse_seed_spec(spec: usize, input: &str) -> Result<proto::SeedSpecParams, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("seed spec input is empty (press e to edit)".to_string());
    }
    match SEED_SPECS[spec.min(SEED_SPECS.len() - 1)] {
        "range" => {
            let mut parts = input.split_whitespace();
            let (Some(start), Some(end), Some(step), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err("range expects `START END STEP`".to_string());
            };
            let parse = |text: Option<&str>| {
                text.and_then(|t| t.parse::<u64>().ok())
                    .ok_or_else(|| "range values must be unsigned integers".to_string())
            };
            let (start, end, step) = (parse(Some(start))?, parse(Some(end))?, parse(Some(step))?);
            if step == 0 {
                return Err("range step must be non-zero".to_string());
            }
            Ok(proto::SeedSpecParams::Range { start, end, step })
        }
        "values" => {
            let values = input
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(|v| {
                    v.parse::<u64>()
                        .map_err(|_| format!("`{v}` is not an unsigned integer"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            if values.is_empty() {
                return Err("values expects comma-separated integers".to_string());
            }
            Ok(proto::SeedSpecParams::Values { values })
        }
        _ => Ok(proto::SeedSpecParams::File {
            path: PathBuf::from(input),
        }),
    }
}

/// Parses the experiment-define candidates buffer — comma-separated
/// `ID=PATH` entries (bare `PATH` takes the file stem as id, like the
/// CLI) — and wraps them into [`proto::HeuristicExperimentDefineParams`]
/// with the picked build mode applied to every candidate.
fn build_experiment_params(
    session: &SessionId,
    toolset: &str,
    seed_sets: &[String],
    id: &str,
    candidates: &str,
    build: usize,
) -> Result<proto::HeuristicExperimentDefineParams, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("experiment id is required (press i to edit)".to_string());
    }
    if seed_sets.is_empty() {
        return Err(
            "no seed sets selected — toggle rows with Space on the seeds screen".to_string(),
        );
    }
    let build_spec = EXPERIMENT_BUILDS[build.min(EXPERIMENT_BUILDS.len() - 1)].map(|mode| {
        ac_heuristic::experiment::solver_build::SolverBuildSpec {
            mode,
            ..Default::default()
        }
    });
    let mut specs = Vec::new();
    for entry in candidates
        .split(',')
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        let (cid, path) = match entry.split_once('=') {
            Some((cid, path)) if !cid.is_empty() && !path.is_empty() => {
                (cid.to_string(), PathBuf::from(path))
            }
            _ => {
                let path = PathBuf::from(entry);
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("candidate `{entry}` needs ID=PATH or a file path"))?;
                (stem.to_string(), path)
            }
        };
        specs.push(proto::HeuristicCandidateSpec {
            id: cid,
            source: path,
            solver: None,
            build: build_spec.clone(),
            parameters: std::collections::BTreeMap::default(),
            git_commit: None,
            snapshot: None,
        });
    }
    if specs.is_empty() {
        return Err("at least one candidate is required (press c to edit)".to_string());
    }
    Ok(proto::HeuristicExperimentDefineParams {
        id: id.to_string(),
        session: Some(session.as_str().to_string()),
        problem: None,
        toolset: toolset.to_string(),
        seed_sets: seed_sets.to_vec(),
        candidates: specs,
    })
}

/// Whether a daemon call error is the auth-required rejection the TUI
/// routes into the in-TUI credential import (#252). The daemon
/// prefixes gateway auth failures with "`AtCoder` authentication
/// required" (`daemon::gateway_error`); there is no structured code
/// on the wire, so the stable message prefix is the discriminator.
fn is_auth_required(err: &str) -> bool {
    err.contains("authentication required")
}

/// Submit-flow variant of the join screen's guidance strip (#252):
/// daemon auth errors end with the CLI-centric `ac auth import`
/// suffix, which is meaningless inside the TUI — the `i` sign-in
/// screen is the path, so the suffix is replaced by that hint. Other
/// errors pass through unchanged.
fn submit_stage_error(err: &str) -> String {
    if !is_auth_required(err) {
        return err.to_string();
    }
    let guidance = format!("; {}", crate::auth::REAUTH_GUIDANCE);
    let detail = err.strip_suffix(guidance.as_str()).unwrap_or(err);
    format!("{detail}\npress i to sign in, then submit again")
}

/// `contest.join` result → display lines (workspace + registration).
fn join_result_lines(value: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(root) = value["workspace"]["root"].as_str() {
        lines.push(format!("workspace    {root}"));
    }
    if let Some(problems) = value["workspace"]["problems"].as_array() {
        let names: Vec<&str> = problems.iter().filter_map(|p| p["name"].as_str()).collect();
        lines.push(format!("problems     {}", names.join(", ")));
    }
    if let Some(reg) = value["registration"].as_str() {
        lines.push(format!("registration {reg}"));
    }
    if let Some(job) = value["job_id"].as_str() {
        lines.push(format!("job          {job} (cargo build --workspace)"));
    }
    for warning in value["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        lines.push(format!("warning: {warning}"));
    }
    if lines.is_empty() {
        lines.push("joined".to_string());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_session::session::{CompetitionKind, Participation, SessionPhase};
    use serde_json::json;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn char_key(c: char) -> KeyEvent {
        press(KeyCode::Char(c))
    }

    fn test_target() -> ResolvedTarget {
        ResolvedTarget {
            session: SessionId::new("s1"),
            kind: CompetitionKind::Algorithm,
            contest: None,
            phase: SessionPhase::Active,
            participation: Participation::Practice,
            subject: None,
        }
    }

    /// Runs the keymap on `screen` with empty app context.
    fn act(screen: &mut Screen, key: KeyEvent) -> Nav {
        key_action(screen, None, None, 0, key)
    }

    #[test]
    fn quit_key_is_plain_q_only() {
        assert!(quit_key(&char_key('q')));
        assert!(!quit_key(&KeyEvent::new(
            KeyCode::Char('Q'),
            KeyModifiers::SHIFT
        )));
        assert!(!quit_key(&KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL
        )));
        assert!(!quit_key(&KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::ALT
        )));
        assert!(!quit_key(&press(KeyCode::Esc)));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn esc_pops_on_every_screen() {
        let mut screens = vec![
            Screen::Home {
                sel: 0,
                state: Load::Loading,
            },
            Screen::Sessions {
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            },
            contests_screen(),
            Screen::ContestLookup {
                input: String::new(),
                error: None,
            },
            Screen::Contest {
                slug: "abc351".to_string(),
                detail: None,
                join: JoinFlow::Idle,
            },
            Screen::Problems {
                session: SessionId::new("s1"),
                target: None,
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            },
            Screen::Statement {
                session: SessionId::new("s1"),
                target: test_target(),
                problem: "abc351_a".to_string(),
                dir: "a".to_string(),
                lines: Vec::new(),
                scroll: 0,
            },
            analysis_screen(),
            max_solve_screen(MaxPhase::Editing),
            io_generate_screen(IoPhase::Previewing),
            copy_screen(),
            source_analysis_screen(SourcePhase::Idle),
            Screen::Test {
                target: test_target(),
                problem: Some("a".to_string()),
                phase: TestPhase::Running,
                case_sel: 0,
            },
            Screen::Submit {
                session: SessionId::new("s1"),
                task: "abc351_a".to_string(),
                dir: "a".to_string(),
                stage: SubmitStage::Resolving,
            },
            Screen::Submissions {
                target: test_target(),
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            },
            Screen::Submission {
                id: "sub1".to_string(),
                data: None,
                error: None,
            },
            Screen::Experiments {
                session: None,
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            },
            Screen::Experiment {
                id: "e1".to_string(),
                session: None,
                record: None,
                eval_status: None,
                compare: None,
                notice: None,
                cand_sel: 0,
            },
            Screen::HeuristicHome {
                sel: 0,
                state: Load::Loading,
            },
            Screen::HeuristicSessions {
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            },
            heuristic_hub_screen(SessionId::new("h1")),
            Screen::ToolsetPrepare {
                contest: "ahc001".to_string(),
                draft: ToolsetDraft::default(),
                phase: FormPhase::Editing,
            },
            Screen::HeuristicSeeds {
                session: SessionId::new("h1"),
                toolset: "t1".to_string(),
                items: Value::Null,
                sel: 0,
                selected: Vec::new(),
                state: Load::Loading,
                notice: None,
            },
            Screen::SeedDefine {
                toolset: "t1".to_string(),
                kind: 0,
                spec: 0,
                input: String::new(),
                editing: false,
                phase: FormPhase::Editing,
            },
            Screen::ExperimentDefine {
                session: SessionId::new("h1"),
                toolset: "t1".to_string(),
                seed_sets: vec!["train".to_string()],
                id: String::new(),
                candidates: String::new(),
                build: 0,
                editing: None,
                phase: FormPhase::Editing,
                defined: None,
            },
            Screen::HeuristicSubmit {
                session: SessionId::new("h1"),
                experiment: "e1".to_string(),
                candidate: None,
                language: 0,
                stage: HeuristicSubmitStage::Resolving,
            },
            Screen::HeuristicSubmissions {
                experiment: "e1".to_string(),
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            },
            Screen::Status {
                auth: None,
                ping: None,
                sessions: 0,
                error: None,
            },
            Screen::AuthImport {
                input: String::new(),
                error: None,
                phase: AuthImportPhase::BrowserPrompt,
                retry: None,
            },
        ];
        for screen in &mut screens {
            assert!(
                matches!(act(screen, press(KeyCode::Esc)), Nav::Pop),
                "Esc must pop on {}",
                screen_title(screen)
            );
        }
    }

    #[test]
    fn q_is_not_a_per_screen_key() {
        // `q` quits globally in `handle_key`; the keymap must leave it
        // alone so no screen can shadow or repurpose it.
        let mut screens = vec![
            Screen::Home {
                sel: 0,
                state: Load::Loading,
            },
            contests_screen(),
            Screen::Contest {
                slug: "abc351".to_string(),
                detail: None,
                join: JoinFlow::Idle,
            },
            Screen::Problems {
                session: SessionId::new("s1"),
                target: None,
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            },
            Screen::Statement {
                session: SessionId::new("s1"),
                target: test_target(),
                problem: "abc351_a".to_string(),
                dir: "a".to_string(),
                lines: Vec::new(),
                scroll: 0,
            },
            analysis_screen(),
            max_solve_screen(MaxPhase::Done(Value::Null)),
            io_generate_screen(IoPhase::Ready(Value::Null)),
            copy_screen(),
            source_analysis_screen(SourcePhase::Idle),
            Screen::Test {
                target: test_target(),
                problem: None,
                phase: TestPhase::Running,
                case_sel: 0,
            },
            Screen::Submit {
                session: SessionId::new("s1"),
                task: "abc351_a".to_string(),
                dir: "a".to_string(),
                stage: SubmitStage::Resolving,
            },
        ];
        for screen in &mut screens {
            assert!(
                matches!(act(screen, char_key('q')), Nav::None),
                "q must be unbound in the keymap on {}",
                screen_title(screen)
            );
        }
    }

    #[test]
    fn statement_r_refreshes_problem_get() {
        let mut screen = Screen::Statement {
            session: SessionId::new("s1"),
            target: test_target(),
            problem: "abc351_a".to_string(),
            dir: "a".to_string(),
            lines: Vec::new(),
            scroll: 3,
        };
        let nav = act(&mut screen, char_key('r'));
        assert!(matches!(nav, Nav::Call(Call::ProblemGet { .. })));
        // Refresh keeps the scroll position.
        let Screen::Statement { scroll, .. } = screen else {
            panic!("screen changed");
        };
        assert_eq!(scroll, 3);
    }

    #[test]
    fn contest_esc_cancels_join_setup_first() {
        let mut screen = Screen::Contest {
            slug: "abc351".to_string(),
            detail: None,
            join: JoinFlow::Setup(JoinDraft::default()),
        };
        assert!(matches!(act(&mut screen, press(KeyCode::Esc)), Nav::None));
        let Screen::Contest { join, .. } = screen else {
            panic!("screen changed");
        };
        assert!(matches!(join, JoinFlow::Idle));
    }

    #[test]
    fn contest_join_flow_collects_explicit_choices() {
        let mut screen = Screen::Contest {
            slug: "abc351".to_string(),
            detail: None,
            join: JoinFlow::Idle,
        };
        // `j` opens the setup with a visible default.
        assert!(matches!(act(&mut screen, char_key('j')), Nav::None));
        let Screen::Contest {
            join: JoinFlow::Setup(draft),
            ..
        } = &screen
        else {
            panic!("expected join setup");
        };
        assert_eq!(draft.participation, Participation::Practice);
        assert_eq!(draft.workspace, WorkspacePick::Generate);

        // `p` cycles participation; `w` switches to adopt + path edit.
        assert!(matches!(act(&mut screen, char_key('p')), Nav::None));
        assert!(matches!(act(&mut screen, char_key('w')), Nav::None));
        {
            let Screen::Contest {
                join: JoinFlow::Setup(draft),
                ..
            } = &screen
            else {
                panic!("expected join setup");
            };
            assert_eq!(draft.workspace, WorkspacePick::Adopt);
            assert!(draft.editing_path);
        }
        // Typing while the path has focus edits the buffer.
        for c in "/tmp/ws".chars() {
            assert!(matches!(act(&mut screen, char_key(c)), Nav::None));
        }
        assert!(matches!(act(&mut screen, press(KeyCode::Enter)), Nav::None));
        {
            let Screen::Contest {
                join: JoinFlow::Setup(draft),
                ..
            } = &screen
            else {
                panic!("expected join setup");
            };
            assert_eq!(draft.path, "/tmp/ws");
            assert!(!draft.editing_path);
        }

        // Enter moves to confirm; `y` issues contest.join with the
        // explicit choices.
        assert!(matches!(act(&mut screen, press(KeyCode::Enter)), Nav::None));
        let Screen::Contest {
            join: JoinFlow::Confirm(_),
            ..
        } = &screen
        else {
            panic!("expected join confirm");
        };
        let nav = act(&mut screen, char_key('y'));
        let Nav::Call(Call::ContestJoin {
            slug,
            participation,
            workspace,
            ..
        }) = nav
        else {
            panic!("y must issue contest.join, got {nav:?}");
        };
        assert_eq!(slug, "abc351");
        assert_eq!(participation, Participation::Virtual);
        assert_eq!(workspace.as_deref(), Some(std::path::Path::new("/tmp/ws")));
        let Screen::Contest {
            join: JoinFlow::Joining,
            ..
        } = &screen
        else {
            panic!("expected joining state");
        };
    }

    #[test]
    fn contest_join_adopt_path_accepts_e_char() {
        // Regression for #252: `e` used to end path editing, so a path
        // like `/Users/.../evidence/...` lost its tail to the command
        // keymap (`p` cycled participation, `w` toggled the workspace
        // back to generate). Every printable char — `e` included —
        // must land in the buffer until Enter/Esc.
        let mut screen = Screen::Contest {
            slug: "abc351".to_string(),
            detail: None,
            join: JoinFlow::Setup(JoinDraft {
                workspace: WorkspacePick::Adopt,
                editing_path: true,
                ..JoinDraft::default()
            }),
        };
        for c in "/Users/rebui/evidence/ws".chars() {
            assert!(matches!(act(&mut screen, char_key(c)), Nav::None));
        }
        let Screen::Contest {
            join: JoinFlow::Setup(draft),
            ..
        } = &screen
        else {
            panic!("expected join setup");
        };
        assert!(draft.editing_path, "'e' must not end path editing");
        assert_eq!(draft.path, "/Users/rebui/evidence/ws");
        assert_eq!(draft.participation, Participation::Practice);
        assert_eq!(draft.workspace, WorkspacePick::Adopt);

        assert!(matches!(act(&mut screen, press(KeyCode::Enter)), Nav::None));
        let Screen::Contest {
            join: JoinFlow::Setup(draft),
            ..
        } = &screen
        else {
            panic!("expected join setup");
        };
        assert!(!draft.editing_path);
        assert_eq!(draft.path, "/Users/rebui/evidence/ws");
    }

    fn auth_import_screen(retry: Option<Call>) -> Screen {
        Screen::AuthImport {
            input: String::new(),
            error: None,
            phase: AuthImportPhase::Editing,
            retry,
        }
    }

    fn join_call() -> Call {
        Call::ContestJoin {
            slug: "abc351".to_string(),
            participation: Participation::Contest,
            division: None,
            workspace: None,
        }
    }

    #[test]
    fn auth_required_error_detection() {
        assert!(is_auth_required(
            "AtCoder authentication required: session expired; log in to \
             https://atcoder.jp in a browser"
        ));
        assert!(!is_auth_required("contest not found"));
        assert!(!is_auth_required("daemon unavailable: connection refused"));
    }

    #[test]
    fn join_auth_failure_offers_in_tui_import() {
        // #252: an auth-required join failure stores the call for
        // retry and `i` opens the credential screen — no CLI step.
        let mut screen = Screen::Contest {
            slug: "abc351".to_string(),
            detail: None,
            join: JoinFlow::Done {
                lines: vec!["join failed: AtCoder authentication required".to_string()],
                session: None,
                retry: Some(join_call()),
            },
        };
        let nav = act(&mut screen, char_key('i'));
        let Nav::Push(Screen::AuthImport { retry, .. }) = nav else {
            panic!("i must open the sign-in screen, got {nav:?}");
        };
        assert!(matches!(retry, Some(Call::ContestJoin { .. })));
    }

    /// #252 follow-up: submit flows surface the same in-TUI import —
    /// the daemon's `ac auth import` suffix never reaches the screen.
    #[test]
    fn submit_auth_failure_offers_in_tui_import() {
        let daemon_err = format!(
            "AtCoder authentication required: session expired; {}",
            crate::auth::REAUTH_GUIDANCE
        );
        let shown = submit_stage_error(&daemon_err);
        assert!(shown.contains("authentication required"));
        assert!(!shown.contains("ac auth import"));
        assert!(shown.contains("press i to sign in"));
        assert_eq!(submit_stage_error("contest not found"), "contest not found");

        let mut screen = Screen::Submit {
            session: SessionId::new("s1"),
            task: "abc351_a".to_string(),
            dir: "a".to_string(),
            stage: SubmitStage::Failed(shown),
        };
        let nav = act(&mut screen, char_key('i'));
        assert!(matches!(nav, Nav::Push(Screen::AuthImport { .. })));

        // Non-auth failures keep `i` inert.
        let mut screen = Screen::Submit {
            session: SessionId::new("s1"),
            task: "abc351_a".to_string(),
            dir: "a".to_string(),
            stage: SubmitStage::Failed("no source file".to_string()),
        };
        assert!(matches!(act(&mut screen, char_key('i')), Nav::None));
    }

    #[test]
    fn heuristic_submit_auth_failure_offers_in_tui_import() {
        let mut screen = Screen::HeuristicSubmit {
            session: SessionId::new("s1"),
            experiment: "x1".to_string(),
            candidate: None,
            language: 0,
            stage: HeuristicSubmitStage::Failed(
                "AtCoder authentication required: session expired\npress i to sign in, then submit again"
                    .to_string(),
            ),
        };
        let nav = act(&mut screen, char_key('i'));
        assert!(matches!(nav, Nav::Push(Screen::AuthImport { .. })));
        // `r` still retries the resolve chain.
        let nav = act(&mut screen, char_key('r'));
        assert!(matches!(nav, Nav::Call(Call::SessionResolve { .. })));
    }

    #[test]
    fn auth_import_types_cookie_and_submits() {
        let mut screen = auth_import_screen(Some(join_call()));
        // Empty submit is a local error, not a daemon call.
        assert!(matches!(act(&mut screen, press(KeyCode::Enter)), Nav::None));
        {
            let Screen::AuthImport { error, .. } = &screen else {
                panic!("screen changed");
            };
            assert!(error.is_some());
        }
        // `q` is cookie text while editing — the quit guard treats the
        // screen as typing.
        for c in "REVEL_SESSION=abc123".chars() {
            assert!(matches!(act(&mut screen, char_key(c)), Nav::None));
        }
        let nav = act(&mut screen, press(KeyCode::Enter));
        let Nav::Call(Call::AuthImport { cookie }) = nav else {
            panic!("Enter must issue auth.import, got {nav:?}");
        };
        assert_eq!(cookie, "REVEL_SESSION=abc123");
        let Screen::AuthImport { phase, .. } = &screen else {
            panic!("screen changed");
        };
        assert!(matches!(phase, AuthImportPhase::Working));
    }

    #[test]
    fn auth_import_success_enter_retries_join() {
        let mut screen = Screen::AuthImport {
            input: String::new(),
            error: None,
            phase: AuthImportPhase::Done {
                lines: vec!["credentials stored".to_string()],
                ok: true,
            },
            retry: Some(join_call()),
        };
        let nav = act(&mut screen, press(KeyCode::Enter));
        let Nav::PopCall(Call::ContestJoin { slug, .. }) = nav else {
            panic!("Enter must pop and retry the join, got {nav:?}");
        };
        assert_eq!(slug, "abc351");

        // Without a retry (Status screen entry) Enter just pops.
        let mut screen = Screen::AuthImport {
            input: String::new(),
            error: None,
            phase: AuthImportPhase::Done {
                lines: vec!["credentials stored".to_string()],
                ok: true,
            },
            retry: None,
        };
        assert!(matches!(act(&mut screen, press(KeyCode::Enter)), Nav::Pop));
    }

    #[test]
    fn auth_import_rejection_returns_to_browser_prompt() {
        let mut screen = Screen::AuthImport {
            input: "bad".to_string(),
            error: None,
            phase: AuthImportPhase::Done {
                lines: vec!["import failed".to_string()],
                ok: false,
            },
            retry: None,
        };
        assert!(matches!(act(&mut screen, press(KeyCode::Enter)), Nav::None));
        let Screen::AuthImport { phase, .. } = &screen else {
            panic!("screen changed");
        };
        assert!(matches!(phase, AuthImportPhase::BrowserPrompt));
    }

    #[test]
    fn browser_prompt_enter_starts_browser_login() {
        let mut screen = Screen::AuthImport {
            input: String::new(),
            error: None,
            phase: AuthImportPhase::BrowserPrompt,
            retry: None,
        };
        let nav = act(&mut screen, press(KeyCode::Enter));
        assert!(matches!(nav, Nav::Call(Call::BrowserLogin)));
        let Screen::AuthImport { phase, .. } = &screen else {
            panic!("screen changed");
        };
        assert!(matches!(phase, AuthImportPhase::BrowserWaiting));
    }

    #[test]
    fn status_i_opens_auth_import() {
        let mut screen = Screen::Status {
            auth: None,
            ping: None,
            sessions: 0,
            error: None,
        };
        let nav = act(&mut screen, char_key('i'));
        assert!(matches!(nav, Nav::Push(Screen::AuthImport { .. })));
    }

    #[test]
    fn contest_lookup_enter_opens_contest() {
        let mut screen = Screen::ContestLookup {
            input: String::new(),
            error: None,
        };
        // Empty input is an error, not a navigation.
        assert!(matches!(act(&mut screen, press(KeyCode::Enter)), Nav::None));
        let Screen::ContestLookup { error, .. } = &screen else {
            panic!("screen changed");
        };
        assert!(error.is_some());
        // Typing an atcoder.jp URL normalizes to the slug.
        for c in "https://atcoder.jp/contests/abc351/tasks".chars() {
            assert!(matches!(act(&mut screen, char_key(c)), Nav::None));
        }
        let nav = act(&mut screen, press(KeyCode::Enter));
        let Nav::Push(Screen::Contest { slug, .. }) = nav else {
            panic!("Enter must open the contest, got {nav:?}");
        };
        assert_eq!(slug, "abc351");
    }

    #[test]
    fn contests_filter_narrows_list() {
        let mut screen = Screen::Contests {
            items: json!({"contests": [
                {"id": "abc351", "name": "AtCoder Beginner Contest 351"},
                {"id": "arc001", "name": "AtCoder Regular Contest 001"}
            ]}),
            sel: 0,
            state: Load::Ready,
            filter: String::new(),
            filtering: false,
        };
        assert_eq!(filtered_contest_len(screen_items(&screen), ""), 2);
        // `/` enters filter mode; typing narrows the list.
        assert!(matches!(act(&mut screen, char_key('/')), Nav::None));
        for c in "arc".chars() {
            assert!(matches!(act(&mut screen, char_key(c)), Nav::None));
        }
        let Screen::Contests { items, filter, .. } = &screen else {
            panic!("screen changed");
        };
        assert_eq!(filter, "arc");
        assert_eq!(filtered_contest_len(items, filter), 1);
        assert_eq!(contest_slug_at(items, 0, filter).as_deref(), Some("arc001"));
        // Esc leaves filter mode without popping.
        assert!(matches!(act(&mut screen, press(KeyCode::Esc)), Nav::None));
        let Screen::Contests { filtering, .. } = &screen else {
            panic!("screen changed");
        };
        assert!(!filtering);
    }

    fn screen_items(screen: &Screen) -> &Value {
        let Screen::Contests { items, .. } = screen else {
            panic!("not contests");
        };
        items
    }

    #[test]
    fn home_actions_navigate() {
        let mut screen = Screen::Home {
            sel: 0,
            state: Load::Ready,
        };
        assert!(matches!(
            act(&mut screen, press(KeyCode::Enter)),
            Nav::Push(Screen::Contests { .. })
        ));
        let mut screen = Screen::Home {
            sel: 2,
            state: Load::Ready,
        };
        assert!(matches!(
            act(&mut screen, char_key('r')),
            Nav::Push(Screen::Sessions { .. })
        ));
        let mut screen = Screen::Home {
            sel: 0,
            state: Load::Ready,
        };
        assert!(matches!(
            act(&mut screen, char_key('u')),
            Nav::Push(Screen::ContestLookup { .. })
        ));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn every_screen_hint_lists_quit() {
        let screens = vec![
            Screen::Home {
                sel: 0,
                state: Load::Loading,
            },
            Screen::Sessions {
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            },
            contests_screen(),
            Screen::Contest {
                slug: "abc351".to_string(),
                detail: None,
                join: JoinFlow::Idle,
            },
            Screen::Problems {
                session: SessionId::new("s1"),
                target: None,
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            },
            Screen::Statement {
                session: SessionId::new("s1"),
                target: test_target(),
                problem: "abc351_a".to_string(),
                dir: "a".to_string(),
                lines: Vec::new(),
                scroll: 0,
            },
            analysis_screen(),
            max_solve_screen(MaxPhase::Done(Value::Null)),
            io_generate_screen(IoPhase::Ready(Value::Null)),
            copy_screen(),
            source_analysis_screen(SourcePhase::Running {
                run: "analysis-1".to_string(),
                status: None,
                cancel_requested: false,
            }),
            Screen::Test {
                target: test_target(),
                problem: None,
                phase: TestPhase::Running,
                case_sel: 0,
            },
            Screen::Submit {
                session: SessionId::new("s1"),
                task: "abc351_a".to_string(),
                dir: "a".to_string(),
                stage: SubmitStage::Resolving,
            },
            Screen::Submissions {
                target: test_target(),
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            },
            Screen::Submission {
                id: "sub1".to_string(),
                data: None,
                error: None,
            },
            Screen::Experiments {
                session: None,
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            },
            Screen::Experiment {
                id: "e1".to_string(),
                session: None,
                record: None,
                eval_status: None,
                compare: None,
                notice: None,
                cand_sel: 0,
            },
            Screen::HeuristicHome {
                sel: 0,
                state: Load::Loading,
            },
            Screen::HeuristicSessions {
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            },
            heuristic_hub_screen(SessionId::new("h1")),
            Screen::ToolsetPrepare {
                contest: "ahc001".to_string(),
                draft: ToolsetDraft::default(),
                phase: FormPhase::Editing,
            },
            Screen::HeuristicSeeds {
                session: SessionId::new("h1"),
                toolset: "t1".to_string(),
                items: Value::Null,
                sel: 0,
                selected: Vec::new(),
                state: Load::Loading,
                notice: None,
            },
            Screen::SeedDefine {
                toolset: "t1".to_string(),
                kind: 0,
                spec: 0,
                input: String::new(),
                editing: false,
                phase: FormPhase::Editing,
            },
            Screen::ExperimentDefine {
                session: SessionId::new("h1"),
                toolset: "t1".to_string(),
                seed_sets: vec!["train".to_string()],
                id: String::new(),
                candidates: String::new(),
                build: 0,
                editing: None,
                phase: FormPhase::Editing,
                defined: None,
            },
            Screen::HeuristicSubmit {
                session: SessionId::new("h1"),
                experiment: "e1".to_string(),
                candidate: None,
                language: 0,
                stage: HeuristicSubmitStage::Resolving,
            },
            Screen::HeuristicSubmissions {
                experiment: "e1".to_string(),
                items: Value::Null,
                sel: 0,
                state: Load::Loading,
            },
            Screen::Status {
                auth: None,
                ping: None,
                sessions: 0,
                error: None,
            },
            // `Editing` is excluded: while typing, `q` is cookie text,
            // so its hint correctly advertises `C-c quit` instead.
            Screen::AuthImport {
                input: String::new(),
                error: None,
                phase: AuthImportPhase::Done {
                    lines: Vec::new(),
                    ok: true,
                },
                retry: None,
            },
        ];
        for screen in &screens {
            let hints = key_hints(screen);
            assert!(
                hints.contains("q quit"),
                "hint for {} must mention q quit: {hints}",
                screen_title(screen)
            );
        }
    }

    #[test]
    fn submission_terminal_states() {
        assert!(submission_terminal(
            &json!({"submission": {"state": "final"}})
        ));
        assert!(submission_terminal(
            &json!({"submission": {"state": "not_accepted"}})
        ));
        assert!(!submission_terminal(
            &json!({"submission": {"state": "queued"}})
        ));
        assert!(!submission_terminal(&json!({"submission": {}})));
        assert!(!submission_terminal(&json!(null)));
    }

    #[test]
    fn row_selectors_pick_selected_entry() {
        let sessions = json!({"sessions": [{"id": "s1"}, {"id": "s2"}]});
        assert_eq!(
            session_id_at(&sessions, 1).map(|id| id.as_str().to_string()),
            Some("s2".to_string())
        );
        assert!(session_id_at(&sessions, 2).is_none());

        let contests = json!({"contests": [{"id": "abc351"}]});
        assert_eq!(contest_slug_at(&contests, 0, "").as_deref(), Some("abc351"));

        let problems = json!({"problems": [{"task": "abc351_a", "dir": "a"}]});
        assert_eq!(
            problem_at(&problems, 0),
            Some(("abc351_a".to_string(), "a".to_string()))
        );

        let subs = json!({"submissions": [{"id": "sub1"}]});
        assert_eq!(submission_id_at(&subs, 0).as_deref(), Some("sub1"));

        let exps = json!({"experiments": [{"id": "e1", "status": "running"}]});
        let (id, entry) = experiment_at(&exps, 0).unwrap();
        assert_eq!(id, "e1");
        assert_eq!(entry["status"], "running");
    }

    #[test]
    fn join_result_lines_lists_workspace_and_warnings() {
        let value = json!({
            "workspace": {"root": "/tmp/ws", "problems": [{"name": "A"}, {"name": "B"}]},
            "registration": "registered",
            "job_id": "job1",
            "warnings": ["slow network"]
        });
        let lines = join_result_lines(&value);
        assert!(lines.iter().any(|l| l.contains("/tmp/ws")));
        assert!(lines.iter().any(|l| l.contains("A, B")));
        assert!(lines.iter().any(|l| l.contains("registered")));
        assert!(lines.iter().any(|l| l.contains("warning: slow network")));

        assert_eq!(join_result_lines(&json!({})), vec!["joined".to_string()]);
    }

    #[test]
    fn experiments_call_sends_params_struct_not_null() {
        let call = Call::Experiments { session: None };
        assert_eq!(call.method(), proto::HEURISTIC_EXPERIMENTS);
        let params = call.params();
        let decoded: proto::HeuristicExperimentsParams = serde_json::from_value(params)
            .expect("params must decode as HeuristicExperimentsParams");
        assert_eq!(decoded.session, None);

        // A session scope round-trips through the same params struct.
        let call = Call::Experiments {
            session: Some("h1".to_string()),
        };
        let decoded: proto::HeuristicExperimentsParams =
            serde_json::from_value(call.params()).expect("scoped params decode");
        assert_eq!(decoded.session.as_deref(), Some("h1"));
    }

    // ------------------------------------------------------------------
    // Analysis screens (#158)
    // ------------------------------------------------------------------

    fn analysis_screen() -> Screen {
        Screen::Analysis {
            target: test_target(),
            problem: "a".to_string(),
            spec: None,
            error: None,
            building: false,
            scroll: 0,
        }
    }

    fn max_solve_screen(phase: MaxPhase) -> Screen {
        Screen::MaxSolve {
            target: test_target(),
            problem: "a".to_string(),
            cost: String::new(),
            phase,
            scroll: 0,
        }
    }

    fn io_generate_screen(phase: IoPhase) -> Screen {
        Screen::IoGenerate {
            target: test_target(),
            problem: "a".to_string(),
            style_sel: 0,
            phase,
            scroll: 0,
        }
    }

    fn source_analysis_screen(phase: SourcePhase) -> Screen {
        Screen::SourceAnalysis {
            target: test_target(),
            problem: "a".to_string(),
            phase,
            scroll: 0,
            bounds: BoundsView::default(),
        }
    }

    fn copy_screen() -> Screen {
        Screen::Copy {
            target: test_target(),
            problem: "abc351_a".to_string(),
            sel: 0,
        }
    }

    #[test]
    fn source_analysis_idle_s_submits_run() {
        let mut screen = source_analysis_screen(SourcePhase::Idle);
        let nav = act(&mut screen, char_key('s'));
        assert!(matches!(nav, Nav::Call(Call::SourceAnalyze { .. })));
        let Screen::SourceAnalysis { phase, .. } = &screen else {
            panic!("screen changed");
        };
        assert!(matches!(phase, SourcePhase::Submitting));
        // A second `s` while the submit is in flight is ignored.
        assert!(matches!(act(&mut screen, char_key('s')), Nav::None));
    }

    #[test]
    fn source_analysis_running_x_cancels_once() {
        let mut screen = source_analysis_screen(SourcePhase::Running {
            run: "analysis-1".to_string(),
            status: None,
            cancel_requested: false,
        });
        let nav = act(&mut screen, char_key('x'));
        assert!(matches!(nav, Nav::Call(Call::SourceAnalyzeCancel { run }) if run == "analysis-1"));
        // Once the cancel is acknowledged a second `x` is ignored —
        // the daemon rejects cancels of terminal runs anyway.
        let Screen::SourceAnalysis { phase, .. } = &mut screen else {
            panic!("screen changed");
        };
        let SourcePhase::Running {
            cancel_requested, ..
        } = phase
        else {
            panic!("phase changed");
        };
        *cancel_requested = true;
        assert!(matches!(act(&mut screen, char_key('x')), Nav::None));
    }

    #[test]
    fn source_analysis_terminal_r_resubmits() {
        let mut screen = source_analysis_screen(SourcePhase::Terminal {
            status: json!({"run": "analysis-1", "status": "finished"}),
        });
        let nav = act(&mut screen, char_key('r'));
        assert!(matches!(nav, Nav::Call(Call::SourceAnalyze { .. })));
        let Screen::SourceAnalysis { phase, .. } = &screen else {
            panic!("screen changed");
        };
        assert!(matches!(phase, SourcePhase::Submitting));
    }

    // ------------------------------------------------------------------
    // Finished-report bounds browser (#242)
    // ------------------------------------------------------------------

    /// A minimal `BoundResult` JSON for browser-key tests.
    fn test_bound(scope: &str, cost_kind: &str) -> Value {
        json!({
            "subject": {"scope": scope},
            "cost_kind": cost_kind,
            "value": {
                "symbolic": {"expression": "arg0", "variables": ["arg0"]},
                "upper": {"integer": "10"}
            },
            "derivation": "upper_bound",
            "domain": "worst_case",
            "termination": "proven_terminating",
            "coverage": {"kind": "complete"},
            "validation": "unverified",
            "optimization": "not_applicable",
            "assumptions": [],
            "evidence": [],
            "unresolved": []
        })
    }

    /// A `finished` terminal status carrying `bounds` inside the report.
    fn finished_phase(bounds: &Value) -> SourcePhase {
        SourcePhase::Terminal {
            status: json!({
                "run": "analysis-1",
                "status": "finished",
                "report": {
                    "problem": "a",
                    "task": null,
                    "spec_path": "/p/spec.json",
                    "extraction": {},
                    "binding": null,
                    "io_summaries": [],
                    "io_assumptions": [],
                    "bounds": bounds,
                    "program_errors": [],
                    "notes": []
                }
            }),
        }
    }

    fn bounds_of(screen: &Screen) -> &BoundsView {
        let Screen::SourceAnalysis { bounds, .. } = screen else {
            panic!("screen changed");
        };
        bounds
    }

    #[test]
    fn source_analysis_finished_jk_moves_bound_selection() {
        let mut screen = source_analysis_screen(finished_phase(&json!([
            test_bound("fn_time", "iteration_count"),
            test_bound("fn_space", "bytes_peak"),
        ])));
        assert!(matches!(act(&mut screen, char_key('j')), Nav::None));
        assert_eq!(bounds_of(&screen).sel, 1);
        assert!(matches!(act(&mut screen, char_key('k')), Nav::None));
        assert_eq!(bounds_of(&screen).sel, 0);
        // Selection clamps at both ends.
        assert!(matches!(act(&mut screen, char_key('k')), Nav::None));
        assert_eq!(bounds_of(&screen).sel, 0);
        assert!(matches!(act(&mut screen, press(KeyCode::Down)), Nav::None));
        assert!(matches!(act(&mut screen, press(KeyCode::Down)), Nav::None));
        assert_eq!(bounds_of(&screen).sel, 1);
    }

    #[test]
    fn source_analysis_finished_f_cycles_class_filter() {
        let mut screen = source_analysis_screen(finished_phase(&json!([
            test_bound("fn_time", "iteration_count"),
            test_bound("fn_space", "bytes_peak"),
        ])));
        // all → time → space → other → all.
        for expected in [
            BoundClassFilter::Time,
            BoundClassFilter::Space,
            BoundClassFilter::Other,
            BoundClassFilter::All,
        ] {
            assert!(matches!(act(&mut screen, char_key('f')), Nav::None));
            assert_eq!(bounds_of(&screen).filter, expected);
        }
        // Filtering resets the selection and detail scroll.
        assert!(matches!(act(&mut screen, char_key('j')), Nav::None));
        assert!(matches!(act(&mut screen, char_key('f')), Nav::None));
        let bounds = bounds_of(&screen);
        assert_eq!(bounds.filter, BoundClassFilter::Time);
        assert_eq!(bounds.sel, 0);
        assert_eq!(bounds.scroll, 0);
    }

    #[test]
    fn source_analysis_finished_o_toggles_sort() {
        let mut screen = source_analysis_screen(finished_phase(&json!([
            test_bound("fn_space", "bytes_peak"),
            test_bound("fn_time", "iteration_count"),
        ])));
        assert_eq!(bounds_of(&screen).sort, BoundSort::Report);
        assert!(matches!(act(&mut screen, char_key('o')), Nav::None));
        assert_eq!(bounds_of(&screen).sort, BoundSort::CostKind);
        assert!(matches!(act(&mut screen, char_key('o')), Nav::None));
        assert_eq!(bounds_of(&screen).sort, BoundSort::Report);
    }

    #[test]
    fn source_analysis_finished_tab_and_pgdn_drive_detail_pane() {
        let mut screen = source_analysis_screen(finished_phase(&json!([test_bound(
            "fn_time",
            "iteration_count"
        ),])));
        assert!(!bounds_of(&screen).context);
        assert!(matches!(act(&mut screen, press(KeyCode::Tab)), Nav::None));
        assert!(bounds_of(&screen).context);
        assert!(matches!(
            act(&mut screen, press(KeyCode::PageDown)),
            Nav::None
        ));
        assert_eq!(bounds_of(&screen).scroll, 10);
        assert!(matches!(act(&mut screen, press(KeyCode::Tab)), Nav::None));
        assert!(!bounds_of(&screen).context);
        assert_eq!(bounds_of(&screen).scroll, 0);
    }

    #[test]
    fn source_analysis_finished_s_resubmits_and_resets_browser() {
        let mut screen = source_analysis_screen(finished_phase(&json!([
            test_bound("fn_time", "iteration_count"),
            test_bound("fn_space", "bytes_peak"),
        ])));
        assert!(matches!(act(&mut screen, char_key('j')), Nav::None));
        assert_eq!(bounds_of(&screen).sel, 1);
        let nav = act(&mut screen, char_key('s'));
        assert!(matches!(nav, Nav::Call(Call::SourceAnalyze { .. })));
        let Screen::SourceAnalysis { phase, bounds, .. } = &screen else {
            panic!("screen changed");
        };
        assert!(matches!(phase, SourcePhase::Submitting));
        // Browser position resets; the class filter survives a rerun.
        assert_eq!(bounds.sel, 0);
        assert!(!bounds.context);
    }

    #[test]
    fn source_analysis_finished_empty_bounds_scrolls_context() {
        // No bounds → arrows scroll the run-context pane instead of
        // moving a selection that does not exist.
        let mut screen = source_analysis_screen(finished_phase(&json!([])));
        assert!(matches!(act(&mut screen, char_key('j')), Nav::None));
        assert_eq!(bounds_of(&screen).scroll, 1);
        assert_eq!(bounds_of(&screen).sel, 0);
        assert!(matches!(
            act(&mut screen, press(KeyCode::PageDown)),
            Nav::None
        ));
        assert_eq!(bounds_of(&screen).scroll, 11);
    }

    #[test]
    fn source_analysis_unfinished_terminal_keeps_document_scroll() {
        // A `failed`/`cancelled` terminal status has no report — the
        // old scrollable status view and its keymap still apply.
        let mut screen = source_analysis_screen(SourcePhase::Terminal {
            status: json!({"run": "analysis-1", "status": "failed", "error": "boom"}),
        });
        assert!(matches!(act(&mut screen, char_key('j')), Nav::None));
        let Screen::SourceAnalysis { scroll, bounds, .. } = &screen else {
            panic!("screen changed");
        };
        assert_eq!(*scroll, 1);
        assert_eq!(bounds.scroll, 0);
    }

    #[test]
    fn source_analysis_entry_keys_push_screen() {
        let mut problems = Screen::Problems {
            session: SessionId::new("s1"),
            target: Some(test_target()),
            items: json!({"problems": [{"task": "abc351_a", "dir": "a"}]}),
            sel: 0,
            state: Load::Ready,
        };
        assert!(matches!(
            act(&mut problems, char_key('s')),
            Nav::Push(Screen::SourceAnalysis { .. })
        ));

        let mut statement = Screen::Statement {
            session: SessionId::new("s1"),
            target: test_target(),
            problem: "abc351_a".to_string(),
            dir: "a".to_string(),
            lines: Vec::new(),
            scroll: 0,
        };
        assert!(matches!(
            act(&mut statement, char_key('s')),
            Nav::Push(Screen::SourceAnalysis { .. })
        ));

        let mut analysis = analysis_screen();
        assert!(matches!(
            act(&mut analysis, char_key('s')),
            Nav::Push(Screen::SourceAnalysis { .. })
        ));
    }

    #[test]
    fn source_analysis_call_params_decode() {
        let submit = Call::SourceAnalyze {
            target: test_target(),
            problem: "a".to_string(),
        };
        assert_eq!(submit.method(), proto::SOURCE_ANALYZE);
        let decoded: proto::SourceAnalyzeParams =
            serde_json::from_value(submit.params()).expect("source.analyze params");
        assert_eq!(decoded.problem.as_deref(), Some("a"));
        assert_eq!(decoded.timeout_secs, None);

        let status = Call::SourceAnalyzeStatus {
            run: "analysis-1".to_string(),
        };
        assert_eq!(status.method(), proto::SOURCE_ANALYZE_STATUS);
        let decoded: proto::SourceAnalyzeRunParams =
            serde_json::from_value(status.params()).expect("status params");
        assert_eq!(decoded.run, "analysis-1");

        let cancel = Call::SourceAnalyzeCancel {
            run: "analysis-1".to_string(),
        };
        assert_eq!(cancel.method(), proto::SOURCE_ANALYZE_CANCEL);
        let decoded: proto::SourceAnalyzeRunParams =
            serde_json::from_value(cancel.params()).expect("cancel params");
        assert_eq!(decoded.run, "analysis-1");

        let report = Call::SourceAnalyzeReport {
            run: "analysis-1".to_string(),
        };
        assert_eq!(report.method(), proto::SOURCE_ANALYZE_REPORT);
        let decoded: proto::SourceAnalyzeReportParams =
            serde_json::from_value(report.params()).expect("report params");
        assert_eq!(decoded.run, "analysis-1");
        assert_eq!(decoded.offset, 0);
    }

    #[test]
    fn analysis_keys_issue_analysis_calls() {
        let mut screen = analysis_screen();
        assert!(matches!(
            act(&mut screen, char_key('b')),
            Nav::Call(Call::SpecBuild { .. })
        ));
        let Screen::Analysis { building, .. } = screen else {
            panic!("screen changed");
        };
        assert!(building);
        // A second `b` while the build is in flight is ignored.
        let mut screen = analysis_screen();
        let Screen::Analysis { building, .. } = &mut screen else {
            panic!("screen changed");
        };
        *building = true;
        assert!(matches!(act(&mut screen, char_key('b')), Nav::None));

        let mut screen = analysis_screen();
        assert!(matches!(
            act(&mut screen, char_key('r')),
            Nav::Call(Call::SpecGet { .. })
        ));
        assert!(matches!(
            act(&mut screen, char_key('m')),
            Nav::Push(Screen::MaxSolve { .. })
        ));
        let mut screen = analysis_screen();
        assert!(matches!(
            act(&mut screen, char_key('i')),
            Nav::Push(Screen::IoGenerate { .. })
        ));
    }

    #[test]
    fn max_solve_editing_types_cost_and_solves() {
        let mut screen = max_solve_screen(MaxPhase::Editing);
        for c in "N * M".chars() {
            assert!(matches!(act(&mut screen, char_key(c)), Nav::None));
        }
        // `q` is text while editing, not the global quit key.
        assert!(matches!(act(&mut screen, char_key('q')), Nav::None));
        let Screen::MaxSolve { cost, .. } = &screen else {
            panic!("screen changed");
        };
        assert_eq!(cost.as_str(), "N * Mq");
        // Backspace removes one char.
        assert!(matches!(
            act(&mut screen, press(KeyCode::Backspace)),
            Nav::None
        ));
        let Screen::MaxSolve { cost, .. } = &screen else {
            panic!("screen changed");
        };
        assert_eq!(cost.as_str(), "N * M");

        let nav = act(&mut screen, press(KeyCode::Enter));
        let Nav::Call(Call::MaxSolve { cost, .. }) = nav else {
            panic!("Enter must issue max.solve, got {nav:?}");
        };
        assert_eq!(cost, "N * M");
        let Screen::MaxSolve { phase, .. } = &screen else {
            panic!("screen changed");
        };
        assert!(matches!(phase, MaxPhase::Solving));
    }

    #[test]
    fn max_solve_enter_ignores_empty_cost() {
        let mut screen = max_solve_screen(MaxPhase::Editing);
        assert!(matches!(act(&mut screen, press(KeyCode::Enter)), Nav::None));
        let Screen::MaxSolve { phase, .. } = &screen else {
            panic!("screen changed");
        };
        assert!(matches!(phase, MaxPhase::Editing));
    }

    #[test]
    fn io_generate_tab_cycles_style_and_previews() {
        let mut screen = io_generate_screen(IoPhase::Previewing);
        let nav = act(&mut screen, press(KeyCode::Tab));
        let Nav::Call(Call::IoGenerate { style, write, .. }) = nav else {
            panic!("Tab must issue io.generate, got {nav:?}");
        };
        assert_eq!(style, "scanner");
        assert!(!write);
        let Screen::IoGenerate { style_sel, .. } = &screen else {
            panic!("screen changed");
        };
        assert_eq!(*style_sel, 1);

        // Shift-Tab wraps back to the first style.
        let nav = act(&mut screen, press(KeyCode::BackTab));
        let Nav::Call(Call::IoGenerate { style, .. }) = nav else {
            panic!("BackTab must issue io.generate");
        };
        assert_eq!(style, "token");

        // `w` writes the selected style.
        let nav = act(&mut screen, char_key('w'));
        let Nav::Call(Call::IoGenerate { style, write, .. }) = nav else {
            panic!("w must issue io.generate --write");
        };
        assert_eq!(style, "token");
        assert!(write);
    }

    #[test]
    fn analysis_call_params_decode() {
        let target = test_target();
        let get = Call::SpecGet {
            target: target.clone(),
            problem: "a".to_string(),
        };
        assert_eq!(get.method(), proto::SPEC_GET);
        let decoded: proto::SpecGetParams =
            serde_json::from_value(get.params()).expect("spec.get params");
        assert_eq!(decoded.problem.as_deref(), Some("a"));

        let build = Call::SpecBuild {
            target: target.clone(),
            problem: "a".to_string(),
        };
        assert_eq!(build.method(), proto::SPEC_BUILD);
        let decoded: proto::SpecBuildParams =
            serde_json::from_value(build.params()).expect("spec.build params");
        assert_eq!(decoded.problem.as_deref(), Some("a"));
        assert!(!decoded.refresh);

        let solve = Call::MaxSolve {
            target: target.clone(),
            problem: "a".to_string(),
            cost: "N * M".to_string(),
        };
        assert_eq!(solve.method(), proto::MAX_SOLVE);
        let decoded: proto::MaxSolveParams =
            serde_json::from_value(solve.params()).expect("max.solve params");
        assert_eq!(decoded.cost, "N * M");
        assert_eq!(decoded.name, None);

        let generate = Call::IoGenerate {
            target,
            problem: "a".to_string(),
            style: "scanner".to_string(),
            write: true,
        };
        assert_eq!(generate.method(), proto::IO_GENERATE);
        let decoded: proto::IoGenerateParams =
            serde_json::from_value(generate.params()).expect("io.generate params");
        assert_eq!(decoded.style.as_deref(), Some("scanner"));
        assert!(decoded.write);
    }

    // ------------------------------------------------------------------
    // Problem-operation flows (#239)
    // ------------------------------------------------------------------

    fn problems_screen() -> Screen {
        Screen::Problems {
            session: SessionId::new("s1"),
            target: Some(test_target()),
            items: json!({"problems": [{"task": "abc351_a", "dir": "a"}]}),
            sel: 0,
            state: Load::Ready,
        }
    }

    fn statement_screen() -> Screen {
        Screen::Statement {
            session: SessionId::new("s1"),
            target: test_target(),
            problem: "abc351_a".to_string(),
            dir: "a".to_string(),
            lines: Vec::new(),
            scroll: 0,
        }
    }

    #[test]
    fn problems_operation_keys_reach_flows() {
        let mut screen = problems_screen();
        // `e` resolves the workspace root for the external editor.
        assert!(matches!(
            act(&mut screen, char_key('e')),
            Nav::Call(Call::EditorResolve { .. })
        ));
        // `c` opens the copy picker for the selected problem.
        assert!(matches!(
            act(&mut screen, char_key('c')),
            Nav::Push(Screen::Copy { .. })
        ));
        // `g` fetches official samples for every problem.
        assert!(matches!(
            act(&mut screen, char_key('g')),
            Nav::Call(Call::ProblemSamples { all: true, .. })
        ));
    }

    #[test]
    fn statement_operation_keys_reach_flows() {
        let mut screen = statement_screen();
        assert!(matches!(
            act(&mut screen, char_key('e')),
            Nav::Call(Call::EditorResolve { .. })
        ));
        assert!(matches!(
            act(&mut screen, char_key('c')),
            Nav::Push(Screen::Copy { .. })
        ));
        assert!(matches!(
            act(&mut screen, char_key('g')),
            Nav::Call(Call::ProblemSamples { all: true, .. })
        ));
    }

    #[test]
    fn operation_keys_are_inert_without_a_problem() {
        let mut screen = Screen::Problems {
            session: SessionId::new("s1"),
            target: None,
            items: Value::Null,
            sel: 0,
            state: Load::Loading,
        };
        for key in ['e', 'c', 'g'] {
            assert!(
                matches!(act(&mut screen, char_key(key)), Nav::None),
                "{key} must be inert while the problem list is not ready"
            );
        }
    }

    #[test]
    fn copy_screen_enter_copies_selected_kind() {
        let mut screen = copy_screen();
        // Selection starts on `link`; `j` moves to `statement`.
        let nav = act(&mut screen, press(KeyCode::Enter));
        let Nav::Call(Call::ProblemCopy { kind, .. }) = nav else {
            panic!("Enter must issue problem.copy, got {nav:?}");
        };
        assert_eq!(kind, proto::CopyKind::Link);

        act(&mut screen, char_key('j'));
        let nav = act(&mut screen, press(KeyCode::Enter));
        let Nav::Call(Call::ProblemCopy { kind, problem, .. }) = nav else {
            panic!("Enter must issue problem.copy, got {nav:?}");
        };
        assert_eq!(kind, proto::CopyKind::Statement);
        assert_eq!(problem, "abc351_a");

        // `k` wraps back up; selection never leaves the row range.
        act(&mut screen, char_key('k'));
        act(&mut screen, char_key('k'));
        let Screen::Copy { sel, .. } = screen else {
            panic!("screen changed");
        };
        assert_eq!(sel, 0);
    }

    #[test]
    fn problem_operation_call_params_decode() {
        let target = test_target();
        let copy = Call::ProblemCopy {
            target: target.clone(),
            problem: "abc351_a".to_string(),
            kind: proto::CopyKind::Samples,
        };
        assert_eq!(copy.method(), proto::PROBLEM_COPY);
        let decoded: proto::ProblemCopyParams =
            serde_json::from_value(copy.params()).expect("problem.copy params");
        assert_eq!(decoded.kind, proto::CopyKind::Samples);
        assert_eq!(decoded.problem, "abc351_a");

        let samples = Call::ProblemSamples {
            target: target.clone(),
            problem: None,
            all: true,
        };
        assert_eq!(samples.method(), proto::PROBLEM_SAMPLES);
        let decoded: proto::ProblemSamplesParams =
            serde_json::from_value(samples.params()).expect("problem.samples params");
        assert!(decoded.all);
        assert_eq!(decoded.problem, None);

        let edit = Call::EditorResolve {
            session: SessionId::new("s1"),
            dir: "a".to_string(),
        };
        assert_eq!(edit.method(), proto::SESSION_GET);
        assert_eq!(edit.params(), json!({ "id": "s1" }));
    }

    #[test]
    fn samples_summary_counts_outcomes() {
        let value = json!({"problems": [
            {"problem": "a", "samples": 2},
            {"problem": "b", "error": "no statement"},
            {"problem": "c", "samples": 3}
        ]});
        let summary = samples_summary(&value);
        assert!(summary.contains("2/3 problems"), "{summary}");
        assert!(summary.contains("5 sample pairs"), "{summary}");
        assert!(summary.contains("b: no statement"), "{summary}");

        assert_eq!(
            samples_summary(&json!({"problems": []})),
            "samples: no problems in session"
        );
        assert_eq!(
            samples_summary(&json!({})),
            "samples: unexpected report shape"
        );
    }

    #[test]
    fn existing_solution_source_prefers_src_main() {
        let dir = tempfile::tempdir().expect("tempdir");
        let problem = dir.path().join("a");
        std::fs::create_dir_all(problem.join("src")).expect("mkdir");
        std::fs::write(problem.join("main.rs"), "fn main() {}\n").expect("write flat");
        assert_eq!(
            existing_solution_source(&problem).as_deref(),
            Some(problem.join("main.rs").as_path())
        );
        std::fs::write(problem.join("src").join("main.rs"), "fn main() {}\n").expect("write src");
        assert_eq!(
            existing_solution_source(&problem).as_deref(),
            Some(problem.join("src").join("main.rs").as_path())
        );
        assert!(existing_solution_source(&dir.path().join("missing")).is_none());
    }

    // ------------------------------------------------------------------
    // Daemon reconnect (#149)
    // ------------------------------------------------------------------

    /// Binds a throwaway IPC daemon in a tempdir; the returned
    /// [`tempfile::TempDir`] must be held for the socket to stay
    /// reachable. The accept thread dies with the test process.
    #[cfg(unix)]
    fn start_test_daemon() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("ac.sock");
        let listener = ac_ipc::transport::bind_unix(&socket).expect("bind");
        let handler: Arc<dyn ac_ipc::RequestHandler> =
            Arc::new(|_method: &str, _params: Value| Ok(json!({})));
        let options = ac_ipc::ServerOptions::new(
            "test-daemon",
            ac_ipc::transport::local_uid().expect("uid"),
            handler,
        );
        thread::spawn(move || {
            let _ = ac_ipc::serve(&listener, options);
        });
        (dir, socket)
    }

    #[cfg(unix)]
    fn test_client(socket: &std::path::Path) -> Client {
        ac_ipc::connect_unix(socket, &ac_ipc::ClientOptions::default()).expect("connect")
    }

    /// Pumps `drain_connect` until the in-flight attempt reports.
    #[cfg(unix)]
    fn wait_reconnect(app: &mut App) {
        for _ in 0..1000 {
            app.drain_connect();
            if !app.reconnecting {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("reconnect attempt did not finish");
    }

    /// Builds an `App` on a live test daemon; tests then drive
    /// `handle_result` directly with the `Closed` error a dead
    /// connection produces.
    #[cfg(unix)]
    fn app_on_test_daemon(socket: &std::path::Path) -> App {
        App::new(test_client(socket))
    }

    #[test]
    #[cfg(unix)]
    fn reconnect_swaps_client_and_reloads_screen() {
        let (_dir_a, socket_a) = start_test_daemon();
        let (_dir_b, socket_b) = start_test_daemon();
        let mut app = app_on_test_daemon(&socket_a);
        let reconnect_socket = socket_b.clone();
        app.connect = Arc::new(move || {
            ac_ipc::connect_unix(&reconnect_socket, &ac_ipc::ClientOptions::default())
                .map_err(|err| CommandError::failure(err.to_string()))
        });

        app.handle_result(
            Call::Ping,
            Err("connection to daemon is closed".to_string()),
        );
        assert!(app.ping.is_none());
        assert!(app.reconnecting);

        wait_reconnect(&mut app);
        assert_eq!(app.client_gen, 1);
        assert_eq!(app.message.as_deref(), Some("daemon reconnected"));
        // The new client really works against the "restarted" daemon.
        assert!(app.client.call(proto::PING, Value::Null).is_ok());
        // `screen_entered` re-issued the Sessions entry calls, all on
        // the new client generation.
        assert!(!app.pending.is_empty());
        assert!(
            app.pending
                .values()
                .all(|pending| pending.generation == app.client_gen)
        );
        assert!(
            app.pending
                .values()
                .any(|pending| matches!(pending.call, Call::Ping))
        );
    }

    #[test]
    #[cfg(unix)]
    fn stale_results_from_the_old_client_are_dropped() {
        let (_dir_a, socket_a) = start_test_daemon();
        let (_dir_b, socket_b) = start_test_daemon();
        let mut app = app_on_test_daemon(&socket_a);
        let reconnect_socket = socket_b.clone();
        app.connect = Arc::new(move || {
            ac_ipc::connect_unix(&reconnect_socket, &ac_ipc::ClientOptions::default())
                .map_err(|err| CommandError::failure(err.to_string()))
        });

        app.handle_result(
            Call::Ping,
            Err("connection to daemon is closed".to_string()),
        );
        wait_reconnect(&mut app);
        // Ignore the reload calls' late worker results so the manual
        // channel sends below are the only ones `drain_results` sees.
        app.pending.clear();

        let stale_id = app.next_call;
        app.next_call += 1;
        app.pending.insert(
            stale_id,
            PendingCall {
                call: Call::Ping,
                generation: 0,
                issued_at: Instant::now(),
            },
        );
        app.result_tx
            .send((stale_id, Ok(json!({"pong": true}))))
            .expect("send");
        app.drain_results();
        assert!(app.ping.is_none(), "stale result must be dropped");

        let fresh_id = app.next_call;
        app.next_call += 1;
        app.pending.insert(
            fresh_id,
            PendingCall {
                call: Call::Ping,
                generation: app.client_gen,
                issued_at: Instant::now(),
            },
        );
        app.result_tx
            .send((fresh_id, Ok(json!({"pong": true}))))
            .expect("send");
        app.drain_results();
        assert!(app.ping.is_some(), "current-generation result applies");
    }

    /// A call past its budget resolves through its own error path
    /// instead of pinning the screen on `loading…` forever (#277).
    #[test]
    #[cfg(unix)]
    fn expired_call_surfaces_timeout_instead_of_loading_forever() {
        let (_dir, socket) = start_test_daemon();
        let mut app = app_on_test_daemon(&socket);
        app.screen = Screen::Contest {
            slug: "abc480".to_string(),
            detail: None,
            join: JoinFlow::Idle,
        };
        let id = app.next_call;
        app.next_call += 1;
        app.pending.insert(
            id,
            PendingCall {
                call: Call::ContestShow {
                    slug: "abc480".to_string(),
                },
                generation: app.client_gen,
                issued_at: Instant::now()
                    .checked_sub(CALL_TIMEOUT + Duration::from_secs(1))
                    .expect("uptime exceeds the call timeout"),
            },
        );
        // Calls that wait indefinitely (`ping` here) never expire.
        let ping_id = app.next_call;
        app.next_call += 1;
        app.pending.insert(
            ping_id,
            PendingCall {
                call: Call::Ping,
                generation: app.client_gen,
                issued_at: Instant::now()
                    .checked_sub(CALL_TIMEOUT + Duration::from_secs(1))
                    .expect("uptime exceeds the call timeout"),
            },
        );

        app.expire_calls();

        assert!(app.pending.contains_key(&ping_id));
        assert!(!app.pending.contains_key(&id));
        let Screen::Contest { detail, .. } = &app.screen else {
            panic!("screen changed");
        };
        let detail = detail.as_ref().expect("detail resolved");
        assert!(
            detail["error"]
                .as_str()
                .is_some_and(|err| err.contains("timed out")),
            "unexpected detail: {detail}"
        );
    }

    /// A `contest.show` result for a contest the user already left must
    /// not overwrite the current screen's detail (#277).
    #[test]
    #[cfg(unix)]
    fn contest_show_result_for_other_slug_is_ignored() {
        let (_dir, socket) = start_test_daemon();
        let mut app = app_on_test_daemon(&socket);
        app.screen = Screen::Contest {
            slug: "abc480".to_string(),
            detail: None,
            join: JoinFlow::Idle,
        };
        app.handle_result(
            Call::ContestShow {
                slug: "abc481".to_string(),
            },
            Ok(json!({ "title": "other contest" })),
        );
        let Screen::Contest { detail, .. } = &app.screen else {
            panic!("screen changed");
        };
        assert!(detail.is_none(), "stale slug must not fill detail");

        app.handle_result(
            Call::ContestShow {
                slug: "abc480".to_string(),
            },
            Ok(json!({ "title": "abc480" })),
        );
        let Screen::Contest { detail, .. } = &app.screen else {
            panic!("screen changed");
        };
        assert_eq!(detail.as_ref().unwrap()["title"], "abc480");
    }

    #[test]
    #[cfg(unix)]
    fn failed_reconnect_stays_down_and_retries_on_next_poll() {
        let (_dir, socket) = start_test_daemon();
        let mut app = app_on_test_daemon(&socket);
        app.connect = Arc::new(|| Err(CommandError::unavailable("daemon not running")));

        app.handle_result(
            Call::Ping,
            Err("connection to daemon is closed".to_string()),
        );
        wait_reconnect(&mut app);
        assert!(!app.reconnecting);
        assert_eq!(app.client_gen, 0);
        assert!(app.ping.is_none());

        // The next failed ping starts another attempt — the TUI keeps
        // polling while the daemon is genuinely down.
        app.handle_result(
            Call::Ping,
            Err("connection to daemon is closed".to_string()),
        );
        assert!(app.reconnecting);
        wait_reconnect(&mut app);
        assert_eq!(app.client_gen, 0);
    }

    #[test]
    #[cfg(unix)]
    fn reconnect_attempts_are_single_flight() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (_dir, socket) = start_test_daemon();
        let mut app = app_on_test_daemon(&socket);
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        app.connect = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(200));
            Err(CommandError::unavailable("daemon not running"))
        });

        for _ in 0..3 {
            app.handle_result(
                Call::Ping,
                Err("connection to daemon is closed".to_string()),
            );
        }
        wait_reconnect(&mut app);
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    /// `session.get` for the editor flow resolves the solution file
    /// under the workspace root and queues the launch; a missing source
    /// falls back to the conventional `src/main.rs` path (#239).
    #[test]
    #[cfg(unix)]
    fn editor_resolve_maps_workspace_root_to_source_file() {
        let (_dir, socket) = start_test_daemon();
        let mut app = app_on_test_daemon(&socket);
        let ws = tempfile::tempdir().expect("workspace");
        let problem_dir = ws.path().join("a");
        std::fs::create_dir_all(problem_dir.join("src")).expect("mkdir");
        let source = problem_dir.join("src").join("main.rs");
        std::fs::write(&source, "fn main() {}\n").expect("write");

        app.handle_result(
            Call::EditorResolve {
                session: SessionId::new("s1"),
                dir: "a".to_string(),
            },
            Ok(json!({"workspace_root": ws.path().to_string_lossy()})),
        );
        assert_eq!(app.editor_request.as_deref(), Some(source.as_path()));

        // A problem without any source file still targets the
        // conventional path so the editor can create it.
        app.editor_request = None;
        app.handle_result(
            Call::EditorResolve {
                session: SessionId::new("s1"),
                dir: "b".to_string(),
            },
            Ok(json!({"workspace_root": ws.path().to_string_lossy()})),
        );
        assert_eq!(
            app.editor_request.as_deref(),
            Some(ws.path().join("b").join("src").join("main.rs").as_path())
        );

        // A session without a workspace root surfaces a note instead.
        app.editor_request = None;
        app.message = None;
        app.handle_result(
            Call::EditorResolve {
                session: SessionId::new("s1"),
                dir: "a".to_string(),
            },
            Ok(json!({})),
        );
        assert!(app.editor_request.is_none());
        assert!(app.message.is_some());
    }

    /// #265: a terminal status whose report did not fit one IPC frame
    /// detours through `FetchingReport`; the paged
    /// `source.analyze.report` result attaches the reassembled report
    /// and lands on `Terminal`, while a fetch failure keeps the status
    /// document and records `report_error`.
    #[test]
    #[cfg(unix)]
    fn source_analysis_report_paging_transitions() {
        let (_dir, socket) = start_test_daemon();
        let mut app = app_on_test_daemon(&socket);
        let run = "analysis-1".to_string();
        let running = || {
            source_analysis_screen(SourcePhase::Running {
                run: run.clone(),
                status: None,
                cancel_requested: false,
            })
        };
        let status_call = || Call::SourceAnalyzeStatus { run: run.clone() };
        let report_call = || Call::SourceAnalyzeReport { run: run.clone() };

        // A small inline report goes straight to Terminal.
        app.screen = running();
        app.handle_result(
            status_call(),
            Ok(json!({"run": run, "status": "finished", "report": {"bounds": []}})),
        );
        assert!(matches!(
            &app.screen,
            Screen::SourceAnalysis {
                phase: SourcePhase::Terminal { .. },
                ..
            }
        ));

        // `report: null` + `report_bytes` means the report is paged.
        app.screen = running();
        app.handle_result(
            status_call(),
            Ok(json!({
                "run": run,
                "status": "finished",
                "report": null,
                "report_available": true,
                "report_bytes": 24_000_000_u64,
            })),
        );
        assert!(matches!(
            &app.screen,
            Screen::SourceAnalysis {
                phase: SourcePhase::FetchingReport { .. },
                ..
            }
        ));

        app.handle_result(
            report_call(),
            Ok(json!({"bounds": [{"subject": {"scope": "fn"}}]})),
        );
        let Screen::SourceAnalysis {
            phase: SourcePhase::Terminal { status },
            ..
        } = &app.screen
        else {
            panic!("expected terminal phase");
        };
        assert_eq!(status["report"]["bounds"][0]["subject"]["scope"], "fn");

        // A failed page fetch still reaches Terminal with the error
        // attached so the run context stays inspectable.
        app.screen = running();
        app.handle_result(
            status_call(),
            Ok(json!({
                "run": run,
                "status": "finished",
                "report": null,
                "report_available": true,
                "report_bytes": 24_000_000_u64,
            })),
        );
        app.handle_result(report_call(), Err("daemon went away".to_string()));
        let Screen::SourceAnalysis {
            phase: SourcePhase::Terminal { status },
            ..
        } = &app.screen
        else {
            panic!("expected terminal phase");
        };
        assert_eq!(status["report_error"], "daemon went away");
        assert!(status["report"].is_null());
    }

    // ------------------------------------------------------------------
    // AHC (heuristic) flow keymap + parsing tests (#240)
    // ------------------------------------------------------------------

    fn heuristic_sessions_doc() -> Value {
        json!({
            "sessions": [
                {"id": "a1", "kind": "algorithm", "phase": "active"},
                {"id": "h1", "kind": "heuristic", "phase": "active",
                 "contest": {"slug": "ahc001"}},
                {"id": "h2", "kind": "heuristic", "phase": "practice",
                 "contest": {"slug": "ahc002"}}
            ]
        })
    }

    #[test]
    fn home_a_opens_heuristic_home() {
        let mut home = Screen::Home {
            sel: 5,
            state: Load::Loading,
        };
        match act(&mut home, char_key('a')) {
            Nav::Push(Screen::HeuristicHome { .. }) => {}
            other => panic!("expected HeuristicHome push, got {other:?}"),
        }
    }

    #[test]
    fn heuristic_sessions_filter_kind_and_enter_opens_hub() {
        let mut screen = Screen::HeuristicSessions {
            items: heuristic_sessions_doc(),
            sel: 0,
            state: Load::Ready,
        };
        // Only the two heuristic-kind sessions are navigable.
        act(&mut screen, char_key('j'));
        match act(&mut screen, press(KeyCode::Enter)) {
            Nav::Push(Screen::HeuristicHub { session, .. }) => {
                assert_eq!(session.as_str(), "h2");
            }
            other => panic!("expected HeuristicHub push, got {other:?}"),
        }
        // Out-of-range selection never opens a session.
        let mut screen = Screen::HeuristicSessions {
            items: heuristic_sessions_doc(),
            sel: 9,
            state: Load::Ready,
        };
        assert!(matches!(act(&mut screen, press(KeyCode::Enter)), Nav::None));
    }

    #[test]
    fn toolset_prepare_requires_problem_then_calls_daemon() {
        let mut screen = Screen::ToolsetPrepare {
            contest: "ahc001".to_string(),
            draft: ToolsetDraft::default(),
            phase: FormPhase::Editing,
        };
        // Enter without a problem label is a local error, no call.
        assert!(matches!(act(&mut screen, press(KeyCode::Enter)), Nav::None));
        let Screen::ToolsetPrepare { draft, phase, .. } = &screen else {
            panic!()
        };
        assert!(matches!(phase, FormPhase::Editing));
        assert!(draft.error.is_some());

        // Type a problem label, cycle pickers, then submit.
        act(&mut screen, char_key('e'));
        for c in "a".chars() {
            act(&mut screen, char_key(c));
        }
        act(&mut screen, press(KeyCode::Enter)); // leave text edit
        act(&mut screen, char_key('d')); // direction → minimize
        act(&mut screen, char_key('k')); // kind → relative
        act(&mut screen, char_key('p')); // protocol → batch
        match act(&mut screen, press(KeyCode::Enter)) {
            Nav::Call(Call::ToolsetPrepare {
                contest,
                problem,
                score_direction,
                score_kind,
                protocol,
            }) => {
                assert_eq!(contest, "ahc001");
                assert_eq!(problem, "a");
                assert_eq!(
                    score_direction,
                    ac_heuristic::toolset::ScoreDirection::Minimize
                );
                assert_eq!(
                    score_kind,
                    ac_heuristic::toolset::ScoreKind::RelativeReference
                );
                assert_eq!(protocol, Some(ac_heuristic::toolset::ToolProtocol::Batch));
            }
            other => panic!("expected ToolsetPrepare call, got {other:?}"),
        }
        let Screen::ToolsetPrepare { phase, .. } = &screen else {
            panic!()
        };
        assert!(matches!(phase, FormPhase::Working));
    }

    #[test]
    fn seed_spec_parsing_matches_cli_shapes() {
        // range: `START END STEP`
        match parse_seed_spec(0, "1 100 7").expect("range") {
            proto::SeedSpecParams::Range { start, end, step } => {
                assert_eq!((start, end, step), (1, 100, 7));
            }
            other => panic!("unexpected spec {other:?}"),
        }
        assert!(parse_seed_spec(0, "1 100").is_err());
        assert!(parse_seed_spec(0, "1 100 0").is_err());
        // values: comma-separated
        match parse_seed_spec(1, "3, 1,2").expect("values") {
            proto::SeedSpecParams::Values { values } => assert_eq!(values, vec![3, 1, 2]),
            other => panic!("unexpected spec {other:?}"),
        }
        assert!(parse_seed_spec(1, "a,b").is_err());
        // file: raw path
        match parse_seed_spec(2, "seeds.txt").expect("file") {
            proto::SeedSpecParams::File { path } => assert_eq!(path, PathBuf::from("seeds.txt")),
            other => panic!("unexpected spec {other:?}"),
        }
        assert!(parse_seed_spec(0, "  ").is_err());
    }

    #[test]
    fn seed_define_form_cycles_and_submits() {
        let mut screen = Screen::SeedDefine {
            toolset: "t1".to_string(),
            kind: 0,
            spec: 0,
            input: String::new(),
            editing: false,
            phase: FormPhase::Editing,
        };
        act(&mut screen, char_key('k')); // kind → eval
        act(&mut screen, press(KeyCode::Tab)); // spec → values
        act(&mut screen, char_key('e'));
        for c in "5,6".chars() {
            act(&mut screen, char_key(c));
        }
        act(&mut screen, press(KeyCode::Enter)); // done editing
        match act(&mut screen, press(KeyCode::Enter)) {
            Nav::Call(Call::SeedDefine {
                toolset,
                kind,
                spec,
            }) => {
                assert_eq!(toolset, "t1");
                assert!(matches!(kind, proto::SeedKindName::Eval));
                assert!(matches!(
                    spec,
                    proto::SeedSpecParams::Values { ref values } if values == &vec![5, 6]
                ));
            }
            other => panic!("expected SeedDefine call, got {other:?}"),
        }
    }

    #[test]
    fn seeds_space_toggles_selection_into_define() {
        let items = json!({
            "seed_sets": [
                {"id": "train-a", "kind": "train", "entries": [1, 2]},
                {"id": "eval-a", "kind": "eval", "entries": [3]}
            ]
        });
        let mut screen = Screen::HeuristicSeeds {
            session: SessionId::new("h1"),
            toolset: "t1".to_string(),
            items,
            sel: 0,
            selected: Vec::new(),
            state: Load::Ready,
            notice: None,
        };
        act(&mut screen, press(KeyCode::Char(' ')));
        act(&mut screen, char_key('j'));
        act(&mut screen, press(KeyCode::Char(' ')));
        // Toggling the first row again removes it.
        act(&mut screen, char_key('k'));
        act(&mut screen, press(KeyCode::Char(' ')));
        let Screen::HeuristicSeeds { selected, .. } = &screen else {
            panic!()
        };
        assert_eq!(selected, &vec!["eval-a".to_string()]);

        // Enter carries the selection into the define form.
        match act(&mut screen, press(KeyCode::Enter)) {
            Nav::Push(Screen::ExperimentDefine {
                seed_sets, toolset, ..
            }) => {
                assert_eq!(seed_sets, vec!["eval-a".to_string()]);
                assert_eq!(toolset, "t1");
            }
            other => panic!("expected ExperimentDefine push, got {other:?}"),
        }
    }

    #[test]
    fn experiment_define_parses_candidates_and_build() {
        let params = build_experiment_params(
            &SessionId::new("h1"),
            "t1",
            &["train-a".to_string()],
            "exp1",
            "a=src/a.rs, src/b.rs",
            2, // rustc
        )
        .expect("params");
        assert_eq!(params.id, "exp1");
        assert_eq!(params.session.as_deref(), Some("h1"));
        assert_eq!(params.toolset, "t1");
        assert_eq!(params.seed_sets, vec!["train-a".to_string()]);
        assert_eq!(params.candidates.len(), 2);
        assert_eq!(params.candidates[0].id, "a");
        assert_eq!(params.candidates[0].source, PathBuf::from("src/a.rs"));
        // Bare path takes the file stem as id.
        assert_eq!(params.candidates[1].id, "b");
        assert!(
            params.candidates[0]
                .build
                .as_ref()
                .is_some_and(|b| b.mode == ac_heuristic::experiment::build::SolverBuildMode::Rustc)
        );

        // Missing id / seed sets / candidates are local errors.
        assert!(
            build_experiment_params(
                &SessionId::new("h1"),
                "t1",
                &["s".to_string()],
                " ",
                "a=x.rs",
                0,
            )
            .is_err()
        );
        assert!(
            build_experiment_params(&SessionId::new("h1"), "t1", &[], "e", "a=x.rs", 0,).is_err()
        );
        assert!(
            build_experiment_params(
                &SessionId::new("h1"),
                "t1",
                &["s".to_string()],
                "e",
                "  ",
                0,
            )
            .is_err()
        );
    }

    #[test]
    fn experiment_eval_keys_cover_holdout_and_submit_entry() {
        let mut screen = Screen::Experiment {
            id: "e1".to_string(),
            session: Some("h1".to_string()),
            record: None,
            eval_status: None,
            compare: None,
            notice: None,
            cand_sel: 0,
        };
        match act(&mut screen, char_key('e')) {
            Nav::Call(Call::EvalStart {
                experiment,
                holdout,
            }) => {
                assert_eq!(experiment, "e1");
                assert!(!holdout);
            }
            other => panic!("expected EvalStart, got {other:?}"),
        }
        match act(&mut screen, char_key('E')) {
            Nav::Call(Call::EvalStart { holdout, .. }) => assert!(holdout),
            other => panic!("expected holdout EvalStart, got {other:?}"),
        }
        // `u` opens the heuristic submit flow only with a session.
        match act(&mut screen, char_key('u')) {
            Nav::Push(Screen::HeuristicSubmit {
                session,
                experiment,
                stage: HeuristicSubmitStage::Resolving,
                ..
            }) => {
                assert_eq!(session.as_str(), "h1");
                assert_eq!(experiment, "e1");
            }
            other => panic!("expected HeuristicSubmit push, got {other:?}"),
        }
        // Without a session `u` is inert.
        let mut screen = Screen::Experiment {
            id: "e1".to_string(),
            session: None,
            record: None,
            eval_status: None,
            compare: None,
            notice: None,
            cand_sel: 0,
        };
        assert!(matches!(act(&mut screen, char_key('u')), Nav::None));
    }

    #[test]
    fn heuristic_submit_preview_confirm_sends_exact_params() {
        let target = ResolvedTarget {
            kind: CompetitionKind::Heuristic,
            contest: Some("ahc001".to_string()),
            ..test_target()
        };
        let mut screen = Screen::HeuristicSubmit {
            session: SessionId::new("h1"),
            experiment: "e1".to_string(),
            candidate: None,
            language: 0,
            stage: HeuristicSubmitStage::Preview {
                target: target.clone(),
                experiment: "e1".to_string(),
                candidate: Some("a".to_string()),
                language: "rust".to_string(),
                lines: vec![],
            },
        };
        match act(&mut screen, char_key('y')) {
            Nav::Call(Call::HeuristicSubmit {
                target: sent_target,
                experiment,
                candidate,
                language,
                problem,
            }) => {
                assert_eq!(sent_target.contest.as_deref(), Some("ahc001"));
                assert_eq!(experiment, "e1");
                assert_eq!(candidate.as_deref(), Some("a"));
                assert_eq!(language, "rust");
                assert!(problem.is_none());
            }
            other => panic!("expected HeuristicSubmit call, got {other:?}"),
        }
        let Screen::HeuristicSubmit { stage, .. } = &screen else {
            panic!()
        };
        assert!(matches!(stage, HeuristicSubmitStage::Sending));

        // `l` cycles the language stored on the preview.
        let mut screen = Screen::HeuristicSubmit {
            session: SessionId::new("h1"),
            experiment: "e1".to_string(),
            candidate: None,
            language: 0,
            stage: HeuristicSubmitStage::Preview {
                target,
                experiment: "e1".to_string(),
                candidate: None,
                language: "rust".to_string(),
                lines: vec![],
            },
        };
        act(&mut screen, char_key('l'));
        let Screen::HeuristicSubmit { stage, .. } = &screen else {
            panic!()
        };
        let HeuristicSubmitStage::Preview { language, .. } = stage else {
            panic!()
        };
        assert_eq!(language, "c++");
    }

    #[test]
    fn heuristic_hub_enter_opens_seeds_for_selected_toolset() {
        let mut screen = heuristic_hub_screen(SessionId::new("h1"));
        let Screen::HeuristicHub { toolsets, .. } = &mut screen else {
            panic!()
        };
        *toolsets = json!({
            "toolsets": [
                {"id": "t1", "contest": "ahc001", "problem": "a", "status": "ready"},
                {"id": "t2", "contest": "ahc001", "problem": "b", "status": "ready"}
            ]
        });
        act(&mut screen, char_key('j'));
        match act(&mut screen, press(KeyCode::Enter)) {
            Nav::Push(Screen::HeuristicSeeds { toolset, .. }) => {
                assert_eq!(toolset, "t2");
            }
            other => panic!("expected HeuristicSeeds push, got {other:?}"),
        }
    }
}
