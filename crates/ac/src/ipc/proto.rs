//! Internal request protocol between the `ac` CLI and its daemon.
//!
//! Methods are dot-separated names carried in `ClientMessage::Request`;
//! params and results are JSON values described by `docs/cli.md`. The
//! same module serves both sides of the boundary — the CLI builds
//! params, the daemon's [`crate::daemon`] handler deserializes them —
//! so the wire shape has exactly one definition.
//!
//! Implemented methods cover session lifecycle, target resolution, and
//! liveness. Methods whose backends land in later issues (#21–#39) are
//! listed in [`STUB_METHODS`] and answer `unimplemented` until then.

use std::path::PathBuf;

use ac_session::session::{
    CompetitionKind, ContestSession, Participation, SessionId, SessionTransition,
};
use serde::{Deserialize, Serialize};

/// `ping`: liveness and version probe.
pub const PING: &str = "ping";

/// `session.create`: register a new [`ContestSession`].
pub const SESSION_CREATE: &str = "session.create";
/// `session.list`: all registered sessions.
pub const SESSION_LIST: &str = "session.list";
/// `session.get`: one session by id.
pub const SESSION_GET: &str = "session.get";
/// `session.delete`: remove a session by id.
pub const SESSION_DELETE: &str = "session.delete";
/// `session.transition`: apply a lifecycle [`SessionTransition`].
pub const SESSION_TRANSITION: &str = "session.transition";
/// `session.resolve`: resolve operation hints to one session
/// ([`TargetRequest`](ac_session::resolve::TargetRequest) →
/// [`ResolvedTarget`](ac_session::resolve::ResolvedTarget)).
pub const SESSION_RESOLVE: &str = "session.resolve";
/// `work_unit.resolve`: resolve local or official work-unit bindings
/// without requiring a session ([`TargetRequest`](ac_session::resolve::TargetRequest) →
/// [`ResolvedUnitTarget`](ac_session::resolve::ResolvedUnitTarget)).
pub const WORK_UNIT_RESOLVE: &str = "work_unit.resolve";
/// `work_unit.list`: every persisted work-unit binding under the
/// project root, each with its best session association (#504). The
/// sessionless counterpart of `session.list` for observation surfaces.
pub const WORK_UNIT_LIST: &str = "work_unit.list";
/// `session.resolve_submit`: conservative submission resolution
/// ([`SubmitRequest`](ac_session::resolve::SubmitRequest) →
/// [`SubmitTarget`](ac_session::resolve::SubmitTarget)).
pub const SESSION_RESOLVE_SUBMIT: &str = "session.resolve_submit";
/// `session.prepare`: fetch tasks and (re)generate the session
/// workspace, then mark the session `Prepared` (#23).
pub const SESSION_PREPARE: &str = "session.prepare";
/// `session.status`: session plus derived timing/remaining-time view
/// (#23).
pub const SESSION_STATUS: &str = "session.status";

/// `contest.list`: contests from the official list page (#23).
pub const CONTEST_LIST: &str = "contest.list";
/// `contest.show`: one contest's detail, registration signal, and rules
/// facts (#23).
pub const CONTEST_SHOW: &str = "contest.show";
/// `contest.join`: official registration + session creation + rules +
/// workspace generation (#23).
pub const CONTEST_JOIN: &str = "contest.join";

/// `problem.list`: problems of the resolved session (#24).
pub const PROBLEM_LIST: &str = "problem.list";
/// `problem.get`: one problem statement plus provenance (#24).
pub const PROBLEM_GET: &str = "problem.get";
/// `problem.public_get`: read-only public statement lookup by official
/// contest/task reference; creates no session, workspace, registration,
/// or authentication state (#466).
pub const PROBLEM_PUBLIC_GET: &str = "problem.public_get";
/// `problem.copy`: clipboard payload preparation (#24). The daemon
/// renders the text; the CLI writes it to the local clipboard.
pub const PROBLEM_COPY: &str = "problem.copy";
/// `problem.samples`: persist official samples under
/// `testcases/samples/` (#99).
pub const PROBLEM_SAMPLES: &str = "problem.samples";
/// `problem.system_cases`: download published system testcases from
/// public Dropbox shared links into `testcases/system/` (#100).
pub const PROBLEM_SYSTEM_CASES: &str = "problem.system_cases";
/// `algorithm.test`: local test execution (#25).
pub const ALGORITHM_TEST: &str = "algorithm.test";
/// `algorithm.test.status` (#500): lifecycle phase and report
/// availability for a save-triggered or recorded test run.
pub const ALGORITHM_TEST_STATUS: &str = "algorithm.test.status";
/// `algorithm.test.report` (#500): one page of a test run's
/// serialized report for payloads too large to inline in `status`.
pub const ALGORITHM_TEST_REPORT: &str = "algorithm.test.report";
/// `algorithm.test.cancel` (#500): cancel a running test run.
pub const ALGORITHM_TEST_CANCEL: &str = "algorithm.test.cancel";
/// `algorithm.cases`: generated test cases (#26).
pub const ALGORITHM_CASES: &str = "algorithm.cases";
/// `algorithm.run`: local run without comparison (#25).
pub const ALGORITHM_RUN: &str = "algorithm.run";
/// `algorithm.interactive.build`: compile the solver and return the
/// runnable command for interactive sessions/replay (#503).
pub const ALGORITHM_INTERACTIVE_BUILD: &str = "algorithm.interactive.build";
/// `algorithm.interactive.replay`: replay a recorded interactive case
/// against the current solver (#503).
pub const ALGORITHM_INTERACTIVE_REPLAY: &str = "algorithm.interactive.replay";
/// `algorithm.interactive.list`: list recorded interactive cases for
/// the resolved problem (#503).
pub const ALGORITHM_INTERACTIVE_LIST: &str = "algorithm.interactive.list";

/// Manual `algorithm interactive run` lifecycle report forwarded into
/// the shared event log so observing clients see cross-TTY session
/// state (#504). Best-effort: the initiating TTY stays the source of
/// truth.
pub const INTERACTIVE_SESSION_EVENT: &str = "interactive.session.event";
/// `interactive.sessions`: latest observed state per manual interactive
/// session id — the post-start baseline a TUI opened mid-run restores
/// from (#504). Observation only; the initiating TTY stays the source
/// of truth.
pub const INTERACTIVE_SESSIONS: &str = "interactive.sessions";
/// `algorithm.test.state` (#504): automation-aware view of the
/// problem's test pipeline — the persisted `.ac/automation.json`
/// record's test generation/run/state, source-hash freshness, and the
/// recorded run's live status. Read-only; lets observing clients see
/// watcher-queued and CLI-triggered test runs they did not submit.
pub const ALGORITHM_TEST_STATE: &str = "algorithm.test.state";
/// `events.latest`: highest committed event-log `seq` (0 when empty).
/// Part of the subscribe-after-seq recovery contract (#504).
pub const EVENTS_LATEST: &str = "events.latest";
/// `events.after`: committed events with `seq > after_seq`, oldest
/// first, capped at `limit`. The snapshot half of event subscription:
/// clients resync after a seq gap or reconnect without polling.
pub const EVENTS_AFTER: &str = "events.after";

/// `spec.build`: extract the Problem Spec (`ac-spec/1`) from the
/// official statement and persist it under `analysis/` (#157).
pub const SPEC_BUILD: &str = "spec.build";
/// `spec.get`: read the persisted Problem Spec and its provenance.
pub const SPEC_GET: &str = "spec.get";
/// `max.solve`: maximize a handwritten cost expression over the
/// persisted spec (`ac-max` → `BoundResult`).
pub const MAX_SOLVE: &str = "max.solve";
/// `io.generate`: generate an I/O skeleton (`ac-iogen`) from the
/// persisted spec; preview by default, `--write` persists it.
pub const IO_GENERATE: &str = "io.generate";
/// `io.judge`: judge an edit plan against caller-supplied facts
/// (`ac-iogen` edit-boundary judge; frontend-independent).
pub const IO_JUDGE: &str = "io.judge";
/// `source.analyze`: end-to-end source analysis — snapshot → Charon →
/// Program IR → `ac-binding` + `ac-resource` → evidence-bearing report
/// (#201, RA2-4). Asynchronous since the job-isolation increment: the
/// request returns a run target immediately and the report is read
/// back through [`SOURCE_ANALYZE_STATUS`].
pub const SOURCE_ANALYZE: &str = "source.analyze";
/// `source.analyze.status`: lifecycle phase, elapsed time, terminal
/// error, and the finished [`SourceAnalyzeReport`] payload when it is
/// small enough to inline safely (#201, #265).
pub const SOURCE_ANALYZE_STATUS: &str = "source.analyze.status";
/// `source.analyze.report`: paged read of a finished run's serialized
/// `SourceAnalyzeReport` for reports too large for one IPC frame
/// (#265). `offset`/`next_offset` are byte offsets into the canonical
/// JSON document; `data` is a UTF-8-safe chunk.
pub const SOURCE_ANALYZE_REPORT: &str = "source.analyze.report";
/// `source.analyze.cancel`: request cancellation of a running
/// analysis; the extractor's `CancelToken` unwinds the Charon compile
/// and the run settles `cancelled` (#201).
pub const SOURCE_ANALYZE_CANCEL: &str = "source.analyze.cancel";
/// `source.analyze.state`: automation-aware view of the problem's
/// analysis pipeline — the persisted `.ac/automation.json` record,
/// source-hash freshness, spec readiness, and the recorded run's live
/// status. Lets clients observe daemon-queued (auto-prepare) runs they
/// did not submit themselves (#466/P10, VR06).
pub const SOURCE_ANALYZE_STATE: &str = "source.analyze.state";

/// Output comparison rule on the wire; doubles as the clap value set
/// for `ac algorithm test --comparator`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum ComparatorName {
    /// Byte-exact after trailing-whitespace normalization.
    #[default]
    Exact,
    /// Whitespace-insensitive token comparison.
    Token,
    /// Token-wise numeric comparison within `epsilon`.
    Float,
}
/// `heuristic.eval`: start (or resume) an asynchronous evaluation run
/// — the daemon orchestrates it and the request returns a run target
/// immediately (#30 runner, #32 holdout wiring, #77 async surface).
pub const HEURISTIC_EVAL: &str = "heuristic.eval";
/// `heuristic.eval.status`: progress of an experiment's evaluation run
/// (#77).
pub const HEURISTIC_EVAL_STATUS: &str = "heuristic.eval.status";
/// `heuristic.eval.cancel`: cancel an experiment's evaluation run,
/// preserving partial results (#77).
pub const HEURISTIC_EVAL_CANCEL: &str = "heuristic.eval.cancel";
/// `heuristic.experiments`: experiment list (#31 records, #32 surface).
pub const HEURISTIC_EXPERIMENTS: &str = "heuristic.experiments";
/// `heuristic.compare`: same-seed candidate-vs-baseline comparison
/// with explicit condition diffs (#32).
pub const HEURISTIC_COMPARE: &str = "heuristic.compare";
/// `heuristic.promote`: pin a manifest candidate as the experiment's
/// selection; re-promoting an earlier candidate switches back (#32).
pub const HEURISTIC_PROMOTE: &str = "heuristic.promote";
/// `heuristic.selection`: read the current promoted selection (#32).
pub const HEURISTIC_SELECTION: &str = "heuristic.selection";
/// `heuristic.submit`: submit the promoted (or named) candidate's
/// pinned source through the #21 pipeline, linked to the experiment
/// (#32).
pub const HEURISTIC_SUBMIT: &str = "heuristic.submit";
/// `heuristic.submissions`: submission records linked to an
/// experiment, for official-result association (#32).
pub const HEURISTIC_SUBMISSIONS: &str = "heuristic.submissions";
/// `heuristic.toolsets.prepare`: acquire/build/persist an official
/// evaluation toolset for one contest problem (#33).
pub const HEURISTIC_TOOLSETS_PREPARE: &str = "heuristic.toolsets.prepare";
/// `heuristic.toolsets.list`: persisted toolset records (#33).
pub const HEURISTIC_TOOLSETS_LIST: &str = "heuristic.toolsets.list";
/// `heuristic.seeds.define`: resolve and persist a seed set (#33).
pub const HEURISTIC_SEEDS_DEFINE: &str = "heuristic.seeds.define";
/// `heuristic.seeds.list`: persisted seed sets of a toolset (#33).
pub const HEURISTIC_SEEDS_LIST: &str = "heuristic.seeds.list";
/// `heuristic.experiments.define`: define an experiment with its
/// reproducibility manifest (#31 model, #33 surface).
pub const HEURISTIC_EXPERIMENTS_DEFINE: &str = "heuristic.experiments.define";
/// `heuristic.manifest`: recall an experiment's reproducibility
/// manifest (#33).
pub const HEURISTIC_MANIFEST: &str = "heuristic.manifest";
/// `heuristic.verify`: re-check an experiment's manifest pins
/// against the filesystem (#33).
pub const HEURISTIC_VERIFY: &str = "heuristic.verify";
/// `submit.preview`: fixed-byte preview (#27).
pub const SUBMIT_PREVIEW: &str = "submit.preview";
/// `submit.send`: submission send (#27).
pub const SUBMIT_SEND: &str = "submit.send";
/// `submit.status`: submission status (#27).
pub const SUBMIT_STATUS: &str = "submit.status";
/// `submit.list`: submission list (#27).
pub const SUBMIT_LIST: &str = "submit.list";
/// Read-only conditional-submission policy evaluation (#501): returns
/// the §7 gate decision (eligible / needs-override / blocked) with
/// reasons. Never sends.
pub const SUBMIT_EVALUATE: &str = "submit.evaluate";
/// `results.list`: result list (#34).
pub const RESULTS_LIST: &str = "results.list";
/// `results.show`: one result record (#34).
pub const RESULTS_SHOW: &str = "results.show";

/// `auth.import`: verify-then-store an imported `REVEL_SESSION` value
/// (#73). The cookie travels over the same-user IPC channel only —
/// never argv, logs, or results.
pub const AUTH_IMPORT: &str = "auth.import";
/// `auth.status`: stored flag, last-known state, live `/settings`
/// liveness, `_TS` expiry hint, account handle (#73).
pub const AUTH_STATUS: &str = "auth.status";
/// `auth.logout`: clear the in-memory jar and stored credential (#73).
pub const AUTH_LOGOUT: &str = "auth.logout";

/// Params of [`AUTH_IMPORT`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuthImportParams {
    /// Raw `REVEL_SESSION` value; accepts the bare value or a
    /// `REVEL_SESSION=<value>` / `Cookie:`-prefixed paste.
    pub cookie: String,
}

/// Work-unit submit selector (#535): the `work_unit.*` resolved
/// target plus an optional explicit source override. The unit's own
/// binding supplies the official attachment and default source —
/// sessionless official units are submittable, while local-only
/// units are rejected before any network access.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnitSubmitTarget {
    /// Resolved work-unit target (`work_unit.resolve`/`work_unit.list`).
    pub target: Box<ac_session::resolve::ResolvedUnitTarget>,
    /// Explicit source file override; the binding's recorded source
    /// path is used when absent.
    #[serde(default)]
    pub source: Option<PathBuf>,
}

/// Which document [`SubmitParams::target`] carries: a session-resolved
/// target, or a work-unit target that resolves its own official
/// attachment (#535). Untagged with the unit variant declared first:
/// [`UnitSubmitTarget`] always carries `target`, a field
/// [`ac_session::resolve::SubmitTarget`] never has.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SubmitTargetSelector {
    /// Work-unit submission target.
    Unit(UnitSubmitTarget),
    /// Session-resolved submit target (`session.resolve_submit`).
    Session(ac_session::resolve::SubmitTarget),
}

/// Params of [`SUBMIT_PREVIEW`] and [`SUBMIT_SEND`].
///
/// `target` is the conservatively resolved submit target produced by
/// `session.resolve_submit` or `work_unit.*` resolution; `language` is
/// the caller's language pattern resolved against the live submit
/// form; `problem` overrides the task screen name derived from the
/// workspace layout.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubmitParams {
    /// Resolved submission target (session or work unit).
    pub target: SubmitTargetSelector,
    /// Language name/pattern (e.g. `rust`, `C++20`).
    pub language: String,
    /// Explicit task screen name; derived from `.ac/workspace.json`
    /// when absent.
    #[serde(default)]
    pub problem: Option<String>,
    /// Payload fingerprint returned by `submit.preview`. `submit.send`
    /// refuses to create an intent when the current source no longer
    /// matches the confirmed bytes.
    #[serde(default)]
    pub expected_sha256: Option<String>,
    /// Payload byte length returned by `submit.preview`; checked with
    /// [`Self::expected_sha256`].
    #[serde(default)]
    pub expected_byte_length: Option<u64>,
    /// `submit.evaluate` only: which intent the policy gate evaluates —
    /// `explicit` (default; one-shot form (b)) or `armed` (the
    /// continuous auto-submit arm). Ignored by preview/send.
    #[serde(default)]
    pub intent: Option<String>,
    /// `submit.send` only: the caller already showed the unmet
    /// conditions and obtained the single exception confirmation
    /// (§7.1 form (c)). Without it, `submit.send` refuses when the
    /// required-test/resource condition is unmet.
    #[serde(default)]
    pub confirm_override: bool,
}

/// Params of [`SUBMIT_STATUS`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubmitIdParams {
    /// Submission record id.
    pub id: String,
}

/// Params of [`SUBMIT_LIST`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubmitListParams {
    /// Resolved session target (`session.resolve`); absent when
    /// `unit_id` selects a work unit's submission history (#535).
    #[serde(default)]
    pub target: Option<ac_session::resolve::ResolvedTarget>,
    /// Work-unit binding id; selects submissions by
    /// `submissions.unit_id` instead of a session.
    #[serde(default)]
    pub unit_id: Option<String>,
}

/// Params of [`HEURISTIC_EVAL`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeuristicEvalParams {
    /// Experiment id to evaluate.
    pub experiment: String,
    /// Evaluate only holdout seed sets — `SeedKind::Eval` sets the
    /// experiment did not select on — via the derived
    /// `{experiment}-holdout` experiment.
    #[serde(default)]
    pub holdout: bool,
    /// Restrict evaluation to these candidates; all manifest
    /// candidates when empty.
    #[serde(default)]
    pub candidates: Vec<String>,
}

/// Params of [`HEURISTIC_EXPERIMENTS`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeuristicExperimentsParams {
    /// Restrict the list to one session; all experiments when absent.
    #[serde(default)]
    pub session: Option<String>,
}

/// Params of [`HEURISTIC_COMPARE`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeuristicCompareParams {
    /// Experiment whose candidates are compared.
    pub experiment: String,
    /// Baseline candidate inside `experiment`; defaults to the
    /// promoted candidate, else the first manifest candidate.
    #[serde(default)]
    pub baseline: Option<String>,
    /// Compare against a candidate of another experiment instead;
    /// condition differences are reported explicitly.
    #[serde(default)]
    pub baseline_experiment: Option<String>,
}

/// Params of [`HEURISTIC_PROMOTE`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeuristicPromoteParams {
    /// Experiment to select within.
    pub experiment: String,
    /// Manifest candidate to pin as the selection.
    pub candidate: String,
}

/// Params of [`HEURISTIC_SELECTION`] and [`HEURISTIC_SUBMISSIONS`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeuristicExperimentParams {
    /// Experiment id.
    pub experiment: String,
}

/// Params of [`HEURISTIC_SUBMIT`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeuristicSubmitParams {
    /// Resolved session target; supplies contest/account/division.
    pub target: ac_session::resolve::ResolvedTarget,
    /// Experiment the submitted candidate belongs to.
    pub experiment: String,
    /// Candidate to submit; defaults to the promoted selection.
    #[serde(default)]
    pub candidate: Option<String>,
    /// Language name/pattern resolved on the live submit form.
    pub language: String,
    /// Task screen name; defaults to the experiment's problem.
    #[serde(default)]
    pub problem: Option<String>,
    /// Division override; defaults to the session rules' division.
    #[serde(default)]
    pub division: Option<ac_session::rules::Division>,
}

/// Params of [`HEURISTIC_TOOLSETS_PREPARE`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeuristicToolsetPrepareParams {
    /// Contest slug the tools belong to (e.g. `ahc001`).
    pub contest: String,
    /// Problem label within the contest (`a`, `b`, …).
    pub problem: String,
    /// Whether a higher or lower score wins (read from the statement).
    pub score_direction: ac_heuristic::toolset::ScoreDirection,
    /// Absolute vs reference-relative score expression.
    pub score_kind: ac_heuristic::toolset::ScoreKind,
    /// Explicit protocol override; detected from the archive when
    /// absent (a `tester` binary implies interactive).
    #[serde(default)]
    pub protocol: Option<ac_heuristic::toolset::ToolProtocol>,
    /// Per-solver wall-clock limit, milliseconds.
    #[serde(default)]
    pub time_limit_ms: Option<u64>,
    /// Per-solver memory limit, MiB.
    #[serde(default)]
    pub memory_limit_mb: Option<u64>,
    /// Version tag for the shipped `seeds.txt`; defaults to the file's
    /// content hash when the archive ships one.
    #[serde(default)]
    pub seeds_version: Option<String>,
    /// Explicit archive URL; skips task-page discovery. `file://` URLs
    /// read a local archive (fixture/offline preparation).
    #[serde(default)]
    pub archive_url: Option<String>,
    /// Expected lowercase hex SHA-256 of the archive.
    #[serde(default)]
    pub expected_sha256: Option<String>,
    /// Rebuild even when release binaries already exist.
    #[serde(default)]
    pub rebuild: bool,
    /// Official web visualizer URL recorded as the H-06 fallback.
    #[serde(default)]
    pub web_visualizer: Option<String>,
}

/// Params of [`HEURISTIC_TOOLSETS_LIST`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeuristicToolsetsParams {
    /// Restrict the list to one contest; all toolsets when absent.
    #[serde(default)]
    pub contest: Option<String>,
}

/// Train/eval kind on the wire; mirrors
/// [`ac_heuristic::seed_set::SeedKind`]'s persisted strings.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum SeedKindName {
    /// Seeds reserved for training/tuning runs.
    Train,
    /// Seeds reserved for evaluation/measurement runs.
    Eval,
}

impl From<SeedKindName> for ac_heuristic::seed_set::SeedKind {
    fn from(kind: SeedKindName) -> Self {
        match kind {
            SeedKindName::Train => Self::Train,
            SeedKindName::Eval => Self::Eval,
        }
    }
}

/// How a seed set is specified before resolution; mirrors
/// [`ac_heuristic::seed_set::SeedSpec`].
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SeedSpecParams {
    /// Inclusive `start..=end` stepped by `step`.
    Range {
        /// First seed value.
        start: u64,
        /// Last seed value (inclusive).
        end: u64,
        /// Increment between consecutive seeds.
        step: u64,
    },
    /// Explicit seed values.
    Values {
        /// Seed values in order.
        values: Vec<u64>,
    },
    /// A `seeds.txt` file parsed line by line.
    File {
        /// Path to the seeds file.
        path: PathBuf,
    },
}

impl From<SeedSpecParams> for ac_heuristic::seed_set::SeedSpec {
    fn from(spec: SeedSpecParams) -> Self {
        match spec {
            SeedSpecParams::Range { start, end, step } => Self::Range { start, end, step },
            SeedSpecParams::Values { values } => Self::Values(values),
            SeedSpecParams::File { path } => Self::File(path),
        }
    }
}

/// Params of [`HEURISTIC_SEEDS_DEFINE`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeuristicSeedDefineParams {
    /// Toolset the seeds belong to.
    pub toolset: String,
    /// Train/eval usage kind.
    pub kind: SeedKindName,
    /// Seed collection to resolve and persist.
    pub spec: SeedSpecParams,
}

/// Params of [`HEURISTIC_SEEDS_LIST`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeuristicSeedsParams {
    /// Toolset whose seed sets are listed.
    pub toolset: String,
    /// Restrict to one kind; both kinds when absent.
    #[serde(default)]
    pub kind: Option<SeedKindName>,
}

/// One candidate input to [`HEURISTIC_EXPERIMENTS_DEFINE`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeuristicCandidateSpec {
    /// Candidate identifier.
    pub id: String,
    /// Path to the candidate source file (workspace file; absolute
    /// paths recommended — the daemon resolves relative paths against
    /// its own cwd).
    pub source: PathBuf,
    /// Solver executable the evaluation runs; when absent the pinned
    /// source path itself is executed (script solvers). Mutually
    /// exclusive with `build`: a caller-supplied binary's provenance is
    /// opaque (`mode`/`toolchain` record "external").
    #[serde(default)]
    pub solver: Option<PathBuf>,
    /// Compile the pinned source into a solver binary during `define`
    /// (issue #76); the resulting `SolverBuild`/`BuildId` is pinned in
    /// the manifest and every trial records which build ran. Requires
    /// the daemon's job manager; mutually exclusive with `solver`.
    #[serde(default)]
    pub build: Option<ac_heuristic::experiment::solver_build::SolverBuildSpec>,
    /// Named tunable parameters recorded on the candidate pin.
    #[serde(default)]
    pub parameters: std::collections::BTreeMap<String, String>,
    /// Git commit the snapshot relates to, when known.
    #[serde(default)]
    pub git_commit: Option<String>,
    /// Source snapshot mode; defaults to `reference`.
    #[serde(default)]
    pub snapshot: Option<ac_heuristic::experiment::snapshot::SnapshotMode>,
}

/// Params of [`HEURISTIC_EXPERIMENTS_DEFINE`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeuristicExperimentDefineParams {
    /// Experiment identifier (also the eval resume key).
    pub id: String,
    /// Owning session, persisted on the record.
    #[serde(default)]
    pub session: Option<String>,
    /// Problem under evaluation; defaults to the toolset's problem.
    #[serde(default)]
    pub problem: Option<String>,
    /// Evaluation toolset (must be persisted and `ready`).
    pub toolset: String,
    /// Seed sets to evaluate, in order.
    pub seed_sets: Vec<String>,
    /// Candidates evaluated on every seed.
    pub candidates: Vec<HeuristicCandidateSpec>,
}

/// Params of [`HEURISTIC_MANIFEST`] and [`HEURISTIC_VERIFY`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HeuristicManifestParams {
    /// Experiment id.
    pub experiment: String,
}

/// Methods declared in the CLI surface whose daemon backends are not
/// implemented yet. Each answers [`ac_ipc::ErrorKind::Unimplemented`]
/// with the owning issue in the message.
pub const STUB_METHODS: &[(&str, &str)] = &[(RESULTS_LIST, "#34"), (RESULTS_SHOW, "#34")];

/// Params of [`SESSION_CREATE`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateSessionParams {
    /// Explicit session id; generated daemon-side when absent.
    #[serde(default)]
    pub id: Option<SessionId>,
    /// Competition domain (`algorithm` or `heuristic`).
    pub kind: CompetitionKind,
    /// Workspace root; must be an existing directory.
    pub workspace_root: PathBuf,
    /// `AtCoder` contest slug to bind, when any.
    #[serde(default)]
    pub contest: Option<String>,
    /// Participation mode; defaults to `contest` when `contest` is set,
    /// else `practice`.
    #[serde(default)]
    pub participation: Option<Participation>,
    /// `AtCoder` account handle, when known.
    #[serde(default)]
    pub account: Option<String>,
}

/// Params of [`SESSION_GET`], [`SESSION_DELETE`], and
/// [`SESSION_TRANSITION`] (with `transition`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionIdParams {
    /// Session identifier.
    pub id: SessionId,
}

/// Params of [`SESSION_PREPARE`].
///
/// `problems` limits incremental preparation to the named task screen
/// names or short labels. Existing workspace entries are retained, so a
/// problem-scoped prepare adds work instead of narrowing the workspace.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionPrepareParams {
    /// Session identifier.
    pub id: SessionId,
    /// Problem selectors to prepare; absent means the full task list.
    #[serde(default)]
    pub problems: Option<Vec<String>>,
}

/// Params of [`SESSION_TRANSITION`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransitionParams {
    /// Session identifier.
    pub id: SessionId,
    /// Lifecycle move to apply.
    pub transition: SessionTransitionName,
}

/// Wire name of a [`SessionTransition`]. Kept as a string enum so the
/// JSON params stay stable if the domain enum grows variants. Doubles
/// as the clap value set for `ac session transition`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum SessionTransitionName {
    /// Enter/join the contest (`Created → Registered`).
    Register,
    /// Mark preparation done.
    Prepare,
    /// Begin contest work.
    Start,
    /// Suspend without ending.
    Pause,
    /// Resume after a pause.
    Resume,
    /// End normally.
    Finish,
    /// Cancel before completion.
    Abandon,
}

impl From<SessionTransitionName> for SessionTransition {
    fn from(name: SessionTransitionName) -> Self {
        match name {
            SessionTransitionName::Register => Self::Register,
            SessionTransitionName::Prepare => Self::Prepare,
            SessionTransitionName::Start => Self::Start,
            SessionTransitionName::Pause => Self::Pause,
            SessionTransitionName::Resume => Self::Resume,
            SessionTransitionName::Finish => Self::Finish,
            SessionTransitionName::Abandon => Self::Abandon,
        }
    }
}

/// Params of [`CONTEST_SHOW`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContestSlugParams {
    /// Contest slug (e.g. `abc351`).
    pub slug: String,
}

/// Params of [`CONTEST_JOIN`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContestJoinParams {
    /// Contest slug to join.
    pub slug: String,
    /// Explicit session id; generated daemon-side when absent.
    #[serde(default)]
    pub id: Option<SessionId>,
    /// Competition domain; derived from the slug when absent.
    #[serde(default)]
    pub kind: Option<CompetitionKind>,
    /// Participation mode; defaults to `contest` (official entry).
    /// `virtual`/`practice` skip the official registration POST.
    #[serde(default)]
    pub participation: Option<Participation>,
    /// Division for divided contests (`with_ai`/`human_only`).
    #[serde(default)]
    pub division: Option<ac_session::rules::Division>,
    /// Existing directory to adopt as the workspace (e.g. a
    /// cargo-compete tree). Generated under the data dir when absent.
    #[serde(default)]
    pub workspace: Option<PathBuf>,
    /// `AtCoder` account handle.
    #[serde(default)]
    pub account: Option<String>,
}

/// One contest list entry on the wire; `period` is unix seconds when
/// the printed start/duration both parse.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContestListEntry {
    /// Contest slug.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Start time as printed.
    pub starts_at: Option<String>,
    /// Duration as printed.
    pub duration: Option<String>,
    /// Rated range as printed.
    pub rated_range: Option<String>,
    /// Parsed official window (unix seconds), when derivable.
    pub period: Option<ContestPeriodWire>,
}

/// Unix-second contest window on the wire.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ContestPeriodWire {
    /// Contest start.
    pub starts_at: i64,
    /// Contest end.
    pub ends_at: i64,
}

/// Problem-scoped operation target (#504): either a session-resolved
/// target or a sessionless work unit. Untagged on the wire — the unit
/// variant is declared first because it always carries `binding` +
/// `unit_root`, fields a session [`ResolvedTarget`](ac_session::resolve::ResolvedTarget)
/// never has, so the two shapes can never be confused.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OperationTarget {
    /// Work-unit target from `work_unit.resolve`/`work_unit.list`;
    /// `session` inside is only an association and stays `null` for
    /// fully local units — never a fabricated id. Boxed: the resolved
    /// document is much larger than the session variant.
    Unit(Box<ac_session::resolve::ResolvedUnitTarget>),
    /// Session target from `session.resolve`.
    Session(ac_session::resolve::ResolvedTarget),
}

impl From<ac_session::resolve::ResolvedTarget> for OperationTarget {
    fn from(target: ac_session::resolve::ResolvedTarget) -> Self {
        Self::Session(target)
    }
}

impl From<ac_session::resolve::ResolvedUnitTarget> for OperationTarget {
    fn from(target: ac_session::resolve::ResolvedUnitTarget) -> Self {
        Self::Unit(Box::new(target))
    }
}

/// Params of [`WORK_UNIT_LIST`]: optionally hint a working directory
/// used to discover the project root; the daemon's own project root is
/// used when omitted (#504).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WorkUnitListParams {
    /// Client working directory inside the project.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
}

/// `work_unit.list` result: every persisted work-unit binding under
/// the project root with its best session association (#504).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkUnitList {
    /// Located units sorted by unit root.
    pub units: Vec<ac_session::resolve::ResolvedUnitTarget>,
}

/// Params of [`PROBLEM_LIST`]: the resolved target only.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProblemListParams {
    /// Resolved operation target (`session.resolve` or
    /// `work_unit.resolve`).
    pub target: OperationTarget,
}

/// What [`PROBLEM_COPY`] places in the returned text payload.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum CopyKind {
    /// Full localized statement (sections + samples).
    #[default]
    Statement,
    /// Sample input/output pairs only.
    Samples,
    /// Canonical problem URL — no statement fetch required.
    Link,
}

/// Params of [`PROBLEM_COPY`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProblemCopyParams {
    /// Resolved operation target from `session.resolve`.
    pub target: ac_session::resolve::ResolvedTarget,
    /// Problem identifier within the session's contest.
    pub problem: String,
    /// Payload kind.
    #[serde(default)]
    pub kind: CopyKind,
    /// Preferred statement language for `statement`/`samples`.
    #[serde(default)]
    pub lang: Option<String>,
}

/// Params of [`PROBLEM_GET`]: the resolved target plus the problem
/// identifier (task screen name such as `abc351_a`, or a workspace
/// directory label such as `a`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProblemParams {
    /// Resolved operation target (`session.resolve` or
    /// `work_unit.resolve`; #504).
    pub target: OperationTarget,
    /// Problem identifier within the session's contest.
    pub problem: String,
    /// Preferred statement language (`ja`, `en`, …); the daemon returns
    /// all languages regardless — this is a display hint carried for
    /// forward compatibility.
    #[serde(default)]
    pub lang: Option<String>,
}

/// Params of [`PROBLEM_PUBLIC_GET`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProblemPublicParams {
    /// Official contest slug (`abc486`).
    pub contest: String,
    /// Official task screen name (`abc486_c`) or short label (`c`).
    pub problem: String,
    /// Preferred statement language display hint.
    #[serde(default)]
    pub lang: Option<String>,
}

/// Params of [`PROBLEM_SAMPLES`]: persist one problem's official
/// samples, or every problem's when `all` is set (#99).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProblemSamplesParams {
    /// Resolved operation target from `session.resolve`.
    pub target: ac_session::resolve::ResolvedTarget,
    /// Problem identifier (task screen name or workspace dir label);
    /// required unless `all` is set.
    #[serde(default)]
    pub problem: Option<String>,
    /// Persist samples for every problem in the session.
    #[serde(default)]
    pub all: bool,
    /// Bypass the statement cache TTL and re-fetch from atcoder.jp.
    #[serde(default)]
    pub refresh: bool,
    /// Preferred statement language for sample extraction; the daemon
    /// falls back `ja` → `en` → first when absent.
    #[serde(default)]
    pub lang: Option<String>,
}

/// Params of [`PROBLEM_SYSTEM_CASES`]: download one problem's system
/// testcases, or every problem's when `all` is set (#100).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProblemSystemCasesParams {
    /// Resolved operation target from `session.resolve`.
    pub target: ac_session::resolve::ResolvedTarget,
    /// Problem identifier (task screen name or workspace dir label);
    /// required unless `all` is set.
    #[serde(default)]
    pub problem: Option<String>,
    /// Download system testcases for every problem in the session.
    #[serde(default)]
    pub all: bool,
    /// Explicit Dropbox shared link; skips statement/index discovery.
    #[serde(default)]
    pub link: Option<String>,
    /// Path inside the shared folder (or a file id); only meaningful
    /// with `link`.
    #[serde(default)]
    pub path: Option<String>,
    /// Bypass the statement cache TTL when scanning for links.
    #[serde(default)]
    pub refresh: bool,
}

/// `session.list` result.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionList {
    /// All registered sessions, in id order.
    pub sessions: Vec<ContestSession>,
}

/// Params of [`ALGORITHM_TEST`]: compile once, then run the selected
/// cases with output comparison.
// Independent run-shaping switches mirror the CLI flags; grouping
// them into enums would fork the wire schema for no gain.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AlgorithmTestParams {
    /// Resolved operation target (`session.resolve` or
    /// `work_unit.resolve`; #504).
    pub target: OperationTarget,
    /// Problem selector: directory name or task screen name.
    #[serde(default)]
    pub problem: Option<String>,
    /// Case-name filter; empty runs all discovered cases.
    #[serde(default)]
    pub cases: Vec<String>,
    /// Fetch sample cases from the problem statement.
    #[serde(default = "default_true")]
    pub samples: bool,
    /// Ad-hoc stdin text appended as the `stdin` case.
    #[serde(default)]
    pub stdin: Option<String>,
    /// Ad-hoc stdin file appended as the `stdin` case.
    #[serde(default)]
    pub stdin_file: Option<PathBuf>,
    /// Output comparison rule.
    #[serde(default)]
    pub comparator: Option<ComparatorName>,
    /// Absolute epsilon for [`ComparatorName::Float`].
    #[serde(default)]
    pub epsilon: Option<f64>,
    /// Optimized (release) build instead of debug.
    #[serde(default)]
    pub release: bool,
    /// Judge-profile language key for judge-compatible execution.
    #[serde(default)]
    pub language: Option<String>,
    /// Explicit `judge-profile/v1` JSON path.
    #[serde(default)]
    pub profile: Option<PathBuf>,
    /// Per-case timeout override in milliseconds.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Per-problem memory override in bytes.
    #[serde(default)]
    pub memory_limit_bytes: Option<u64>,
    /// Whether this test was queued automatically after a source save.
    /// Automatic runs take the same pipeline as explicit tests but
    /// schedule under [`JobClass::Bulk`](ac_services::jobs::JobClass)
    /// so foreground work preempts them (#500).
    #[serde(default)]
    pub automatic: bool,
    /// Client-generated request id (#529): binds progress polling and
    /// cancellation to exactly this invocation's run instead of a
    /// generation-matched one. `None` for non-tracked callers.
    #[serde(default)]
    pub request_id: Option<String>,
    /// `true` forbids network access: the statement fetch that
    /// supplies live samples and problem-derived limits is skipped and
    /// only persisted cases run (problem-first §5 `--offline`).
    #[serde(default)]
    pub offline: bool,
}

/// Params of [`ALGORITHM_CASES`]: generate deterministic test cases
/// from the problem statement's input format and constraints (#26).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AlgorithmCasesParams {
    /// Resolved operation target.
    pub target: ac_session::resolve::ResolvedTarget,
    /// Problem selector: directory name or task screen name.
    #[serde(default)]
    pub problem: Option<String>,
    /// Preferred statement language for section extraction.
    #[serde(default)]
    pub lang: Option<String>,
    /// Write generated inputs under `testcases/generated/`.
    #[serde(default = "default_true")]
    pub materialize: bool,
    /// PRNG seed base override (ac-test default is used otherwise).
    #[serde(default)]
    pub seed: Option<u32>,
    /// Import a cargo-compete testcase YAML instead of generating
    /// (#26); cases materialize as `<name>.in`/`.out` under
    /// `testcases/`.
    #[serde(default)]
    pub import_yaml: Option<PathBuf>,
    /// Bulk testcase-YAML import directory (#101). Scanned for every
    /// target problem: `<dir>/<problem>.{yml,yaml}` relative to the
    /// workspace root (cargo-compete layout) and `*.{yml,yaml}` inside
    /// `<problem>/<dir>/` (per-problem layout).
    #[serde(default)]
    pub import_dir: Option<PathBuf>,
    /// Apply `import_dir` to every problem directory in the workspace;
    /// ignored without `import_dir`.
    #[serde(default)]
    pub all: bool,
    /// Gate generation on the persisted Problem Spec (`ac analyze spec
    /// build`): refuse when the spec is missing, partial, or contains
    /// uninterpreted constraints (#157 partial spec→GenSpec projection).
    #[serde(default)]
    pub from_spec: bool,
}

/// Params of [`ALGORITHM_RUN`]: a single execution without comparison.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AlgorithmRunParams {
    /// Resolved operation target (`session.resolve` or
    /// `work_unit.resolve`; #504).
    pub target: OperationTarget,
    /// Problem selector: directory name or task screen name.
    #[serde(default)]
    pub problem: Option<String>,
    /// Run this case's input without comparison.
    #[serde(default)]
    pub case: Option<String>,
    /// Ad-hoc stdin text.
    #[serde(default)]
    pub stdin: Option<String>,
    /// Ad-hoc stdin file.
    #[serde(default)]
    pub stdin_file: Option<PathBuf>,
    /// Fetch sample cases (only relevant with `case`).
    #[serde(default = "default_true")]
    pub samples: bool,
    /// Output comparison rule (ignored; runs never compare).
    #[serde(default)]
    pub comparator: Option<ComparatorName>,
    /// Optimized (release) build instead of debug.
    #[serde(default)]
    pub release: bool,
    /// Judge-profile language key for judge-compatible execution.
    #[serde(default)]
    pub language: Option<String>,
    /// Explicit `judge-profile/v1` JSON path.
    #[serde(default)]
    pub profile: Option<PathBuf>,
    /// Per-case timeout override in milliseconds.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Per-problem memory override in bytes.
    #[serde(default)]
    pub memory_limit_bytes: Option<u64>,
}

/// Params of [`ALGORITHM_TEST_STATUS`] and [`ALGORITHM_TEST_CANCEL`]:
/// the run id returned by `algorithm.test.status` listings, the save
/// watcher, or a deduplicated `algorithm.test`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AlgorithmTestRunParams {
    /// Test run id (`test-…`).
    pub run: String,
}

/// Params of [`ALGORITHM_TEST_REPORT`]: one page of the run's
/// serialized report. Same paging contract as
/// [`SOURCE_ANALYZE_REPORT`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AlgorithmTestReportParams {
    /// Test run id (`test-…`).
    pub run: String,
    /// Byte offset of the requested page; must be a UTF-8 boundary.
    #[serde(default)]
    pub offset: u64,
    /// Requested page size in bytes; clamped daemon-side.
    #[serde(default)]
    pub max_bytes: Option<u64>,
}

/// Solver-selection fields shared by the `algorithm.interactive.*`
/// methods (#503).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AlgorithmInteractiveParams {
    /// Resolved operation target.
    pub target: ac_session::resolve::ResolvedTarget,
    /// Problem selector: directory name or task screen name.
    #[serde(default)]
    pub problem: Option<String>,
    /// Optimized (release) build instead of debug.
    #[serde(default)]
    pub release: bool,
    /// Judge-profile language key for judge-compatible execution.
    #[serde(default)]
    pub language: Option<String>,
    /// Explicit `judge-profile/v1` JSON path.
    #[serde(default)]
    pub profile: Option<PathBuf>,
    /// Reported limit override in milliseconds (build context only).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Per-problem memory override in bytes.
    #[serde(default)]
    pub memory_limit_bytes: Option<u64>,
}

/// Params of [`ALGORITHM_INTERACTIVE_REPLAY`]: rebuild the solver, then
/// replay one recorded interactive case (#503).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AlgorithmInteractiveReplayParams {
    /// Solver selection (target, problem, build flags).
    #[serde(flatten)]
    pub solver: AlgorithmInteractiveParams,
    /// Interactive case name under `testcases/interactive/`.
    pub case: String,
    /// Per solver-turn wait cap in milliseconds (default: 60s).
    #[serde(default)]
    pub turn_timeout_ms: Option<u64>,
    /// Whole-replay wall-clock cap in milliseconds (default: 10min).
    #[serde(default)]
    pub overall_timeout_ms: Option<u64>,
}

/// Params of [`ALGORITHM_INTERACTIVE_LIST`]: list interactive cases.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AlgorithmInteractiveListParams {
    /// Resolved operation target.
    pub target: ac_session::resolve::ResolvedTarget,
    /// Problem selector: directory name or task screen name.
    #[serde(default)]
    pub problem: Option<String>,
}

/// Params of [`INTERACTIVE_SESSION_EVENT`]: one lifecycle report for a
/// manual `algorithm interactive run` session (#504).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InteractiveSessionEventParams {
    /// Resolved operation target (carries the session id).
    pub target: ac_session::resolve::ResolvedTarget,
    /// Client-generated session id — one per `interactive run`.
    pub session_id: String,
    /// Problem directory label from the solver build report.
    #[serde(default)]
    pub problem: Option<String>,
    /// Official task screen name, when the builder resolved it.
    #[serde(default)]
    pub task: Option<String>,
    /// Lifecycle phase: `started`, `turn`, `finished` or `failed`.
    /// `turn` events stream the growing transcript during the run.
    pub phase: String,
    /// Terminal verdict JSON once `finished` lands.
    #[serde(default)]
    pub verdict: Option<serde_json::Value>,
    /// Solver turns recorded by the session.
    #[serde(default)]
    pub turns: Option<u64>,
    /// Bounded direction-tagged transcript tail
    /// (`solver → you: …` / `you → solver: …`).
    #[serde(default)]
    pub tail: Vec<String>,
    /// Free-form end detail (end reason, record path, error text).
    #[serde(default)]
    pub detail: Option<String>,
}

/// Params of [`ALGORITHM_TEST_STATE`]: resolve the problem and report
/// its test-pipeline state without submitting a run (#504).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AlgorithmTestStateParams {
    /// Resolved operation target (`session.resolve` or
    /// `work_unit.resolve`; #504).
    pub target: OperationTarget,
    /// Problem selector: directory name or task screen name.
    #[serde(default)]
    pub problem: Option<String>,
    /// Request id echoed from [`AlgorithmTestParams::request_id`]
    /// (#529); when set, `run` reports that invocation's own run.
    #[serde(default)]
    pub request_id: Option<String>,
}

/// Params of [`EVENTS_AFTER`]: one page of the committed event log
/// after `after_seq` (#504).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventsAfterParams {
    /// Return only events with `seq > after_seq`.
    #[serde(default)]
    pub after_seq: u64,
    /// Maximum events to return; the daemon clamps to its bound.
    #[serde(default)]
    pub limit: Option<u64>,
}

fn default_true() -> bool {
    true
}

/// Params of [`SPEC_BUILD`]: extract and persist the Problem Spec.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpecBuildParams {
    /// Resolved operation target (`session.resolve` or
    /// `work_unit.resolve`; #504 — unit targets require an official
    /// problem attachment since the statement is fetched by ref).
    pub target: OperationTarget,
    /// Problem selector: directory name or task screen name.
    #[serde(default)]
    pub problem: Option<String>,
    /// Preferred statement language (`ja`, `en`, …); the extractor
    /// falls back `ja` → `en` → first.
    #[serde(default)]
    pub lang: Option<String>,
    /// Bypass the statement cache TTL and re-fetch from atcoder.jp.
    #[serde(default)]
    pub refresh: bool,
}

/// Params of [`SPEC_GET`]: read the persisted Problem Spec.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpecGetParams {
    /// Resolved operation target (`session.resolve` or
    /// `work_unit.resolve`; #504).
    pub target: OperationTarget,
    /// Problem selector: directory name or task screen name.
    #[serde(default)]
    pub problem: Option<String>,
}

/// Params of [`MAX_SOLVE`]: maximize a handwritten cost expression.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MaxSolveParams {
    /// Resolved operation target (`session.resolve` or
    /// `work_unit.resolve`; #504).
    pub target: OperationTarget,
    /// Problem selector: directory name or task screen name.
    #[serde(default)]
    pub problem: Option<String>,
    /// Cost expression text (`ac-max` DSL, e.g. `N * M + sum(A_i)`).
    pub cost: String,
    /// Result name under `analysis/bounds/`; `default` when omitted.
    #[serde(default)]
    pub name: Option<String>,
}

/// Params of [`IO_GENERATE`]: I/O skeleton generation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IoGenerateParams {
    /// Resolved operation target (`session.resolve` or
    /// `work_unit.resolve`; #504).
    pub target: OperationTarget,
    /// Problem selector: directory name or task screen name.
    #[serde(default)]
    pub problem: Option<String>,
    /// Reader style: `token`, `scanner`, `line`, `proconio`;
    /// `token` (std-only) when omitted.
    #[serde(default)]
    pub style: Option<String>,
    /// Persist the skeleton under `analysis/io/`; preview only otherwise.
    #[serde(default)]
    pub write: bool,
}

/// Params of [`IO_JUDGE`]: edit-boundary judging. `facts` and `plan`
/// are the `ac-iogen` [`EditFacts`](ac_iogen::EditFacts) /
/// [`EditPlan`](ac_iogen::EditPlan) JSON documents supplied by the
/// caller — the judge is frontend-independent (ADR-0010 D-4).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IoJudgeParams {
    /// Edit facts JSON (`ac-iogen` `EditFacts`).
    pub facts: serde_json::Value,
    /// Edit plan JSON (`ac-iogen` `EditPlan`).
    pub plan: serde_json::Value,
}

/// Params of [`SOURCE_ANALYZE`]: run the source-analysis pipeline on
/// the resolved problem's Rust sources.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceAnalyzeParams {
    /// Resolved operation target (`session.resolve` or
    /// `work_unit.resolve`; #504).
    pub target: OperationTarget,
    /// Problem selector: directory name or task screen name.
    #[serde(default)]
    pub problem: Option<String>,
    /// Charon compile timeout override in seconds; the extractor's
    /// default budget applies when omitted. Always clamped to the
    /// run's `job_timeout_secs` deadline.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Whole-job wall-clock budget in seconds (spec load + Charon +
    /// lowering + binding + resource analysis, #218); the daemon
    /// default (`AC_ANALYZE_JOB_TIMEOUT_SECS` or 300 s) applies when
    /// omitted. On expiry the run settles `timed_out`.
    #[serde(default)]
    pub job_timeout_secs: Option<u64>,
}

/// Params of [`SOURCE_ANALYZE_STATE`]: resolve the problem and report
/// its automation/analysis state without submitting a run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceAnalyzeStateParams {
    /// Resolved operation target (`session.resolve` or
    /// `work_unit.resolve`; #504).
    pub target: OperationTarget,
    /// Problem selector: directory name or task screen name.
    #[serde(default)]
    pub problem: Option<String>,
}

/// Params of [`SOURCE_ANALYZE_STATUS`] and [`SOURCE_ANALYZE_CANCEL`]:
/// the run id returned by [`SOURCE_ANALYZE`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceAnalyzeRunParams {
    /// Analysis run id (`analysis-…`).
    pub run: String,
}

/// Params of [`SOURCE_ANALYZE_REPORT`]: one page of the run's
/// serialized report. `offset` is a byte offset into the canonical
/// JSON document (0 for the first page); `max_bytes` is an optional
/// page-size hint the daemon clamps to its frame-safe bound.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceAnalyzeReportParams {
    /// Analysis run id (`analysis-…`).
    pub run: String,
    /// Byte offset of the requested page; must be a UTF-8 boundary.
    #[serde(default)]
    pub offset: u64,
    /// Requested page size in bytes; clamped daemon-side.
    #[serde(default)]
    pub max_bytes: Option<u64>,
}

/// Deserialize request `params`; JSON `null` means "no params" and is
/// rejected unless the caller handles it separately.
pub fn params<T: for<'de> Deserialize<'de>>(params: serde_json::Value) -> Result<T, String> {
    serde_json::from_value(params).map_err(|err| format!("invalid params: {err}"))
}
