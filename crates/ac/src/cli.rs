//! `ac` command line: clap tree, dispatch, and the session command
//! group. Domain groups whose backends land later (#22–#39) resolve
//! their target first, then hit the daemon's `unimplemented` stub —
//! see [`crate::proto::STUB_METHODS`] and `docs/cli.md`.

use std::{
    io::IsTerminal,
    path::{Path, PathBuf},
};

use ac_session::resolve::{ResolvedTarget, SubmitRequest, SubmitTarget, TargetRequest};
use ac_session::session::{
    CompetitionKind, ContestSession, Participation, SessionId, SessionPhase,
};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};

use crate::client::{self, CommandError, RunResult};
use crate::output::{self, Output};
use crate::proto::{self, SessionList};

/// Process exit codes; the convention is documented in `docs/cli.md`.
pub const EXIT_FAILURE: u8 = 1;
pub const EXIT_USAGE: u8 = 2;
pub const EXIT_UNAVAILABLE: u8 = 3;

/// `AtCoder` integrated competitive-programming environment (provisional name).
#[derive(Parser)]
#[command(
    name = "ac",
    version,
    about = "AtCoder competitive-programming workspace",
    after_help = "ac — AtCoder competitive programming workspace\n\nGet started:\n  ac                        Open the interactive workspace\n  ac tui                    Open the interactive workspace\n  ac get <problem URL>      Prepare a single problem for practice\n  ac join abc486            Prepare a contest\n  ac test abc486 c          Test a problem from any directory\n  ac submit abc486 c        Preview, confirm and track submission\n  ac login                  Sign in via the official login page\n  ac doctor                 Check your environment\n\nCommands:\n  get / join / test / run / show / cases / edit / analyze / status\n                           Problem-first workflow (anonymous practice works)\n  submit                    Preview, confirm and track submissions\n  analyze                   Optional static analysis\n  project                   Initialize or inspect the .ac workspace\n  auth / session / contest / problem / algorithm / heuristic\n                           Advanced contest and session commands\n  tui / doctor / daemon     Interactive client, diagnostics, daemon\n\nFirst run: `ac project init` marks a directory as an ac workspace;\nstate and credentials stay inside its .ac/ directory.\nMore: ac <command> --help. For Windows, see docs/platforms.md."
)]
pub struct Cli {
    /// Emit machine-readable JSON on stdout instead of human-readable text.
    #[arg(long, global = true)]
    json: bool,
    /// Explicit session id for target resolution.
    #[arg(long, global = true, value_name = "SESSION")]
    session: Option<SessionId>,
    /// Editing-file hint for target resolution.
    #[arg(long, global = true, value_name = "PATH")]
    file: Option<PathBuf>,
    /// Explicit ac project root containing `.ac/project.json`.
    #[arg(long, global = true, value_name = "PATH")]
    project: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Sign in through `AtCoder`'s official browser login page.
    Login(LoginArgs),
    /// Prepare one problem workspace from any directory: fetch statement,
    /// scaffold only that problem, and schedule automatic preparation.
    Get(GetShortcutArgs),
    /// Join a contest and prepare its workspace in the current directory.
    Join(JoinShortcutArgs),
    /// Run local tests for a problem (`ac test abc486 c`, `ac test c`,
    /// or bare inside a problem directory).
    Test(TestShortcutArgs),
    /// Run one execution without output comparison.
    Run(RunShortcutArgs),
    /// Show a problem statement in the browser, or print text with `--text`.
    Show(ShowShortcutArgs),
    /// Open the selected problem's source in `$VISUAL`/`$EDITOR`.
    Edit(EditShortcutArgs),
    /// Show the latest submission/result state for the selected problem.
    Status(StatusShortcutArgs),
    /// List effective local cases and their provenance.
    Cases(CasesShortcutArgs),
    /// Competition sessions (競技): create, inspect, resolve targets.
    #[command(hide = true)]
    Session {
        #[command(subcommand)]
        command: SessionCommand,
    },
    /// `AtCoder` contests: discovery, detail, and the join flow.
    #[command(hide = true)]
    Contest {
        #[command(subcommand)]
        command: ContestCommand,
    },
    /// Problems (問題) within a session.
    #[command(hide = true)]
    Problem {
        #[command(subcommand)]
        command: ProblemCommand,
    },
    /// Algorithm competition engine.
    #[command(hide = true)]
    Algorithm {
        #[command(subcommand)]
        command: AlgorithmCommand,
    },
    /// Heuristic competition engine.
    #[command(hide = true)]
    Heuristic {
        #[command(subcommand)]
        command: HeuristicCommand,
    },
    /// One-command submission pipeline (提出). Bare use previews and asks
    /// for explicit confirmation on a TTY; legacy subcommands stay valid.
    #[command(
        args_conflicts_with_subcommands = true,
        subcommand_precedence_over_arg = true
    )]
    Submit {
        #[command(subcommand)]
        command: Option<SubmitCommand>,
        #[command(flatten)]
        shortcut: SubmitShortcutArgs,
    },
    /// Results and history (成績).
    #[command(hide = true)]
    Results {
        #[command(subcommand)]
        command: ResultsCommand,
    },
    /// Static resource analysis. Bare `ac analyze` targets the current
    /// problem; grouped spec/max/io/source commands remain available.
    #[command(
        args_conflicts_with_subcommands = true,
        subcommand_precedence_over_arg = true
    )]
    Analyze {
        #[command(subcommand)]
        command: Option<AnalyzeCommand>,
        #[command(flatten)]
        shortcut: AnalyzeShortcutArgs,
    },
    /// `AtCoder` session authentication: login, status, logout (#73).
    #[command(hide = true)]
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// Interactive contest client (TUI); same daemon contract as the CLI (#102).
    Tui,
    /// Project ownership boundary: initialize or inspect the `.ac` root.
    Project {
        #[command(subcommand)]
        command: ProjectCommand,
    },
    /// Report availability and versions of external tools this project relies on.
    Doctor,
    /// Daemon control; bare `ac daemon` runs the daemon in the foreground.
    #[command(hide = true)]
    Daemon {
        #[command(subcommand)]
        command: Option<DaemonCommand>,
    },
    /// Print shell completions for bash, zsh, or fish.
    #[command(hide = true)]
    Completions {
        /// Target shell.
        shell: clap_complete::Shell,
    },
}

#[derive(clap::Args)]
struct LoginArgs {
    /// Browser-login wait budget in seconds (testing/operator override).
    #[arg(long, value_name = "SECS", hide = true)]
    timeout_secs: Option<u64>,
    /// Print the advanced Tampermonkey userscript for the browser bridge.
    /// Hidden advanced path: `ac login` prepares the first-party
    /// extension automatically and never requires this.
    #[arg(long, hide = true)]
    print_userscript: bool,
    /// Write the first-party browser extension files to DIR and exit.
    /// `ac login` already stages them under `.ac/browser-extension/`
    /// automatically; this flag only exists for manual inspection or
    /// nonstandard load-unpacked setups.
    #[arg(long, value_name = "DIR")]
    export_extension: Option<std::path::PathBuf>,
}

/// Positional problem reference shared by the problem-first commands:
/// zero tokens use cwd/`--file` hints, one token accepts a label, task
/// screen name, or task URL, and two tokens are `<contest> <problem>`.
#[derive(clap::Args, Clone, Debug, Default)]
struct ProblemPositionals {
    /// Problem reference: `[contest] <problem>`, `<contest_problem>`, or task URL.
    #[arg(value_name = "PROBLEM", num_args = 0..=2)]
    reference: Vec<String>,
}

#[derive(clap::Args)]
struct GetShortcutArgs {
    #[command(flatten)]
    problem: ProblemPositionals,
    /// Workspace directory; defaults to `./<contest>_<problem>`.
    #[arg(long, value_name = "PATH", conflicts_with = "here")]
    workspace: Option<PathBuf>,
    /// Use the current directory as the problem workspace without overwriting existing sources.
    #[arg(long)]
    here: bool,
    /// Bypass statement cache TTL.
    #[arg(long)]
    refresh: bool,
}

#[derive(clap::Args)]
struct JoinShortcutArgs {
    /// Contest slug or contest URL.
    contest: String,
    /// Workspace directory; defaults to `./<contest>`.
    #[arg(long, value_name = "PATH")]
    workspace: Option<PathBuf>,
    /// Participation mode; `contest` registers officially, while
    /// `practice`/`virtual` do not.
    #[arg(long, value_enum, default_value_t = ParticipationArg::Practice)]
    participation: ParticipationArg,
    /// Competition domain; derived from the slug when omitted.
    #[arg(long, value_enum)]
    kind: Option<KindArg>,
    /// `AtCoder` account handle.
    #[arg(long)]
    account: Option<String>,
}

// Independent case-mode/offline switches are the CLI contract
// (problem-first §5); a state machine would hide the exclusivity
// clap already enforces.
#[allow(clippy::struct_excessive_bools)]
#[derive(clap::Args)]
struct TestShortcutArgs {
    #[command(flatten)]
    problem: ProblemPositionals,
    #[command(flatten)]
    test: TestArgs,
    /// Re-run statement-derived preparation even when hashes are unchanged.
    #[arg(long)]
    refresh: bool,
    /// Also fetch the problem's published system cases before testing
    /// (problem-first §5 `test --full`).
    #[arg(long, conflicts_with = "stress")]
    full: bool,
    /// Also run the deterministic case generator before testing
    /// (problem-first §5 `test --stress`).
    #[arg(long)]
    stress: bool,
    /// Use only persisted data; never touch the network
    /// (problem-first §5 `--offline`).
    #[arg(long, conflicts_with_all = ["full", "stress"])]
    offline: bool,
}

#[derive(clap::Args)]
struct RunShortcutArgs {
    #[command(flatten)]
    problem: ProblemPositionals,
    #[command(flatten)]
    run: RunArgs,
    /// Re-run statement-derived preparation even when hashes are unchanged.
    #[arg(long)]
    refresh: bool,
}

#[derive(clap::Args)]
struct ShowShortcutArgs {
    #[command(flatten)]
    problem: ProblemPositionals,
    /// Compatibility problem selector used when positional arguments collide.
    #[arg(long, value_name = "PROBLEM")]
    legacy_problem: Option<String>,
    /// Statement language (`ja`, `en`, …); prefers `ja`.
    #[arg(long, value_name = "LANG")]
    lang: Option<String>,
    /// Print the plain-text statement instead of opening the browser.
    #[arg(long)]
    text: bool,
    /// Open the statement in the browser (default for human output).
    #[arg(long, conflicts_with = "text")]
    browser: bool,
}

#[derive(clap::Args)]
struct EditShortcutArgs {
    #[command(flatten)]
    problem: ProblemPositionals,
    /// Compatibility problem selector used when positional arguments collide.
    #[arg(long, value_name = "PROBLEM")]
    legacy_problem: Option<String>,
}

#[derive(clap::Args)]
struct StatusShortcutArgs {
    #[command(flatten)]
    problem: ProblemPositionals,
    /// Compatibility problem selector used when positional arguments collide.
    #[arg(long, value_name = "PROBLEM")]
    legacy_problem: Option<String>,
    /// Poll until the latest submission reaches a terminal state.
    #[arg(long)]
    watch: bool,
}

#[derive(clap::Args)]
struct CasesShortcutArgs {
    #[command(flatten)]
    problem: ProblemPositionals,
    /// Compatibility problem selector used when positional arguments collide.
    #[arg(long, value_name = "PROBLEM")]
    legacy_problem: Option<String>,
}

#[derive(clap::Args)]
struct SubmitShortcutArgs {
    #[command(flatten)]
    problem: ProblemPositionals,
    /// Compatibility problem selector used when positional arguments collide.
    #[arg(long, value_name = "PROBLEM")]
    legacy_problem: Option<String>,
    /// Language name/pattern resolved on the live submit form; inferred
    /// from the source extension when omitted.
    #[arg(long, value_name = "LANG")]
    language: Option<String>,
    /// Send without tracking the submission to a terminal state.
    #[arg(long)]
    no_watch: bool,
    /// Re-run automatic preparation before previewing.
    #[arg(long)]
    refresh: bool,
}

#[derive(clap::Args)]
struct AnalyzeShortcutArgs {
    #[command(flatten)]
    problem: ProblemPositionals,
    /// Compatibility problem selector used when positional arguments collide.
    #[arg(long, value_name = "PROBLEM")]
    legacy_problem: Option<String>,
    /// Return the analysis run handle immediately instead of waiting.
    #[arg(long)]
    no_wait: bool,
}

#[derive(Subcommand)]
enum ProjectCommand {
    /// Initialize `path` (default: current directory) as an ac project root.
    Init {
        /// Directory to initialize; must already exist.
        path: Option<PathBuf>,
    },
    /// Show the resolved project root and `.ac` layout.
    Status,
    /// Initialize a local work unit in `path` (default: current directory).
    ///
    /// Writes the unit binding (`.ac/unit.json`) without any official
    /// fetch, session, or network access. Inside a mapped contest
    /// workspace the binding attaches the already-recorded official
    /// problem instead. Existing bindings and files are kept.
    UnitInit {
        /// Problem directory to bind; must exist or be creatable.
        path: Option<PathBuf>,
        /// Optional display name recorded in the binding.
        #[arg(long)]
        name: Option<String>,
    },
    /// Resolve a work unit from `path` (default: current directory) or
    /// the global editing-file/session hints.
    UnitResolve {
        /// Path inside the unit to resolve; must agree with `--file` when
        /// both hints identify a unit.
        path: Option<PathBuf>,
    },
    /// Migrate a per-problem contest workspace to the single-package
    /// layout (#522).
    ///
    /// Bare invocation previews the relocation plan; `--apply` performs
    /// it. The migration is non-destructive: sources, cases, analysis,
    /// and bindings move (never copy or delete), leftover unit
    /// directories and before-images land in the backup directory, and
    /// conflicting destinations abort before any write.
    MigrateLayout {
        /// Workspace root to migrate; defaults to the nearest ancestor
        /// of the current directory holding `.ac/workspace.json`.
        #[arg(long, value_name = "DIR")]
        workspace: Option<PathBuf>,
        /// Execute the migration (default: preview only).
        #[arg(long)]
        apply: bool,
        /// Backup directory for moved unit directories and rollback
        /// artifacts; defaults to `.ac/migration/<timestamp>` inside the
        /// workspace. May point outside the workspace.
        #[arg(long, value_name = "DIR")]
        backup_dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum SessionCommand {
    /// List all sessions.
    List,
    /// Show one session.
    Get {
        /// Session id.
        id: SessionId,
    },
    /// Create a session bound to a workspace directory.
    Create(CreateArgs),
    /// Delete a session.
    Delete {
        /// Session id.
        id: SessionId,
    },
    /// Apply a lifecycle transition.
    Transition {
        /// Session id.
        id: SessionId,
        /// Lifecycle move to apply.
        transition: proto::SessionTransitionName,
    },
    /// Resolve the operation target from session/cwd/editing-file hints.
    Resolve,
    /// Fetch tasks and (re)generate the session workspace.
    Prepare {
        /// Session id; resolved from `--session`/`--file`/cwd hints
        /// when omitted.
        id: Option<SessionId>,
    },
    /// Show session phase plus official-window timing.
    Status {
        /// Session id; resolved from `--session`/`--file`/cwd hints
        /// when omitted.
        id: Option<SessionId>,
    },
}

#[derive(Subcommand)]
enum ContestCommand {
    /// List contests from the official list page.
    List,
    /// Show one contest's detail, registration signal, and rules facts.
    Show {
        /// Contest slug (e.g. `abc351`); an atcoder.jp contest URL is
        /// also accepted.
        slug: String,
    },
    /// Join a contest: official registration, session creation, rules
    /// fetch, and workspace generation.
    Join(JoinArgs),
}

#[derive(clap::Args)]
struct JoinArgs {
    /// Contest slug to join (e.g. `abc351`, `ahc001`); an
    /// atcoder.jp contest URL is also accepted.
    slug: String,
    /// Division for divided contests.
    #[arg(long, value_enum)]
    division: Option<DivisionArg>,
    /// Existing directory to adopt as the workspace (e.g. a
    /// cargo-compete tree). Generated under the data dir when omitted.
    #[arg(long, value_name = "PATH")]
    workspace: Option<PathBuf>,
    /// Competition domain; derived from the slug when omitted.
    #[arg(long, value_enum)]
    kind: Option<KindArg>,
    /// Participation mode; `contest` (default) registers officially,
    /// `virtual`/`practice` skip the registration POST.
    #[arg(long, value_enum)]
    participation: Option<ParticipationArg>,
    /// Session id; generated when omitted.
    #[arg(long)]
    id: Option<SessionId>,
    /// `AtCoder` account handle.
    #[arg(long)]
    account: Option<String>,
}

#[derive(Clone, Copy, ValueEnum)]
enum DivisionArg {
    /// `With AI` division.
    WithAi,
    /// `Human Only` division.
    HumanOnly,
}

impl From<DivisionArg> for ac_session::rules::Division {
    fn from(division: DivisionArg) -> Self {
        match division {
            DivisionArg::WithAi => Self::WithAi,
            DivisionArg::HumanOnly => Self::HumanOnly,
        }
    }
}

#[derive(clap::Args)]
struct CreateArgs {
    /// Competition domain.
    #[arg(long, value_enum, default_value_t = KindArg::Algorithm)]
    kind: KindArg,
    /// Workspace root directory (must exist).
    #[arg(long, value_name = "PATH")]
    workspace: PathBuf,
    /// `AtCoder` contest slug to bind (e.g. `abc351`, `ahc001`).
    #[arg(long)]
    contest: Option<String>,
    /// Session id; generated when omitted.
    #[arg(long)]
    id: Option<SessionId>,
    /// Participation mode; defaults to `contest` with `--contest`, else `practice`.
    #[arg(long, value_enum)]
    participation: Option<ParticipationArg>,
    /// `AtCoder` account handle.
    #[arg(long)]
    account: Option<String>,
}

#[derive(Clone, Copy, ValueEnum)]
enum KindArg {
    /// Algorithm competition.
    Algorithm,
    /// Heuristic competition.
    Heuristic,
}

impl From<KindArg> for CompetitionKind {
    fn from(kind: KindArg) -> Self {
        match kind {
            KindArg::Algorithm => Self::Algorithm,
            KindArg::Heuristic => Self::Heuristic,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum ParticipationArg {
    /// Untied practice.
    Practice,
    /// Official contest participation.
    Contest,
    /// Timed virtual participation.
    Virtual,
}

impl From<ParticipationArg> for Participation {
    fn from(mode: ParticipationArg) -> Self {
        match mode {
            ParticipationArg::Practice => Self::Practice,
            ParticipationArg::Contest => Self::Contest,
            ParticipationArg::Virtual => Self::Virtual,
        }
    }
}

#[derive(Subcommand)]
enum ProblemCommand {
    /// List problems of the resolved session.
    List,
    /// Show one problem: statement, samples, limits, score, provenance.
    #[command(visible_alias = "show")]
    Get {
        /// Problem id (task screen name like `abc351_a`, or workspace
        /// dir label like `a`).
        id: String,
        /// Statement language (`ja`, `en`, …); prefers `ja`.
        #[arg(long, value_name = "LANG")]
        lang: Option<String>,
    },
    /// Copy the problem statement, its samples, or its link to the
    /// clipboard.
    Copy {
        /// Problem id (task screen name or workspace dir label).
        id: String,
        /// What to copy.
        #[arg(long, value_enum, default_value_t = proto::CopyKind::Statement)]
        kind: proto::CopyKind,
        /// Statement language for `statement`/`samples` payloads.
        #[arg(long, value_name = "LANG")]
        lang: Option<String>,
    },
    /// Persist official samples to `testcases/samples/` so `algorithm
    /// test` runs them offline as file cases (#99).
    Samples(SamplesArgs),
    /// Download published system testcases from public Dropbox shared
    /// links into `testcases/system/` (#100). Requires a Dropbox API
    /// token at `<data dir>/tokens/dropbox.json`.
    SystemCases(SystemCasesArgs),
    /// Open the problem's source file in $VISUAL/$EDITOR (default `vi`).
    /// Run `ac algorithm test|run`, `ac submit`, or `ac problem` from
    /// inside the workspace to target this problem via `--file`/cwd.
    Edit {
        /// Problem id; defaults to the problem containing the editing
        /// file or working directory.
        id: Option<String>,
    },
}

#[derive(clap::Args)]
struct SamplesArgs {
    /// Problem id (task screen name like `abc351_a`, or workspace dir
    /// label like `a`); required unless `--all`.
    #[arg(required_unless_present = "all")]
    id: Option<String>,
    /// Persist samples for every problem in the session.
    #[arg(long, conflicts_with = "id")]
    all: bool,
    /// Bypass the statement cache TTL and re-fetch from atcoder.jp.
    #[arg(long)]
    refresh: bool,
    /// Statement language for sample extraction; prefers `ja`.
    #[arg(long, value_name = "LANG")]
    lang: Option<String>,
}

#[derive(clap::Args)]
struct SystemCasesArgs {
    /// Problem id (task screen name like `abc351_a`, or workspace dir
    /// label like `a`); required unless `--all`.
    #[arg(required_unless_present = "all")]
    id: Option<String>,
    /// Download system testcases for every problem in the session.
    #[arg(long, conflicts_with = "id")]
    all: bool,
    /// Explicit Dropbox shared link (`https://www.dropbox.com/sh/…` or
    /// `/s/…`); skips statement and community-index discovery.
    #[arg(long, value_name = "URL", conflicts_with = "all")]
    link: Option<String>,
    /// Path inside the shared folder (or a file id) to download;
    /// requires `--link`.
    #[arg(long, value_name = "PATH", requires = "link")]
    path: Option<String>,
    /// Bypass the statement cache TTL when scanning for links.
    #[arg(long)]
    refresh: bool,
}

#[derive(Subcommand)]
enum AlgorithmCommand {
    /// Run local tests for the resolved target.
    Test(TestArgs),
    /// Run a single execution without output comparison.
    Run(RunArgs),
    /// Generate deterministic test cases from the problem statement.
    Cases(CasesArgs),
    /// Interactive (対話型) problem sessions: manual run/record,
    /// replay, and case listing (#503).
    Interactive {
        #[command(subcommand)]
        command: InteractiveCommand,
    },
}

/// Shared flags for `algorithm test`/`run`.
#[derive(clap::Args)]
struct AlgorithmArgs {
    /// Problem selector: workspace directory name or task screen name.
    #[arg(long, value_name = "PROBLEM")]
    problem: Option<String>,
    /// Ad-hoc stdin text, run as the `stdin` case.
    #[arg(long, value_name = "TEXT", conflicts_with = "stdin_file")]
    stdin: Option<String>,
    /// Ad-hoc stdin file, run as the `stdin` case.
    #[arg(long, value_name = "PATH")]
    stdin_file: Option<PathBuf>,
    /// Skip sample cases fetched from the problem statement.
    #[arg(long)]
    no_samples: bool,
    /// Optimized (release) build instead of debug.
    #[arg(long)]
    release: bool,
    /// Judge-profile language key for judge-compatible runs.
    #[arg(long, value_name = "KEY")]
    language: Option<String>,
    /// Explicit `judge-profile/v1` JSON path.
    #[arg(long, value_name = "PATH")]
    profile: Option<PathBuf>,
    /// Per-case timeout in milliseconds.
    #[arg(long, value_name = "MS")]
    timeout: Option<u64>,
    /// Problem memory limit in bytes.
    #[arg(long, value_name = "BYTES")]
    memory_bytes: Option<u64>,
}

#[derive(clap::Args)]
struct TestArgs {
    #[command(flatten)]
    common: AlgorithmArgs,
    /// Run only these cases (repeatable).
    #[arg(long = "case", value_name = "NAME")]
    cases: Vec<String>,
    /// Output comparison rule for cases with expected output.
    #[arg(long, value_enum)]
    comparator: Option<proto::ComparatorName>,
    /// Absolute epsilon for `--comparator float`.
    #[arg(long, value_name = "EPS", requires = "comparator")]
    epsilon: Option<f64>,
}

#[derive(clap::Args)]
struct RunArgs {
    #[command(flatten)]
    common: AlgorithmArgs,
    /// Run this case's input without comparison.
    #[arg(long, value_name = "NAME")]
    case: Option<String>,
}

#[derive(Subcommand)]
enum InteractiveCommand {
    /// Manual interactive session in this terminal; `--record` saves
    /// the transcript as an interactive case. Never produces a PASS.
    Run(InteractiveRunArgs),
    /// Replay a recorded interactive case against the current solver.
    Replay(InteractiveReplayArgs),
    /// List recorded interactive cases for the resolved problem.
    List(InteractiveListArgs),
}

/// Solver-selection flags shared by `interactive run`/`replay`.
#[derive(clap::Args)]
struct InteractiveSolverArgs {
    /// Problem selector: workspace directory name or task screen name.
    #[arg(long, value_name = "PROBLEM")]
    problem: Option<String>,
    /// Optimized (release) build instead of debug.
    #[arg(long)]
    release: bool,
    /// Judge-profile language key for judge-compatible runs.
    #[arg(long, value_name = "KEY")]
    language: Option<String>,
    /// Explicit `judge-profile/v1` JSON path.
    #[arg(long, value_name = "PATH")]
    profile: Option<PathBuf>,
    /// Session/replay wall-clock cap in milliseconds.
    #[arg(long, value_name = "MS")]
    timeout: Option<u64>,
    /// Problem memory limit in bytes.
    #[arg(long, value_name = "BYTES")]
    memory_bytes: Option<u64>,
}

#[derive(clap::Args)]
struct InteractiveRunArgs {
    #[command(flatten)]
    solver: InteractiveSolverArgs,
    /// Record the session as `testcases/interactive/<NAME>/case.json`.
    #[arg(long, value_name = "NAME")]
    record: Option<String>,
}

#[derive(clap::Args)]
struct InteractiveReplayArgs {
    #[command(flatten)]
    solver: InteractiveSolverArgs,
    /// Interactive case name under `testcases/interactive/`.
    #[arg(long, value_name = "NAME")]
    case: String,
    /// Per solver-turn wait cap in milliseconds.
    #[arg(long, value_name = "MS")]
    turn_timeout: Option<u64>,
}

#[derive(clap::Args)]
struct InteractiveListArgs {
    /// Problem selector: workspace directory name or task screen name.
    #[arg(long, value_name = "PROBLEM")]
    problem: Option<String>,
}

#[derive(clap::Args)]
struct CasesArgs {
    /// Problem selector: workspace directory name or task screen name.
    #[arg(long, value_name = "PROBLEM")]
    problem: Option<String>,
    /// Preferred statement language for format/constraint extraction.
    #[arg(long, value_name = "LANG")]
    lang: Option<String>,
    /// PRNG seed base for the `random-max` case.
    #[arg(long, value_name = "SEED")]
    seed: Option<u32>,
    /// Import cases from a cargo-compete testcase YAML instead of
    /// generating.
    #[arg(long, value_name = "PATH", conflicts_with = "import_dir")]
    import: Option<PathBuf>,
    /// Bulk-import testcase YAML assets for the resolved problem (or
    /// every problem with `--all`): reads `<dir>/<problem>.{yml,yaml}`
    /// under the workspace root and `*.{yml,yaml}` inside each
    /// problem's `<dir>/` directory.
    #[arg(long, value_name = "DIR")]
    import_dir: Option<PathBuf>,
    /// Apply `--import-dir` to every problem in the workspace.
    #[arg(long, requires = "import_dir", conflicts_with = "problem")]
    all: bool,
    /// List cases without writing `testcases/` files.
    #[arg(long)]
    list_only: bool,
    /// Require the persisted Problem Spec (`ac analyze spec build`)
    /// to be complete and fully interpreted before generating (#157).
    #[arg(long)]
    from_spec: bool,
}

#[derive(Subcommand)]
enum AnalyzeCommand {
    /// Problem Spec (`ac-spec/1`) extraction and inspection.
    Spec {
        #[command(subcommand)]
        command: SpecCommand,
    },
    /// Handwritten cost maximization over the persisted spec.
    Max {
        #[command(subcommand)]
        command: MaxCommand,
    },
    /// I/O skeleton generation and edit-boundary judging.
    Io {
        #[command(subcommand)]
        command: IoCommand,
    },
    /// End-to-end source analysis: snapshot → Charon → Program IR →
    /// spec binding + resource bounds report (#201).
    Source(SourceArgs),
}

#[derive(Subcommand)]
enum SpecCommand {
    /// Extract the problem statement into a Problem Spec and persist
    /// it under `analysis/`.
    Build(SpecArgs),
    /// Show the persisted Problem Spec and its provenance.
    Get {
        /// Problem id (task screen name or workspace dir label);
        /// resolved from `--file`/cwd hints when omitted.
        id: Option<String>,
    },
}

#[derive(clap::Args)]
struct SpecArgs {
    /// Problem id (task screen name like `abc351_a`, or workspace dir
    /// label like `a`).
    id: String,
    /// Preferred statement language (`ja`, `en`, …); the extractor
    /// falls back `ja` → `en` → first.
    #[arg(long, value_name = "LANG")]
    lang: Option<String>,
    /// Bypass the statement cache TTL and re-fetch from atcoder.jp.
    #[arg(long)]
    refresh: bool,
}

#[derive(Subcommand)]
enum MaxCommand {
    /// Maximize a handwritten cost expression over the persisted spec
    /// and persist the `BoundResult`.
    Solve(MaxSolveArgs),
}

#[derive(clap::Args)]
struct MaxSolveArgs {
    /// Problem id; resolved from `--file`/cwd hints when omitted.
    id: Option<String>,
    /// Cost expression (`ac-max` DSL, e.g. `N * M + sum(A_i)`).
    #[arg(long, value_name = "EXPR")]
    cost: String,
    /// Result name under `analysis/bounds/`; `default` when omitted.
    #[arg(long, value_name = "NAME")]
    name: Option<String>,
}

#[derive(Subcommand)]
enum IoCommand {
    /// Generate an I/O skeleton from the persisted spec. Prints a
    /// preview; `--write` persists it under `analysis/io/` without
    /// touching existing solutions.
    Generate(IoGenerateArgs),
    /// Judge an edit plan against caller-supplied facts JSON (the
    /// `ac-iogen` edit-boundary judge; frontend-independent).
    Judge(IoJudgeArgs),
}

#[derive(clap::Args)]
struct IoGenerateArgs {
    /// Problem id; resolved from `--file`/cwd hints when omitted.
    id: Option<String>,
    /// Reader style.
    #[arg(long, value_enum)]
    style: Option<IoStyleArg>,
    /// Persist the skeleton under `analysis/io/<style>.rs`.
    #[arg(long)]
    write: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum IoStyleArg {
    /// Whitespace-token reader (std-only).
    Token,
    /// `read_to_string` + cursor `Scanner` (std-only).
    Scanner,
    /// `read_line` per physical line (std-only).
    Line,
    /// `proconio::input!` macro (requires the external crate).
    Proconio,
}

impl IoStyleArg {
    fn name(self) -> &'static str {
        match self {
            Self::Token => "token",
            Self::Scanner => "scanner",
            Self::Line => "line",
            Self::Proconio => "proconio",
        }
    }
}

#[derive(clap::Args)]
struct SourceArgs {
    /// Problem id; resolved from `--file`/cwd hints when omitted.
    id: Option<String>,
    /// Charon compile timeout in seconds; the extractor's default
    /// budget applies when omitted. Always clamped to the job
    /// deadline (`--job-timeout-secs`).
    #[arg(long, value_name = "SECS")]
    timeout_secs: Option<u64>,
    /// Whole-analysis wall-clock budget in seconds covering the
    /// Charon compile, lowering, binding, and resource analysis
    /// (#218); on expiry the daemon run settles `timed_out`. Default:
    /// `AC_ANALYZE_JOB_TIMEOUT_SECS` or 300 s.
    #[arg(long, value_name = "SECS")]
    job_timeout_secs: Option<u64>,
    /// Return the analysis run handle immediately instead of polling
    /// to completion (the analysis keeps running daemon-side; read it
    /// back with `--status <RUN>` or stop it with `--cancel <RUN>`).
    #[arg(long, conflicts_with_all = ["status", "cancel"])]
    no_wait: bool,
    /// Print the status of an analysis run id (`analysis-…`) instead
    /// of submitting a new run.
    #[arg(
        long,
        value_name = "RUN",
        conflicts_with_all = ["cancel", "id", "timeout_secs", "job_timeout_secs"]
    )]
    status: Option<String>,
    /// Cancel a running analysis run id (`analysis-…`).
    #[arg(
        long,
        value_name = "RUN",
        conflicts_with_all = ["id", "timeout_secs", "job_timeout_secs"]
    )]
    cancel: Option<String>,
}

#[derive(clap::Args)]
struct IoJudgeArgs {
    /// `ac-iogen` `EditFacts` JSON document.
    #[arg(long, value_name = "PATH")]
    facts: PathBuf,
    /// `ac-iogen` `EditPlan` JSON document.
    #[arg(long, value_name = "PATH")]
    plan: PathBuf,
}

#[derive(Subcommand)]
enum HeuristicCommand {
    /// Run (or resume) evaluation for an experiment; `--holdout`
    /// evaluates only seed sets the experiment did not select on.
    /// The experiment id defaults to the single visible experiment.
    Eval(EvalArgs),
    /// List recorded experiments.
    Experiments,
    /// Compare candidates against a baseline on shared seeds.
    Compare(CompareArgs),
    /// Pin a candidate as the experiment's selection.
    Promote {
        /// Experiment id; defaults to the single visible experiment.
        experiment: Option<String>,
        /// Manifest candidate to promote.
        #[arg(long, value_name = "CANDIDATE")]
        candidate: String,
    },
    /// Show the current promoted selection.
    Selection {
        /// Experiment id; defaults to the single visible experiment.
        experiment: Option<String>,
    },
    /// Submit the promoted (or `--candidate`) source through the
    /// submission pipeline; the pinned snapshot bytes are verified
    /// against the manifest before sending.
    Submit(HeuristicSubmitArgs),
    /// List submissions linked to an experiment.
    Submissions {
        /// Experiment id; defaults to the single visible experiment.
        experiment: Option<String>,
    },
    /// Evaluation toolsets: acquisition, build, and listing.
    Toolset {
        #[command(subcommand)]
        command: ToolsetCommand,
    },
    /// Seed sets: definition and listing.
    Seeds {
        #[command(subcommand)]
        command: SeedsCommand,
    },
    /// Experiment definition and reproducibility inspection.
    Experiment {
        #[command(subcommand)]
        command: ExperimentCommand,
    },
}

#[derive(Subcommand)]
enum ToolsetCommand {
    /// Acquire the official tool archive, build the tools, and
    /// register the toolset. `--archive-url` accepts `file://` for
    /// fixture/offline preparation; otherwise the task page is scanned
    /// on atcoder.jp.
    Prepare(ToolsetPrepareArgs),
    /// List persisted toolsets.
    List {
        /// Restrict to one contest slug.
        #[arg(long)]
        contest: Option<String>,
    },
}

#[derive(clap::Args)]
struct ToolsetPrepareArgs {
    /// Contest slug the tools belong to (e.g. `ahc001`); inferred
    /// from the resolved heuristic session when omitted.
    #[arg(long)]
    contest: Option<String>,
    /// Problem label within the contest (`a`, `b`, …).
    #[arg(long)]
    problem: String,
    /// Whether a higher or lower score wins.
    #[arg(long, value_enum)]
    score_direction: ScoreDirectionArg,
    /// Absolute vs reference-relative score expression.
    #[arg(long, value_enum)]
    score_kind: ScoreKindArg,
    /// Execution protocol override; detected from the archive when
    /// omitted.
    #[arg(long, value_enum)]
    protocol: Option<ProtocolArg>,
    /// Per-solver wall-clock limit in milliseconds.
    #[arg(long)]
    time_limit_ms: Option<u64>,
    /// Per-solver memory limit in MiB.
    #[arg(long)]
    memory_limit_mb: Option<u64>,
    /// Version tag for the shipped `seeds.txt`.
    #[arg(long)]
    seeds_version: Option<String>,
    /// Explicit archive URL; skips task-page discovery. `file://`
    /// reads a local archive.
    #[arg(long)]
    archive_url: Option<String>,
    /// Expected lowercase hex SHA-256 of the archive.
    #[arg(long)]
    expected_sha256: Option<String>,
    /// Rebuild even when release binaries already exist.
    #[arg(long)]
    rebuild: bool,
    /// Official web visualizer URL (H-06 fallback record).
    #[arg(long)]
    web_visualizer: Option<String>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ScoreDirectionArg {
    /// Higher score is better.
    Max,
    /// Lower score is better.
    Min,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ScoreKindArg {
    /// Absolute score.
    Absolute,
    /// Score relative to a reference.
    Relative,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ProtocolArg {
    /// Solver reads all input, writes all output.
    Batch,
    /// Tester drives the solver turn by turn.
    Interactive,
}

#[derive(Subcommand)]
enum SeedsCommand {
    /// Resolve a seed spec and persist the content-derived seed set.
    Define(SeedDefineArgs),
    /// List persisted seed sets of a toolset.
    List {
        /// Toolset id; defaults to the single ready toolset.
        #[arg(long)]
        toolset: Option<String>,
        /// Restrict to one kind.
        #[arg(long, value_enum)]
        kind: Option<SeedKindArg>,
    },
}

#[derive(clap::Args)]
struct SeedDefineArgs {
    /// Toolset the seeds belong to; defaults to the single ready
    /// toolset.
    #[arg(long)]
    toolset: Option<String>,
    /// Train/eval usage kind.
    #[arg(long, value_enum)]
    kind: SeedKindArg,
    /// Inclusive range `START END STEP` (exactly one spec required).
    #[arg(long, num_args = 3, value_names = ["START", "END", "STEP"])]
    range: Option<Vec<u64>>,
    /// Comma-separated explicit seed values.
    #[arg(long, value_delimiter = ',')]
    values: Option<Vec<u64>>,
    /// `seeds.txt` file parsed line by line.
    #[arg(long)]
    file: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum SeedKindArg {
    /// Seeds reserved for training/tuning.
    Train,
    /// Seeds reserved for evaluation/measurement.
    Eval,
}

#[derive(Subcommand)]
enum ExperimentCommand {
    /// Define an experiment: pin the toolset, seed sets, candidate
    /// source snapshots, and optional solver binaries into a
    /// reproducibility manifest.
    Define(ExperimentDefineArgs),
    /// Show the experiment's reproducibility manifest.
    Manifest {
        /// Experiment id; defaults to the single visible experiment.
        experiment: Option<String>,
    },
    /// Re-check the manifest pins against the filesystem
    /// (verified/drifted/missing per candidate source and solver
    /// binary).
    Verify {
        /// Experiment id; defaults to the single visible experiment.
        experiment: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum SnapshotArg {
    /// Reference the workspace file by fingerprint.
    Reference,
    /// Copy the bytes into the store's snapshot directory.
    Copy,
}

#[derive(clap::Args)]
struct ExperimentDefineArgs {
    /// Experiment id (also the eval resume key).
    id: String,
    /// Problem under evaluation; defaults to the toolset's problem.
    #[arg(long)]
    problem: Option<String>,
    /// Evaluation toolset id (must be `ready`); defaults to the
    /// single ready toolset.
    #[arg(long)]
    toolset: Option<String>,
    /// Seed set id to evaluate (repeatable, at least one).
    #[arg(long = "seed-set", value_name = "ID")]
    seed_sets: Vec<String>,
    /// Candidate as `ID=PATH` to its source file, or a bare `PATH`
    /// whose id is the file stem (repeatable).
    #[arg(long = "candidate", value_name = "ID=PATH")]
    candidates: Vec<String>,
    /// Solver executable as `ID=PATH` for a candidate (repeatable);
    /// the pinned source is submitted, the solver is what eval runs.
    #[arg(long = "solver", value_name = "ID=PATH")]
    solvers: Vec<String>,
    /// Compile the candidate's pinned source into its solver during
    /// define, as `ID` or `ID=auto|rustc|cargo` (repeatable; issue
    /// #76). Mutually exclusive with `--solver` for the same candidate.
    #[arg(long = "build", value_name = "ID[=MODE]")]
    builds: Vec<String>,
    /// Candidate parameter as `ID=KEY=VALUE` (repeatable).
    #[arg(long = "param", value_name = "ID=KEY=VALUE")]
    params: Vec<String>,
    /// Source snapshot mode for all candidates.
    #[arg(long, value_enum)]
    snapshot: Option<SnapshotArg>,
}

#[derive(clap::Args)]
#[allow(clippy::struct_excessive_bools)]
struct EvalArgs {
    /// Experiment id to evaluate — also the progress/cancel target;
    /// defaults to the single visible experiment.
    experiment: Option<String>,
    /// Evaluate only unused `eval`-kind seed sets (holdout).
    #[arg(long)]
    holdout: bool,
    /// Restrict evaluation to these candidates (repeatable).
    #[arg(long = "candidate", value_name = "ID")]
    candidates: Vec<String>,
    /// Block until the evaluation reaches a terminal state, printing
    /// progress to stderr (the synchronous mode).
    #[arg(long)]
    wait: bool,
    /// Print evaluation progress and exit.
    #[arg(
        long,
        conflicts_with_all = ["holdout", "candidates", "wait"]
    )]
    status: bool,
    /// Cancel the evaluation, preserving partial results.
    #[arg(
        long,
        conflicts_with_all = ["holdout", "candidates", "wait"]
    )]
    cancel: bool,
}

#[derive(clap::Args)]
struct CompareArgs {
    /// Experiment id whose candidates are compared; defaults to the
    /// single visible experiment.
    experiment: Option<String>,
    /// Baseline candidate inside the experiment; defaults to the
    /// promoted candidate, else the first manifest candidate.
    #[arg(long, value_name = "CANDIDATE")]
    baseline: Option<String>,
    /// Compare against a candidate of another experiment instead.
    #[arg(long, value_name = "EXPERIMENT")]
    baseline_experiment: Option<String>,
}

#[derive(clap::Args)]
struct HeuristicSubmitArgs {
    /// Experiment id the submitted candidate belongs to; defaults to
    /// the single visible experiment.
    experiment: Option<String>,
    /// Candidate to submit; defaults to the promoted selection.
    #[arg(long, value_name = "CANDIDATE")]
    candidate: Option<String>,
    /// Language name/pattern resolved on the live submit form.
    #[arg(long, default_value = "rust")]
    language: String,
    /// Task screen name; defaults to the experiment's problem.
    #[arg(long)]
    problem: Option<String>,
    /// Division override (`with-ai`/`human-only`); defaults to the
    /// session rules' division.
    #[arg(long, value_enum)]
    division: Option<DivisionArg>,
}

#[derive(Subcommand)]
enum SubmitCommand {
    /// Preview the fixed submission: resolved problem/language plus the
    /// exact bytes, SHA-256, and byte length that `submit send` would post.
    Preview {
        /// Explicit source file; defaults to `--file`, then
        /// `<cwd>/src/main.rs` or `<cwd>/main.rs` when present.
        source: Option<PathBuf>,
        /// Language name/pattern resolved on the live submit form;
        /// inferred from the source extension when omitted (`rust`
        /// fallback).
        #[arg(long, value_name = "LANG")]
        language: Option<String>,
        /// Task screen name; derived from the workspace when omitted.
        #[arg(long)]
        problem: Option<String>,
        /// Copy the exact payload bytes to the clipboard.
        #[arg(long)]
        copy: bool,
    },
    /// Evaluate the submission policy for the resolved source without
    /// sending: policy form, required-test condition, arm state, and
    /// the gate decision with stop reasons (§7, I-22).
    Evaluate {
        /// Explicit source file; defaults to `--file`, then
        /// `<cwd>/src/main.rs` or `<cwd>/main.rs` when present.
        source: Option<PathBuf>,
        /// Language name/pattern resolved on the live submit form;
        /// inferred from the source extension when omitted (`rust`
        /// fallback).
        #[arg(long, value_name = "LANG")]
        language: Option<String>,
        /// Task screen name; derived from the workspace when omitted.
        #[arg(long)]
        problem: Option<String>,
    },
    /// Submit the resolved source through the submission pipeline.
    Send {
        /// Explicit source file; defaults to `--file`, then
        /// `<cwd>/src/main.rs` or `<cwd>/main.rs` when present.
        source: Option<PathBuf>,
        /// Language name/pattern resolved on the live submit form;
        /// inferred from the source extension when omitted (`rust`
        /// fallback).
        #[arg(long, value_name = "LANG")]
        language: Option<String>,
        /// Task screen name; derived from the workspace when omitted.
        #[arg(long)]
        problem: Option<String>,
        /// Confirm the exception once when the required-test/resource
        /// condition is unmet (§7.1 form (c)). Without it, `send`
        /// refuses and points at `ac submit evaluate`.
        #[arg(long)]
        confirm_override: bool,
        /// Block until the submission reaches a terminal state
        /// (`final`/`not_accepted`).
        #[arg(long)]
        watch: bool,
    },
    /// Show submission status; advances tracking/reconciliation one step.
    Status {
        /// Submission id; defaults to the session's latest submission.
        id: Option<String>,
        /// Poll until the submission reaches a terminal state
        /// (`final`/`not_accepted`).
        #[arg(long)]
        watch: bool,
    },
    /// List submissions of the resolved session.
    List,
}

#[derive(Subcommand)]
enum ResultsCommand {
    /// List results of the resolved session.
    List,
    /// Show one result record.
    Show {
        /// Result/submission id.
        id: String,
    },
}

#[derive(Subcommand)]
enum AuthCommand {
    /// Sign in through `AtCoder`'s official browser login page.
    Login(LoginArgs),
    /// Import a `REVEL_SESSION` cookie obtained from a logged-in
    /// browser session; verified against `GET /settings` before it is
    /// stored. Hidden advanced/fixture path (ADR-0019): never shown in
    /// help, errors, or timeouts; `ac login` is the only normal flow.
    #[command(hide = true)]
    Import,
    /// Report the stored flag, last-known state, live `/settings`
    /// liveness, expiry hint, and account handle.
    Status,
    /// Remove the stored session credential.
    Logout,
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Report daemon reachability and session count without spawning it.
    Status,
    /// Stop the running daemon (SIGTERM, SIGKILL as last resort).
    Stop,
    /// Stop the daemon, then spawn a fresh one from this binary.
    Restart,
}

/// Target-resolution hints shared by every command that operates on a
/// session subject.
struct Hints {
    session: Option<SessionId>,
    cwd: PathBuf,
    editing_file: Option<PathBuf>,
}

impl Hints {
    fn from_cli(cli: &Cli) -> Result<Self, CommandError> {
        let cwd = std::env::current_dir()
            .map_err(|err| CommandError::failure(format!("cannot read cwd: {err}")))?;
        // Canonicalize so the hint matches the daemon's canonicalized
        // workspace roots; not-yet-created files keep their missing tail.
        let editing_file = cli.file.as_deref().map(ac_session::paths::canonicalize);
        Ok(Self {
            session: cli.session.clone(),
            cwd,
            editing_file,
        })
    }

    fn target_request(&self) -> TargetRequest {
        TargetRequest {
            session: self.session.clone(),
            cwd: Some(self.cwd.clone()),
            editing_file: self.editing_file.clone(),
        }
    }

    fn submit_request(&self, source: Option<PathBuf>) -> SubmitRequest {
        SubmitRequest {
            session: self.session.clone(),
            source,
            cwd: Some(self.cwd.clone()),
            editing_file: self.editing_file.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Problem-first target resolution. Positional contest/problem forms are
// parsed in `problem_target`; this layer maps them to exactly one open
// session and workspace entry. It never falls back across contests: a
// qualified `abc486 c` operation either selects an `abc486` session that
// contains `c` or fails with an explicit error.
// ---------------------------------------------------------------------------

/// Daemon-resolved backing of a [`ProblemContext`]: a session workspace
/// target, or a sessionless work unit reached through the
/// `work_unit.resolve` fallback when `session.resolve` finds nothing
/// (#579).
enum ProblemTarget {
    /// `session.resolve` result plus the session record.
    Session {
        /// Resolved session target.
        target: ResolvedTarget,
        /// Session document fetched via `session.get`.
        session: Box<ContestSession>,
    },
    /// `work_unit.resolve` result; the `session` inside stays `None`
    /// for fully local units — never a fabricated id (#504).
    Unit {
        /// Binding-first unit target.
        unit: Box<ac_session::resolve::ResolvedUnitTarget>,
    },
}

struct ProblemContext {
    target: ProblemTarget,
    problem_selector: Option<String>,
    problem_key: Option<String>,
    /// Unit package root (`<ws>/<dir>` for legacy units, the shared
    /// workspace root for single-package units, #522; the unit
    /// directory itself for standalone units, #579).
    problem_dir: Option<PathBuf>,
    /// Resolved unit locations (#522); `None` when the workspace
    /// metadata does not map the selector to a directory.
    paths: Option<ac_services::unit_layout::UnitPaths>,
}

impl ProblemContext {
    fn workspace_root(&self) -> &std::path::Path {
        match &self.target {
            ProblemTarget::Session { session, .. } => &session.workspace_root,
            ProblemTarget::Unit { unit } => self
                .paths
                .as_ref()
                .map_or(unit.unit_root.as_path(), |paths| {
                    paths.workspace_root.as_path()
                }),
        }
    }

    /// Operation target handed to daemon problem-scoped methods:
    /// `OperationTarget::Session` or `OperationTarget::Unit` (#579).
    fn operation_target(&self) -> proto::OperationTarget {
        match &self.target {
            ProblemTarget::Session { target, .. } => {
                proto::OperationTarget::Session(target.clone())
            }
            ProblemTarget::Unit { unit } => proto::OperationTarget::Unit(unit.clone()),
        }
    }

    /// The sessionless work-unit target, when resolution fell back to
    /// `work_unit.resolve` (#579).
    fn unit(&self) -> Option<&ac_session::resolve::ResolvedUnitTarget> {
        match &self.target {
            ProblemTarget::Unit { unit } => Some(unit.as_ref()),
            ProblemTarget::Session { .. } => None,
        }
    }

    /// Session-resolved target for operations a work unit cannot serve;
    /// sessionless units get a usage error naming the unit instead of
    /// the resolution-time `NoMatchingSession` (#579).
    fn require_session_target(&self, operation: &str) -> Result<&ResolvedTarget, CommandError> {
        match &self.target {
            ProblemTarget::Session { target, .. } => Ok(target),
            ProblemTarget::Unit { unit } => Err(CommandError::usage(format!(
                "work unit `{}` is sessionless; `{operation}` requires a contest session",
                unit.binding.unit_id
            ))),
        }
    }

    /// Directory handed to the daemon as the resolution `cwd` hint:
    /// the unit root for legacy units, the `.ac/units/<unit>` record
    /// directory for single-package units whose shared root would be
    /// ambiguous (#522).
    fn cwd_hint(&self) -> Option<PathBuf> {
        self.paths.as_ref().map(|paths| match paths.layout {
            ac_services::unit_layout::UnitLayout::PerProblem => paths.unit_root.clone(),
            ac_services::unit_layout::UnitLayout::SinglePackage => paths.record_dir.clone(),
        })
    }

    fn source_file(&self) -> Option<PathBuf> {
        self.paths
            .as_ref()
            .map(|paths| paths.source.clone())
            .or_else(|| {
                self.problem_dir
                    .as_ref()
                    .map(|dir| dir.join("src").join("main.rs"))
            })
    }
}

fn reference_identity(args: &[String]) -> Result<String, CommandError> {
    use crate::problem_target::ProblemReference;
    let reference = crate::problem_target::parse_problem_args(args).map_err(CommandError::usage)?;
    Ok(match reference {
        ProblemReference::Context => "context:".to_owned(),
        ProblemReference::Local(selector) => {
            format!("local:{}", selector.to_ascii_lowercase())
        }
        ProblemReference::Qualified {
            contest,
            label,
            task,
        } => {
            format!(
                "qualified:{}:{}:{}",
                contest.to_ascii_lowercase(),
                label.to_ascii_lowercase(),
                task.to_ascii_lowercase()
            )
        }
    })
}

/// Merge positional problem-first arguments with the compatibility
/// `--problem` selector. Both forms may name the same reference, while
/// differing selectors are an explicit usage conflict rather than an
/// arbitrary precedence rule.
fn merged_problem_args(
    positional: &[String],
    legacy: Option<&String>,
) -> Result<Vec<String>, CommandError> {
    let Some(legacy) = legacy else {
        return Ok(positional.to_vec());
    };
    let legacy_args = vec![legacy.clone()];
    if positional.is_empty() {
        return Ok(legacy_args);
    }
    if reference_identity(positional)? != reference_identity(&legacy_args)? {
        return Err(CommandError::usage(
            "conflicting problem selectors: positional reference and --problem must name the same problem",
        ));
    }
    Ok(positional.to_vec())
}

/// Outcome of session-first target resolution: the `session.resolve`
/// document, or the `work_unit.resolve` fallback for sessionless local
/// units (#504/#579).
#[derive(Debug)]
enum SessionOrUnit {
    /// Session-resolved target.
    Session(ResolvedTarget),
    /// Binding-first work-unit target (boxed: the resolved document is
    /// much larger than the session variant).
    Unit(Box<ac_session::resolve::ResolvedUnitTarget>),
}

/// Session-first, unit-fallback resolution shared by the problem-first
/// context and [`resolve_operation_target`]: `session.resolve` keeps
/// every existing behavior; only when it fails does `work_unit.resolve`
/// see the same hints, so a sessionless local unit resolves
/// binding-first. When both fail the session error is reported — it is
/// the primary resolution path.
fn resolve_session_or_unit(
    call: impl Fn(&str, Value) -> Result<Value, CommandError>,
    request: Value,
) -> Result<SessionOrUnit, CommandError> {
    match call(proto::SESSION_RESOLVE, request.clone()) {
        Ok(value) => serde_json::from_value::<ResolvedTarget>(value)
            .map(SessionOrUnit::Session)
            .map_err(|err| CommandError::failure(format!("cannot decode target: {err}"))),
        Err(session_err) => match call(proto::WORK_UNIT_RESOLVE, request) {
            Ok(value) => serde_json::from_value::<ac_session::resolve::ResolvedUnitTarget>(value)
                .map(|unit| SessionOrUnit::Unit(Box::new(unit)))
                .map_err(|err| CommandError::failure(format!("cannot decode unit target: {err}"))),
            Err(_) => Err(session_err),
        },
    }
}

fn resolve_problem_context(
    cli: &Cli,
    positional: &[String],
) -> Result<ProblemContext, CommandError> {
    let reference =
        crate::problem_target::parse_problem_args(positional).map_err(CommandError::usage)?;
    let hints = Hints::from_cli(cli)?;
    // Qualified contest references (`abc486 c`, `abc486_c`, task URLs)
    // always name a session and never fall back to work units.
    if let Some(contest) = reference.contest() {
        let target = resolve_qualified_target(&hints, &reference, contest)?;
        return session_problem_context(target, reference.selector());
    }
    let request = serde_json::to_value(hints.target_request())
        .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;
    match resolve_session_or_unit(client::call, request)? {
        SessionOrUnit::Session(target) => session_problem_context(target, reference.selector()),
        SessionOrUnit::Unit(unit) => Ok(unit_problem_context(*unit, reference.selector())),
    }
}

/// `session.resolve` for a qualified contest reference: the explicit
/// session id plus the problem directory hint are fixed up front, and a
/// workspace that does not contain the selector is a usage error.
fn resolve_qualified_target(
    hints: &Hints,
    reference: &crate::problem_target::ProblemReference,
    contest: &str,
) -> Result<ResolvedTarget, CommandError> {
    let session = select_qualified_session(hints, reference, contest)?;
    let selector = reference.selector().ok_or_else(|| {
        CommandError::usage("qualified problem reference did not carry a problem")
    })?;
    let meta = crate::workspace::read_meta(&session.workspace_root);
    let entry = meta
        .as_ref()
        .and_then(|meta| crate::problem_target::workspace_entry(meta, &selector));
    let Some((_, dir)) = entry else {
        return Err(CommandError::usage(format!(
            "session `{}` for contest `{contest}` does not contain problem `{selector}`; run `ac get {contest} {selector}` or prepare the workspace first",
            session.id
        )));
    };
    let paths = ac_services::unit_layout::unit_paths(&session.workspace_root, &dir);
    let problem_dir = paths.as_ref().map_or_else(
        || session.workspace_root.join(&dir),
        |paths| paths.unit_root.clone(),
    );
    let request = TargetRequest {
        session: Some(session.id.clone()),
        cwd: Some(match &paths {
            Some(paths) if paths.layout == ac_services::unit_layout::UnitLayout::SinglePackage => {
                paths.record_dir.clone()
            }
            _ => problem_dir.clone(),
        }),
        editing_file: hints.editing_file.clone(),
    };
    let value = client::call(
        proto::SESSION_RESOLVE,
        serde_json::to_value(request)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    serde_json::from_value(value)
        .map_err(|err| CommandError::failure(format!("cannot decode resolved target: {err}")))
}

/// Builds the problem-first context for a `session.resolve` result:
/// fetches the session record and maps the selector onto the workspace
/// entry (#522 unit locations included).
fn session_problem_context(
    target: ResolvedTarget,
    selector: Option<String>,
) -> Result<ProblemContext, CommandError> {
    let session_value = client::call(proto::SESSION_GET, json!({ "id": target.session.as_str() }))?;
    let session: ContestSession = serde_json::from_value(session_value)
        .map_err(|err| CommandError::failure(format!("cannot decode session: {err}")))?;
    let root = session.workspace_root.clone();
    let meta = crate::workspace::read_meta(&root);
    let entry = if let Some(selector) = selector.as_deref() {
        meta.as_ref()
            .and_then(|meta| crate::problem_target::workspace_entry(meta, selector))
            .ok_or_else(|| {
                CommandError::usage(format!(
                    "unknown problem `{selector}` in workspace {}",
                    root.display()
                ))
            })
            .map(Some)?
    } else {
        infer_problem_entry(&root, meta.as_ref(), target.subject.as_deref())
    };
    let (problem_key, problem_dir, paths) =
        entry.as_ref().map_or((None, None, None), |(task, dir)| {
            let paths = ac_services::unit_layout::unit_paths(&root, dir);
            (
                Some(task.clone()),
                paths
                    .as_ref()
                    .map(|paths| paths.unit_root.clone())
                    .or_else(|| Some(root.join(dir))),
                paths,
            )
        });
    Ok(ProblemContext {
        target: ProblemTarget::Session {
            target,
            session: Box::new(session),
        },
        problem_selector: problem_key.clone().or(selector),
        problem_key,
        problem_dir,
        paths,
    })
}

/// Builds the problem-first context for a `work_unit.resolve` result
/// (#579): a unit is a single problem, so there is no workspace
/// selector inference — an explicit positional/`--problem` selector is
/// forwarded to the daemon, which validates it against the unit.
fn unit_problem_context(
    unit: ac_session::resolve::ResolvedUnitTarget,
    selector: Option<String>,
) -> ProblemContext {
    let paths = unit.unit_paths();
    let problem_key = unit.problem_ref().map(|problem| problem.task().to_owned());
    let problem_dir = Some(paths.unit_root.clone());
    ProblemContext {
        target: ProblemTarget::Unit {
            unit: Box::new(unit),
        },
        problem_selector: selector,
        problem_key,
        problem_dir,
        paths: Some(paths),
    }
}

fn select_qualified_session(
    hints: &Hints,
    reference: &crate::problem_target::ProblemReference,
    contest: &str,
) -> Result<ContestSession, CommandError> {
    let value = client::call(proto::SESSION_LIST, Value::Null)?;
    let list: SessionList = serde_json::from_value(value)
        .map_err(|err| CommandError::failure(format!("cannot decode session list: {err}")))?;
    pick_qualified_session(list.sessions, hints, reference, contest)
}

/// Candidate narrowing behind [`select_qualified_session`], split from
/// the `session.list` fetch so phase-selection rules stay unit-testable.
///
/// Open sessions always win. When none matches, `Finished` sessions
/// stay eligible: an ended contest is the end of official
/// participation, not of problem access (problem-first §3, P03), so
/// `ac test abc486 a` keeps working for past contests. `Abandoned`
/// sessions are never auto-selected — they were superseded or
/// cancelled, and quietly reviving one would shadow its replacement.
#[allow(clippy::too_many_lines)] // Candidate narrowing and conflict checks form one security-critical selection narrative.
fn pick_qualified_session(
    sessions: Vec<ContestSession>,
    hints: &Hints,
    reference: &crate::problem_target::ProblemReference,
    contest: &str,
) -> Result<ContestSession, CommandError> {
    let selector = reference.selector();
    if let Some(file) = &hints.editing_file {
        for session in &sessions {
            let root = ac_session::paths::canonicalize(&session.workspace_root);
            if file.starts_with(&root)
                && session
                    .contest
                    .as_ref()
                    .is_none_or(|binding| binding.slug != contest)
            {
                return Err(CommandError::usage(format!(
                    "--file `{}` belongs to a different contest workspace than `{contest}`",
                    file.display()
                )));
            }
        }
    }
    let matches = |session: &ContestSession| {
        session
            .contest
            .as_ref()
            .is_some_and(|binding| binding.slug == contest)
            && selector.as_deref().is_none_or(|selector| {
                crate::workspace::read_meta(&session.workspace_root)
                    .as_ref()
                    .and_then(|meta| crate::problem_target::workspace_entry(meta, selector))
                    .is_some()
            })
    };
    let (open, ended): (Vec<ContestSession>, Vec<ContestSession>) = sessions
        .into_iter()
        .filter(matches)
        .partition(|session| session.phase.is_open());
    let mut candidates: Vec<ContestSession> = if open.is_empty() {
        ended
            .into_iter()
            .filter(|session| session.phase == SessionPhase::Finished)
            .collect()
    } else {
        open
    };
    if candidates.is_empty() {
        return Err(CommandError::usage(format!(
            "no session for `{contest}` contains the requested problem (ended contests stay eligible); run `ac get {contest} {}` or `ac join {contest}` first",
            reference.label().unwrap_or("<problem>")
        )));
    }
    if candidates.len() > 1 {
        let cwd = ac_session::paths::canonicalize(&hints.cwd);
        let inside = candidates
            .iter()
            .filter(|session| {
                cwd.starts_with(ac_session::paths::canonicalize(&session.workspace_root))
            })
            .cloned()
            .collect::<Vec<_>>();
        if !inside.is_empty() {
            candidates = inside;
        }
    }
    if candidates.len() != 1 {
        let detail = candidates
            .iter()
            .map(|session| format!("{} ({})", session.id, session.workspace_root.display()))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(CommandError::usage(format!(
            "ambiguous `{contest}` sessions: {detail}; use --session"
        )));
    }
    let mut session = candidates.remove(0);
    if let Some(explicit) = &hints.session {
        if explicit != &session.id {
            return Err(CommandError::usage(format!(
                "--session `{explicit}` does not match contest `{contest}` problem resolution (`{}`)",
                session.id
            )));
        }
    }
    session.workspace_root = ac_session::paths::canonicalize(&session.workspace_root);
    if let Some(file) = &hints.editing_file {
        let meta = crate::workspace::read_meta(&session.workspace_root);
        if let Some((file_task, _)) =
            infer_problem_entry(&session.workspace_root, meta.as_ref(), Some(file))
        {
            if let Some(selector) = reference.selector() {
                let selected = meta
                    .as_ref()
                    .and_then(|meta| crate::problem_target::workspace_entry(meta, &selector))
                    .map(|(task, _)| task);
                if selected.as_ref() != Some(&file_task) {
                    return Err(CommandError::usage(format!(
                        "--file `{}` belongs to `{file_task}`, which conflicts with the explicit problem `{selector}`",
                        file.display()
                    )));
                }
            }
        }
    }
    Ok(session)
}

fn infer_problem_entry(
    root: &std::path::Path,
    meta: Option<&crate::workspace::WorkspaceMeta>,
    subject: Option<&std::path::Path>,
) -> Option<(String, String)> {
    let meta = meta?;
    if let Some(subject) = subject {
        let subject = ac_session::paths::canonicalize(subject);
        if let Ok(relative) = subject.strip_prefix(ac_session::paths::canonicalize(root)) {
            if let Some(first) = relative.components().next() {
                let dir = first.as_os_str().to_string_lossy();
                if let Some((task, dir)) = meta
                    .tasks
                    .iter()
                    .find(|(_, mapped)| mapped.as_str() == dir)
                    .map(|(task, mapped)| (task.clone(), mapped.clone()))
                {
                    return Some((task, dir));
                }
            }
        }
    }
    if meta.tasks.len() == 1 {
        return meta
            .tasks
            .iter()
            .next()
            .map(|(task, dir)| (task.clone(), dir.clone()));
    }
    None
}

fn require_problem_context(context: &ProblemContext, operation: &str) -> Result<(), CommandError> {
    if context.problem_dir.is_some() {
        return Ok(());
    }
    Err(CommandError::usage(format!(
        "cannot determine the problem for `{operation}`; pass a problem label or run inside a problem directory"
    )))
}

fn prepare_context_problem(
    context: &ProblemContext,
    refresh: bool,
) -> Option<crate::auto_prepare::AutomationReport> {
    // Statement-derived preparation (samples/spec/cases) is
    // session-scoped; sessionless units skip it entirely — the
    // daemon-side save watcher owns unit automation (#579).
    let ProblemTarget::Session { target, .. } = &context.target else {
        return None;
    };
    let (Some(key), Some(paths)) = (&context.problem_key, &context.paths) else {
        return None;
    };
    match crate::auto_prepare::prepare_problem(&crate::auto_prepare::PrepareProblem {
        target,
        problem_key: key,
        problem_selector: context.problem_selector.clone(),
        workspace_root: context.workspace_root(),
        paths,
        refresh,
    }) {
        Ok(report) => Some(report),
        Err(err) => Some(crate::auto_prepare::AutomationReport {
            problem: key.clone(),
            statement_hash: None,
            source_hash: None,
            analysis_run: None,
            analysis_state: None,
            steps: vec![crate::auto_prepare::AutomationStep {
                step: "orchestration",
                status: "failed".to_owned(),
                detail: Some(err.to_string()),
            }],
        }),
    }
}

fn automation_json(report: Option<&crate::auto_prepare::AutomationReport>) -> Value {
    report.map_or(Value::Null, |report| {
        serde_json::to_value(report).unwrap_or(Value::Null)
    })
}

fn render_automation(report: Option<&crate::auto_prepare::AutomationReport>) {
    let Some(report) = report else {
        return;
    };
    let steps = report
        .steps
        .iter()
        .map(|step| format!("{}={}", step.step, step.status))
        .collect::<Vec<_>>()
        .join(" ");
    println!("preparation  {steps}");
    for step in &report.steps {
        if step.status == "failed" {
            eprintln!(
                "preparation warning: {} failed: {}",
                step.step,
                step.detail.as_deref().unwrap_or("unknown error")
            );
        }
    }
}

fn emit_with_automation(
    output: Output,
    command: &str,
    value: &Value,
    automation: Option<&crate::auto_prepare::AutomationReport>,
    render: impl Fn(&Value),
) {
    if output == Output::Json {
        let combined = json!({
            command: value.clone(),
            "automation": automation_json(automation),
        });
        output::emit(output, &combined, |_| {});
    } else {
        render_automation(automation);
        output::emit(output, value, render);
    }
}

/// Bare-`ac` boot probe (problem-first §2): resolve the current
/// directory through the same session→unit chain the problem-first
/// commands use. Any resolution failure — or no context at all — means
/// the TUI opens Home, never an error screen.
#[cfg(unix)] // `crate::tui` exists only on the POSIX transport.
fn cwd_boot_target() -> Option<crate::tui::BootTarget> {
    let cwd = std::env::current_dir().ok()?;
    let request = serde_json::to_value(TargetRequest {
        session: None,
        cwd: Some(cwd),
        editing_file: None,
    })
    .ok()?;
    match resolve_session_or_unit(client::call, request).ok()? {
        SessionOrUnit::Session(target) => {
            // The workspace-inferred task label steers the TUI's
            // post-`problem.list` landing; a contest-root cwd leaves it
            // unset and the first problem opens.
            let problem = session_problem_context(target.clone(), None)
                .ok()
                .and_then(|context| context.problem_key.clone());
            Some(crate::tui::BootTarget::Session { target, problem })
        }
        SessionOrUnit::Unit(unit) => {
            let problem = unit
                .problem_ref()
                .map(|problem| problem.task().to_owned())
                .or_else(|| Some(unit.unit_name()));
            Some(crate::tui::BootTarget::Unit {
                target: unit,
                problem,
            })
        }
    }
}

/// Entry point; maps the parsed command onto a [`RunResult`].
pub fn run() -> std::process::ExitCode {
    if std::env::args_os().len() == 1 {
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            #[cfg(unix)]
            return client::finish(crate::tui::run_with_boot(cwd_boot_target()));

            #[cfg(not(unix))]
            {
                use std::io::Write;
                let _ = writeln!(
                    std::io::stderr(),
                    "The interactive interface is not available on this platform. Run `ac --help` for commands."
                );
                return std::process::ExitCode::from(EXIT_UNAVAILABLE);
            }
        }

        let mut command = Cli::command();
        let _ = command.print_help();
        println!();
        return std::process::ExitCode::SUCCESS;
    }

    let cli = Cli::parse();
    if let Some(project) = cli.project.clone() {
        ac_services::paths::set_project_override(Some(project));
    }
    let output = if cli.json {
        Output::Json
    } else {
        Output::Human
    };
    client::finish(dispatch(&cli, output))
}

fn dispatch(cli: &Cli, output: Output) -> RunResult {
    use std::io::IsTerminal;

    let Some(command) = &cli.command else {
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            #[cfg(unix)]
            {
                return crate::tui::run_with_boot(cwd_boot_target());
            }
            #[cfg(not(unix))]
            {
                return Err(CommandError::failure(
                    "the TUI requires the POSIX daemon transport (ADR-0006)",
                ));
            }
        }
        let mut command = Cli::command();
        command
            .print_help()
            .map_err(|err| CommandError::failure(format!("cannot render help: {err}")))?;
        println!();
        return Ok(());
    };
    match command {
        Commands::Login(args) => browser_login_command(output, args),
        Commands::Get(args) => problem_first_get(cli, output, args),
        Commands::Join(args) => problem_first_join(output, args),
        Commands::Test(args) => problem_first_test(cli, output, args),
        Commands::Run(args) => problem_first_run(cli, output, args),
        Commands::Show(args) => problem_first_show(cli, output, args),
        Commands::Edit(args) => problem_first_edit(cli, output, args),
        Commands::Status(args) => problem_first_status(cli, output, args),
        Commands::Cases(args) => problem_first_cases(cli, output, args),
        Commands::Session { command } => session_command(command, cli, output),
        Commands::Contest { command } => contest_command(command, output),
        Commands::Problem { command } => problem_command(command, cli, output),
        Commands::Algorithm { command } => algorithm_command(command, cli, output),
        Commands::Heuristic { command } => heuristic_command(command, cli, output),
        Commands::Submit { command, shortcut } => match command {
            Some(command) => submit_command(command, cli, output),
            None => problem_first_submit(cli, output, shortcut),
        },
        Commands::Results { command } => results_command(command, cli, output),
        Commands::Analyze { command, shortcut } => match command {
            Some(command) => analyze_command(command, cli, output),
            None => problem_first_analyze(cli, output, shortcut),
        },
        Commands::Auth { command } => auth_command(command, output),
        #[cfg(unix)]
        Commands::Tui => crate::tui::run(),
        #[cfg(not(unix))]
        Commands::Tui => Err(CommandError::failure(
            "the TUI requires the POSIX daemon transport (ADR-0006)",
        )),
        Commands::Project { command } => project_command(command, cli, output),
        Commands::Doctor => {
            crate::doctor::run(output);
            Ok(())
        }
        Commands::Daemon { command } => daemon_command(command.as_ref(), output),
        Commands::Completions { shell } => {
            use std::io::Write;
            // Buffer first: clap_complete panics on write errors, and a
            // closed downstream (`ac completions zsh | head`) must not
            // take the process down with a panic.
            let mut cmd = Cli::command();
            let mut buf = Vec::new();
            clap_complete::generate(*shell, &mut cmd, "ac", &mut buf);
            let _ = std::io::stdout().write_all(&buf);
            Ok(())
        }
    }
}

fn browser_login_command(output: Output, args: &LoginArgs) -> RunResult {
    if let Some(dir) = &args.export_extension {
        let written = crate::browser::auth::export_extension(dir)?;
        let value = json!({
            "extension_dir": dir,
            "files": written.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>(),
        });
        output::emit(output, &value, |value| {
            println!(
                "wrote the 'ac AtCoder session bridge' extension to {}",
                value["extension_dir"].as_str().unwrap_or_default()
            );
            println!(
                "next: open chrome://extensions (or your browser's extension page), enable Developer mode, choose 'Load unpacked', and select that directory"
            );
        });
        return Ok(());
    }
    if args.print_userscript {
        let value = json!({ "userscript": crate::browser::auth::LOGIN_USERSCRIPT });
        output::emit(output, &value, |value| {
            let script = value["userscript"].as_str().unwrap_or_default();
            print!("{script}");
            if !script.ends_with('\n') {
                println!();
            }
        });
        return Ok(());
    }
    // A valid stored session is already the end state of sign-in. Do not
    // open a browser merely to re-prove it; the status payload still comes
    // from the daemon's live `/settings` verification.
    if let Ok(status) = client::call(proto::AUTH_STATUS, Value::Null) {
        if status["state"].as_str() == Some("authenticated") {
            output::emit(output, &status, render_auth_report);
            return Ok(());
        }
    }
    let setup = crate::browser::auth::prepare_login()?;
    for line in setup.instruction_lines() {
        eprintln!("{line}");
    }
    let mut on_event = |event: crate::browser::auth::BridgeEvent| match event {
        crate::browser::auth::BridgeEvent::ExtensionPaired => {
            eprintln!("browser extension connected — finish signing in on atcoder.jp");
        }
        crate::browser::auth::BridgeEvent::SetupReminder => {
            eprintln!(
                "browser extension not detected — complete the setup steps above, reload the AtCoder tab, then rerun `ac login`"
            );
        }
    };
    let value = crate::browser::auth::login_session(
        &setup,
        args.timeout_secs.map(std::time::Duration::from_secs),
        crate::auth::import_cookie_candidate,
        true,
        &mut on_event,
    )?;
    output::emit(output, &value, render_auth_report);
    Ok(())
}

// ---------------------------------------------------------------------------
// Problem-first commands (競技UX v2). These commands are thin orchestration
// over the daemon contracts above; they add positional target resolution,
// automatic preparation, and the interactive submit confirmation boundary.
// ---------------------------------------------------------------------------

fn problem_first_join(output: Output, args: &JoinShortcutArgs) -> RunResult {
    let slug = contest_slug_arg(&args.contest)?;
    let workspace = match &args.workspace {
        Some(path) => std::path::absolute(path)
            .map_err(|err| CommandError::usage(format!("cannot resolve --workspace: {err}")))?,
        None => std::env::current_dir()
            .map_err(|err| CommandError::failure(format!("cannot read cwd: {err}")))?
            .join(&slug),
    };
    let params = proto::ContestJoinParams {
        slug,
        id: None,
        kind: args.kind.map(CompetitionKind::from),
        participation: Some(args.participation.into()),
        division: None,
        workspace: Some(workspace),
        account: args.account.clone(),
    };
    let value = client::call(
        proto::CONTEST_JOIN,
        serde_json::to_value(&params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    output::emit(output, &value, render_join_result);
    Ok(())
}

#[allow(clippy::too_many_lines)] // Idempotent adoption, preparation, and first-use guidance are one user-visible operation.
fn problem_first_get(cli: &Cli, output: Output, args: &GetShortcutArgs) -> RunResult {
    let reference = crate::problem_target::parse_problem_args(&args.problem.reference)
        .map_err(CommandError::usage)?;
    let crate::problem_target::ProblemReference::Qualified {
        contest,
        label,
        task,
    } = reference
    else {
        return Err(CommandError::usage(
            "ac get requires a contest-qualified problem: `ac get abc486 c`, `abc486_c`, or a task URL",
        ));
    };
    let workspace = if args.here {
        std::env::current_dir()
            .map_err(|err| CommandError::failure(format!("cannot read cwd: {err}")))?
    } else {
        match &args.workspace {
            Some(path) => std::path::absolute(path)
                .map_err(|err| CommandError::usage(format!("cannot resolve --workspace: {err}")))?,
            None => std::env::current_dir()
                .map_err(|err| CommandError::failure(format!("cannot read cwd: {err}")))?
                .join(&task),
        }
    };
    std::fs::create_dir_all(&workspace).map_err(|err| {
        CommandError::failure(format!("cannot create {}: {err}", workspace.display()))
    })?;
    let workspace = ac_session::paths::canonicalize(&workspace);
    let kind = if contest.starts_with("ahc") {
        CompetitionKind::Heuristic
    } else {
        CompetitionKind::Algorithm
    };

    // Reuse any live binding for this workspace — open or finished
    // (problem-first §3: an ended contest keeps its workspace usable).
    // Only `Abandoned` sessions are skipped; they were superseded and a
    // fresh session must not collide with them in target resolution.
    let existing = client::call(proto::SESSION_LIST, Value::Null)
        .ok()
        .and_then(|value| serde_json::from_value::<SessionList>(value).ok())
        .and_then(|list| {
            list.sessions.into_iter().find(|session| {
                session.phase != SessionPhase::Abandoned
                    && session
                        .contest
                        .as_ref()
                        .is_some_and(|binding| binding.slug == contest)
                    && ac_session::paths::canonicalize(&session.workspace_root) == workspace
            })
        });
    let (session_id, needs_prepare) = if let Some(session) = existing {
        let needs_prepare = session.phase.is_open();
        if !needs_prepare {
            // An ended session cannot gain new problems through
            // `session.prepare`; reuse it only when the workspace
            // already maps the requested label.
            let prepared_problem = crate::workspace::read_meta(&workspace).is_some_and(|meta| {
                crate::problem_target::workspace_entry(&meta, &label).is_some()
            });
            if !prepared_problem {
                return Err(CommandError::usage(format!(
                    "ended workspace {} does not contain `{label}` and ended sessions cannot prepare new problems; run `ac join {contest}` or `ac get` into a fresh workspace",
                    workspace.display()
                )));
            }
        }
        (session.id, needs_prepare)
    } else {
        let params = proto::CreateSessionParams {
            id: None,
            kind,
            workspace_root: workspace.clone(),
            contest: Some(contest.clone()),
            participation: Some(Participation::Practice),
            account: None,
        };
        let value = client::call(
            proto::SESSION_CREATE,
            serde_json::to_value(&params)
                .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
        )?;
        (
            SessionId::new(
                value["id"]
                    .as_str()
                    .ok_or_else(|| CommandError::failure("daemon returned no session id"))?,
            ),
            true,
        )
    };
    // `session.prepare` is a lifecycle transition; a finished session
    // rejects it, and its problems are already prepared anyway.
    let prepared = if needs_prepare {
        let prepare = proto::SessionPrepareParams {
            id: session_id.clone(),
            problems: Some(vec![label.clone()]),
        };
        client::call(
            proto::SESSION_PREPARE,
            serde_json::to_value(&prepare)
                .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
        )?
    } else {
        let session = client::call(proto::SESSION_GET, json!({ "id": session_id }))?;
        json!({
            "session": session,
            "workspace": { "root": workspace },
        })
    };

    let positional = vec![contest.clone(), label.clone()];
    let context = resolve_problem_context(cli, &positional)?;
    let automation = prepare_context_problem(&context, args.refresh);
    let value = json!({
        "session": prepared["session"].clone(),
        "workspace": prepared["workspace"].clone(),
        "problem": task,
    });
    emit_with_automation(output, "get", &value, automation.as_ref(), |value| {
        println!(
            "prepared {} in {}",
            value["problem"].as_str().unwrap_or("?"),
            value["workspace"]["root"].as_str().unwrap_or("?")
        );
        println!(
            "next: cd {} && ac test",
            context.problem_dir.as_ref().map_or_else(
                || "<workspace>".to_owned(),
                |path| path.display().to_string()
            )
        );
    });
    Ok(())
}

/// Unique id binding one `ac test` invocation to its daemon run
/// (#529); the same value rides `algorithm.test` and
/// `algorithm.test.state`/`cancel` polling.
fn new_test_request_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    format!("req-{nanos:x}-{:x}", std::process::id())
}

/// #527: `algorithm.test` blocks until the daemon run reaches a
/// terminal phase — a cargo build can sit on the target-dir lock for
/// minutes while the client prints nothing. Drive the call on a worker
/// thread and poll `algorithm.test.state` so the user sees the accepted
/// target, the live stage, and elapsed time. SIGINT/SIGTERM cancels a
/// run this invocation owns and merely detaches from a shared
/// (dedup-attached) run. Progress goes to stderr; stdout/JSON stays
/// clean.
#[cfg(unix)]
#[allow(clippy::too_many_lines)] // Submit, poll, and interrupt form one tracked-call narrative.
fn call_algorithm_test_tracked(
    output: Output,
    params: &proto::AlgorithmTestParams,
    label: &str,
    finish: impl Fn(Output, &Value),
) -> RunResult {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let state_params = proto::AlgorithmTestStateParams {
        target: params.target.clone(),
        problem: params.problem.clone(),
        request_id: params.request_id.clone(),
    };
    let state_json = serde_json::to_value(&state_params)
        .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;

    // Snapshot the generation-matched run before submitting: when the
    // request dedup-attaches to a run that already exists, Ctrl-C must
    // detach instead of cancelling work this invocation does not own.
    let preexisting_run = client::call(proto::ALGORITHM_TEST_STATE, state_json.clone())
        .ok()
        .and_then(|state| {
            state
                .pointer("/run/run")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });

    if output == Output::Human {
        eprintln!("test {label}: accepted");
    }

    let (tx, rx) = mpsc::channel();
    {
        let params_json = serde_json::to_value(params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;
        std::thread::spawn(move || {
            let _ = tx.send(client::call(proto::ALGORITHM_TEST, params_json));
        });
    }

    let cancel = Arc::new(AtomicBool::new(false));
    {
        let flag = Arc::clone(&cancel);
        let _ = signal_hook::flag::register(signal_hook::consts::SIGINT, flag);
        let flag = Arc::clone(&cancel);
        let _ = signal_hook::flag::register(signal_hook::consts::SIGTERM, flag);
    }

    let poll_client = client::connect().ok();
    // First post-submit run id that differs from the pre-submit one is
    // the run this invocation owns; later generation flips (a save
    // mid-run) must not retarget the cancel at watcher work.
    let mut owned_run: Option<String> = None;
    let mut observed_run: Option<String> = None;
    let mut observed_active = false;
    let mut last_line = String::new();
    let started = Instant::now();
    let mut last_print = started
        .checked_sub(Duration::from_secs(60))
        .unwrap_or(started);
    let mut poll_at = Instant::now();

    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(result) => {
                let value = result?;
                finish(output, &value);
                return Ok(());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(CommandError::failure("test worker terminated unexpectedly"));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        if cancel.load(Ordering::Relaxed) {
            return interrupt_algorithm_test(label, owned_run, observed_run, observed_active);
        }

        if Instant::now() < poll_at {
            continue;
        }
        poll_at = Instant::now() + Duration::from_secs(1);
        let Some(client) = &poll_client else {
            if last_print.elapsed() >= Duration::from_secs(20) {
                eprintln!("test {label}: waiting ({}s)", started.elapsed().as_secs());
                last_print = Instant::now();
            }
            continue;
        };
        let Ok(state) = client.call(proto::ALGORITHM_TEST_STATE, state_json.clone()) else {
            continue;
        };
        let run = state.get("run");
        let run_id = run
            .and_then(|run| run.get("run"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let run_active = run
            .and_then(|run| run.get("status"))
            .and_then(Value::as_str)
            == Some("running");
        if let Some(id) = run_id {
            if owned_run.is_none() && Some(id.as_str()) != preexisting_run.as_deref() {
                owned_run = Some(id.clone());
            }
            observed_run = Some(id);
            observed_active = run_active;
        } else {
            observed_active = false;
        }
        let (stage_name, elapsed) = if run_active {
            let stage_name = run
                .and_then(|run| run.get("stage"))
                .and_then(Value::as_str)
                .unwrap_or("running");
            let elapsed = run
                .and_then(|run| run.get("elapsed_ms"))
                .and_then(Value::as_u64)
                .map_or_else(|| started.elapsed().as_secs(), |ms| ms / 1000);
            (stage_name.to_owned(), elapsed)
        } else {
            ("waiting".to_owned(), started.elapsed().as_secs())
        };
        let line = format!("test {label}: {stage_name} ({elapsed}s)");
        if line != last_line || last_print.elapsed() >= Duration::from_secs(20) {
            eprintln!("{line}");
            last_line = line;
            last_print = Instant::now();
        }
    }
}

/// Ctrl-C/SIGTERM path for [`call_algorithm_test_tracked`]: cancels the
/// run when this invocation created it, detaches when the run predates
/// the request (dedup attach to watcher or another client's work).
/// Exits 130 directly — the daemon call cannot be interrupted
/// mid-flight, and a bounded async cancel keeps a wedged daemon from
/// stalling the interrupt itself.
#[cfg(unix)]
fn interrupt_algorithm_test(
    label: &str,
    owned_run: Option<String>,
    observed_run: Option<String>,
    observed_active: bool,
) -> RunResult {
    use std::time::Duration;

    if let Some(run) = owned_run {
        std::thread::spawn(move || {
            if let Ok(client) = client::connect() {
                let _ = client.call(proto::ALGORITHM_TEST_CANCEL, json!({ "run": run }));
                client.close();
            }
        });
        std::thread::sleep(Duration::from_millis(300));
        eprintln!("test {label}: cancelled");
    } else if observed_active {
        if let Some(run) = observed_run {
            eprintln!("test {label}: detached (run {run} continues)");
        } else {
            eprintln!("test {label}: interrupted");
        }
    } else {
        eprintln!("test {label}: interrupted");
    }
    std::process::exit(130);
}

/// Competition domain of a resolved problem context: the session's
/// kind, or the unit binding's kind for sessionless units.
fn context_kind(context: &ProblemContext) -> CompetitionKind {
    match &context.target {
        ProblemTarget::Session { target, .. } => target.kind,
        ProblemTarget::Unit { unit } => unit.kind,
    }
}

/// `ac test` for heuristic-kind problems (problem-first §7): routes to
/// the existing experiment evaluation path — the same target
/// resolution picks the session, the single visible experiment is
/// used, and the eval runs to a terminal state like
/// `ac heuristic eval --wait`. Algorithm-only flags are rejected
/// rather than silently ignored.
fn problem_first_test_heuristic(
    output: Output,
    args: &TestShortcutArgs,
    context: &ProblemContext,
) -> RunResult {
    let test = &args.test;
    let common = &test.common;
    let unsupported = [
        (!test.cases.is_empty()).then_some("--case"),
        common.stdin.is_some().then_some("--stdin"),
        common.stdin_file.is_some().then_some("--stdin-file"),
        common.no_samples.then_some("--no-samples"),
        test.comparator.is_some().then_some("--comparator"),
        test.epsilon.is_some().then_some("--epsilon"),
        common.release.then_some("--release"),
        common.language.is_some().then_some("--language"),
        common.profile.is_some().then_some("--profile"),
        common.timeout.is_some().then_some("--timeout"),
        common.memory_bytes.is_some().then_some("--memory-bytes"),
        (args.full || args.stress || args.offline).then_some("--full/--stress/--offline"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    if !unsupported.is_empty() {
        return Err(CommandError::usage(format!(
            "heuristic problems evaluate through the experiment path; these algorithm-only flags do not apply: {}",
            unsupported.join(", ")
        )));
    }
    let session = context.require_session_target("test")?.session.clone();
    let experiment = resolve_context_experiment(&session)?;
    let params = proto::HeuristicEvalParams {
        experiment,
        holdout: false,
        candidates: Vec::new(),
    };
    let value = client::call(
        proto::HEURISTIC_EVAL,
        serde_json::to_value(&params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    if value["status"].as_str() == Some("running") {
        if let Some(target) = value["target"].as_str() {
            let status = wait_for_eval(target)?;
            output::emit(output, &status, render_heuristic_eval_status);
            return Ok(());
        }
    }
    output::emit(output, &value, render_heuristic_eval);
    Ok(())
}

/// Experiment for `ac test` on a heuristic problem: the single
/// experiment visible from the resolved session. Zero or several are
/// usage errors naming the candidates — never a guess (problem-first
/// §7 allows a picker only when a choice is unavoidable).
fn resolve_context_experiment(session: &SessionId) -> Result<String, CommandError> {
    let params = proto::HeuristicExperimentsParams {
        session: Some(session.to_string()),
    };
    let value = client::call(
        proto::HEURISTIC_EXPERIMENTS,
        serde_json::to_value(&params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    let ids: Vec<String> = value["experiments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["id"].as_str().map(str::to_owned))
        .collect();
    match ids.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(CommandError::usage(
            "no experiments found for this problem; create one with `ac heuristic experiments define` or pass an experiment id",
        )),
        many => Err(CommandError::usage(format!(
            "multiple experiments visible; pass an id explicitly: {}",
            many.join(", ")
        ))),
    }
}

/// Outcome of an explicit `ac test --full|--stress` preparation step
/// (problem-first §5): the daemon report, or the error text when the
/// preparation itself failed. A failed preparation never blocks the
/// test — it is reported so a partial run cannot pass as `--full`.
struct CasePrep {
    /// `full` (published system cases) or `stress` (deterministic
    /// generation).
    mode: &'static str,
    /// Serialized daemon report, or `{"error": ...}` on failure.
    report: Value,
}

/// Runs the explicit case preparation behind `ac test --full|--stress`
/// (§5): one operation fetches/generates the cases and the following
/// test run picks them up through normal discovery. Session targets
/// only — sessionless units have no official statement or system-case
/// sources, and generation needs the contest statement.
fn prepare_test_cases(
    context: &ProblemContext,
    args: &TestShortcutArgs,
) -> Result<Option<CasePrep>, CommandError> {
    if !args.full && !args.stress {
        return Ok(None);
    }
    let ProblemTarget::Session { target, .. } = &context.target else {
        return Err(CommandError::usage(
            "`ac test --full/--stress` requires a contest-bound problem; work units have no official statement or system cases",
        ));
    };
    let problem = context
        .problem_selector
        .clone()
        .or_else(|| context.problem_key.clone());
    if args.full {
        let params = proto::ProblemSystemCasesParams {
            target: target.clone(),
            problem,
            all: false,
            link: None,
            path: None,
            refresh: args.refresh,
        };
        let report = client::call(
            proto::PROBLEM_SYSTEM_CASES,
            serde_json::to_value(&params)
                .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
        );
        return Ok(Some(CasePrep {
            mode: "full",
            report: report.unwrap_or_else(|err| json!({ "error": err.to_string() })),
        }));
    }
    let params = proto::AlgorithmCasesParams {
        target: target.clone(),
        problem,
        lang: None,
        materialize: true,
        seed: None,
        import_yaml: None,
        import_dir: None,
        all: false,
        from_spec: false,
    };
    let report = client::call(
        proto::ALGORITHM_CASES,
        serde_json::to_value(&params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    );
    Ok(Some(CasePrep {
        mode: "stress",
        report: report.unwrap_or_else(|err| json!({ "error": err.to_string() })),
    }))
}

/// Human-readable preparation line for `--full`/`--stress`: written
/// case counts, explicit `not_found`/`unsupported` reasons, and
/// failures as warnings — a partial `--full` never reads as success.
fn render_case_prep(prep: Option<&CasePrep>) {
    let Some(prep) = prep else {
        return;
    };
    if let Some(error) = prep.report["error"].as_str() {
        eprintln!("{} preparation failed: {error}", prep.mode);
        return;
    }
    match prep.mode {
        "full" => {
            let outcome = prep.report["problems"]
                .as_array()
                .and_then(|problems| problems.first());
            let Some(outcome) = outcome else {
                println!("system cases  no outcome reported");
                return;
            };
            if let Some(cases) = outcome["cases"].as_u64() {
                println!("system cases  fetched {cases} case pairs");
            } else if let Some(reason) = outcome["reason"].as_str() {
                println!("system cases  none published ({reason})");
            } else if let Some(error) = outcome["error"].as_str() {
                eprintln!("system cases failed: {error}");
            } else {
                println!("system cases  no outcome reported");
            }
        }
        "stress" => {
            if let Some(reason) = prep.report["unsupported"].as_str() {
                println!("case generation  unsupported: {reason}");
            } else {
                let cases = prep.report["cases"].as_array().map_or(0, Vec::len);
                println!("case generation  {cases} cases materialized");
            }
        }
        _ => {}
    }
}

/// `emit_with_automation` plus the `--full`/`--stress` preparation
/// report: JSON gains a `case_preparation` member, human output gains
/// one preparation line before the test report.
fn emit_test_with_prep(
    output: Output,
    value: &Value,
    automation: Option<&crate::auto_prepare::AutomationReport>,
    prep: Option<&CasePrep>,
    render: impl Fn(&Value),
) {
    if output == Output::Json {
        let mut combined = json!({
            "test": value.clone(),
            "automation": automation_json(automation),
        });
        if let Some(prep) = prep {
            combined["case_preparation"] = json!({
                "mode": prep.mode,
                "report": prep.report,
            });
        }
        output::emit(output, &combined, |_| {});
    } else {
        render_automation(automation);
        render_case_prep(prep);
        output::emit(output, value, render);
    }
}

fn problem_first_test(cli: &Cli, output: Output, args: &TestShortcutArgs) -> RunResult {
    let context = resolve_problem_context(
        cli,
        &merged_problem_args(&args.problem.reference, args.test.common.problem.as_ref())?,
    )?;
    require_problem_context(&context, "test")?;
    // §7: heuristic problems route to the experiment evaluation path;
    // the algorithm pipeline below is algorithm-kind only.
    if context_kind(&context) == CompetitionKind::Heuristic {
        return problem_first_test_heuristic(output, args, &context);
    }
    let prep = prepare_test_cases(&context, args)?;
    // `--offline` forbids every network touch: skip statement-derived
    // preparation entirely and let the daemon skip its statement fetch.
    let automation = if args.offline {
        None
    } else {
        prepare_context_problem(&context, args.refresh)
    };
    let common = &args.test.common;
    let params = proto::AlgorithmTestParams {
        target: context.operation_target(),
        problem: context.problem_selector.clone(),
        cases: args.test.cases.clone(),
        samples: !common.no_samples,
        stdin: common.stdin.clone(),
        stdin_file: common.stdin_file.clone(),
        comparator: args.test.comparator,
        epsilon: args.test.epsilon,
        release: common.release,
        language: common.language.clone(),
        profile: common.profile.clone(),
        timeout_ms: common.timeout,
        memory_limit_bytes: common.memory_bytes,
        automatic: false,
        request_id: Some(new_test_request_id()),
        offline: args.offline,
    };
    #[cfg(unix)]
    {
        let label = params
            .problem
            .clone()
            .or_else(|| context.problem_key.clone())
            .unwrap_or_else(|| "target".to_owned());
        call_algorithm_test_tracked(output, &params, &label, |out, value| {
            emit_test_with_prep(
                out,
                value,
                automation.as_ref(),
                prep.as_ref(),
                render_test_report,
            );
        })
    }
    #[cfg(not(unix))]
    {
        let value = client::call(
            proto::ALGORITHM_TEST,
            serde_json::to_value(&params)
                .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
        )?;
        emit_test_with_prep(
            output,
            &value,
            automation.as_ref(),
            prep.as_ref(),
            render_test_report,
        );
        Ok(())
    }
}

fn problem_first_run(cli: &Cli, output: Output, args: &RunShortcutArgs) -> RunResult {
    let context = resolve_problem_context(
        cli,
        &merged_problem_args(&args.problem.reference, args.run.common.problem.as_ref())?,
    )?;
    require_problem_context(&context, "run")?;
    // §7: heuristic problems have no single-run mode — candidate
    // selection goes through `ac heuristic eval`, not `ac run`.
    if context_kind(&context) == CompetitionKind::Heuristic {
        return Err(CommandError::usage(
            "heuristic problems have no single-run mode; use `ac test` for the experiment evaluation or `ac heuristic eval` for details",
        ));
    }
    let automation = prepare_context_problem(&context, args.refresh);
    let common = &args.run.common;
    let params = proto::AlgorithmRunParams {
        target: context.operation_target(),
        problem: context.problem_selector.clone(),
        case: args.run.case.clone(),
        stdin: common.stdin.clone(),
        stdin_file: common.stdin_file.clone(),
        samples: !common.no_samples,
        comparator: None,
        release: common.release,
        language: common.language.clone(),
        profile: common.profile.clone(),
        timeout_ms: common.timeout,
        memory_limit_bytes: common.memory_bytes,
    };
    let value = client::call(
        proto::ALGORITHM_RUN,
        serde_json::to_value(&params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    emit_with_automation(
        output,
        "run",
        &value,
        automation.as_ref(),
        render_run_report,
    );
    Ok(())
}

fn problem_first_show(cli: &Cli, output: Output, args: &ShowShortcutArgs) -> RunResult {
    // `--browser` is the explicit spelling of the default human behavior;
    // `--json`/`--text` still select non-browser output.
    let _ = args.browser;
    let positional = merged_problem_args(&args.problem.reference, args.legacy_problem.as_ref())?;
    let reference =
        crate::problem_target::parse_problem_args(&positional).map_err(CommandError::usage)?;
    if output == Output::Json || args.text {
        return problem_first_show_statement(cli, output, args, &positional, &reference);
    }
    if let Some(problem) = reference.problem_ref() {
        let url = problem_url_with_lang(problem.contest(), problem.task(), args.lang.as_deref());
        return open_problem_url(output, &url, true);
    }
    let context = resolve_problem_context(cli, &positional)?;
    require_problem_context(&context, "show")?;
    let (contest_slug, task) = match &context.target {
        ProblemTarget::Session { target, .. } => (
            target.contest.clone().ok_or_else(|| {
                CommandError::usage("the resolved session is not bound to a contest")
            })?,
            context.problem_key.clone().ok_or_else(|| {
                CommandError::usage("cannot determine the official task for `ac show`")
            })?,
        ),
        ProblemTarget::Unit { unit } => {
            let problem = unit.problem_ref().ok_or_else(|| {
                CommandError::usage(format!(
                    "work unit `{}` has no official problem; `ac show` opens the AtCoder statement, so there is nothing to open for a local unit",
                    unit.binding.unit_id
                ))
            })?;
            (problem.contest().to_owned(), problem.task().to_owned())
        }
    };
    let url = problem_url_with_lang(&contest_slug, &task, args.lang.as_deref());
    open_problem_url(output, &url, false)
}

fn problem_first_show_statement(
    cli: &Cli,
    output: Output,
    args: &ShowShortcutArgs,
    positional: &[String],
    reference: &crate::problem_target::ProblemReference,
) -> RunResult {
    let context_result = resolve_problem_context(cli, positional);
    if let crate::problem_target::ProblemReference::Qualified { contest, label, .. } = reference {
        if context_result.is_err() {
            let params = proto::ProblemPublicParams {
                contest: contest.clone(),
                problem: label.clone(),
                lang: args.lang.clone(),
            };
            let value = client::call(
                proto::PROBLEM_PUBLIC_GET,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, |v| {
                render_problem(v, args.lang.as_deref());
            });
            return Ok(());
        }
    }

    let context = context_result?;
    require_problem_context(&context, "show")?;
    // A work unit is a single problem: an explicit selector is
    // forwarded for daemon-side validation, otherwise the unit name
    // selects it (#579).
    let problem = match &context.target {
        ProblemTarget::Session { .. } => context.problem_selector.clone().ok_or_else(|| {
            CommandError::usage(
                "cannot determine the problem; pass a label or run inside a problem directory",
            )
        })?,
        ProblemTarget::Unit { unit } => context
            .problem_selector
            .clone()
            .unwrap_or_else(|| unit.unit_name()),
    };
    let params = proto::ProblemParams {
        target: context.operation_target(),
        problem,
        lang: args.lang.clone(),
    };
    let value = problem_call(proto::PROBLEM_GET, &params)?;
    output::emit(output, &value, |v| {
        render_problem(v, args.lang.as_deref());
    });
    Ok(())
}

fn problem_url_with_lang(contest: &str, task: &str, lang: Option<&str>) -> String {
    let base = crate::problem::task_url(contest, task);
    match lang {
        Some(lang)
            if !lang.is_empty()
                && lang
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_')) =>
        {
            format!("{base}?lang={lang}")
        }
        _ => base,
    }
}

fn open_problem_url(output: Output, url: &str, public: bool) -> RunResult {
    crate::browser::auth::open_url(url)?;
    let mut value = json!({ "url": url, "opened": true });
    if public {
        value["public"] = json!(true);
    }
    output::emit(output, &value, |v| {
        println!("opened {}", v["url"].as_str().unwrap_or("?"));
    });
    Ok(())
}

fn problem_first_edit(cli: &Cli, output: Output, args: &EditShortcutArgs) -> RunResult {
    let context = resolve_problem_context(
        cli,
        &merged_problem_args(&args.problem.reference, args.legacy_problem.as_ref())?,
    )?;
    require_problem_context(&context, "edit")?;
    let file = context
        .source_file()
        .ok_or_else(|| CommandError::usage("cannot determine the problem source file"))?;
    if !file.exists() {
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                CommandError::failure(format!("cannot create {}: {err}", parent.display()))
            })?;
        }
        std::fs::write(&file, crate::workspace::RUST_MAIN_TEMPLATE).map_err(|err| {
            CommandError::failure(format!("cannot write {}: {err}", file.display()))
        })?;
    }
    let editor = open_in_editor(&file)?;
    let value = json!({ "file": file, "editor": editor });
    output::emit(output, &value, |value| {
        println!(
            "opened {} in {}",
            value["file"].as_str().unwrap_or("?"),
            value["editor"].as_str().unwrap_or("?")
        );
    });
    Ok(())
}

fn problem_first_cases(cli: &Cli, output: Output, args: &CasesShortcutArgs) -> RunResult {
    let context = resolve_problem_context(
        cli,
        &merged_problem_args(&args.problem.reference, args.legacy_problem.as_ref())?,
    )?;
    require_problem_context(&context, "cases")?;
    let case_root = context
        .paths
        .as_ref()
        .map(|paths| paths.case_root.clone())
        .expect("required problem paths");
    let cases = crate::testrun::discover_cases(&case_root)
        .map_err(|err| CommandError::failure(format!("cannot discover cases: {err}")))?;
    let rows = cases
        .iter()
        .map(|case| {
            let input = case_path(&case.input);
            json!({
                "name": case.name,
                "kind": format!("{:?}", case.kind).to_ascii_lowercase(),
                "input": input,
                "expected": case.expected.as_ref().map(|expected| case_path(&expected.data)),
                "comparator": case.expected.as_ref().map(|expected| format!("{:?}", expected.comparator)),
            })
        })
        .collect::<Vec<_>>();
    let value = json!({
        "problem": context.problem_key,
        "workspace": context.workspace_root(),
        "cases": rows,
    });
    output::emit(output, &value, |value| {
        println!("problem      {}", value["problem"].as_str().unwrap_or("?"));
        let rows = value["cases"]
            .as_array()
            .map(|cases| {
                cases
                    .iter()
                    .map(|case| {
                        vec![
                            case["name"].as_str().unwrap_or("?").to_string(),
                            case["kind"].as_str().unwrap_or("?").to_string(),
                            case["input"].as_str().unwrap_or("-").to_string(),
                            if case["expected"].is_null() {
                                "execution"
                            } else {
                                "expected"
                            }
                            .to_string(),
                        ]
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if rows.is_empty() {
            println!("cases        none");
        } else {
            println!();
            print_table(&["CASE", "KIND", "INPUT", "MODE"], &rows);
        }
    });
    Ok(())
}

fn case_path(data: &crate::testrun::CaseData) -> Option<String> {
    match data {
        crate::testrun::CaseData::File(path) => Some(path.display().to_string()),
        crate::testrun::CaseData::Inline(_) => None,
    }
}

fn problem_first_status(cli: &Cli, output: Output, args: &StatusShortcutArgs) -> RunResult {
    let context = resolve_problem_context(
        cli,
        &merged_problem_args(&args.problem.reference, args.legacy_problem.as_ref())?,
    )?;
    let list_params = match &context.target {
        ProblemTarget::Session { target, .. } => json!({ "target": target }),
        // Sessionless units list submissions by binding id (#535);
        // there is no session to scope by (#579).
        ProblemTarget::Unit { unit } => json!({ "unit_id": unit.binding.unit_id }),
    };
    let value = client::call(proto::SUBMIT_LIST, list_params)?;
    if context.problem_key.is_none() {
        let submissions = value["submissions"].as_array().cloned().unwrap_or_default();
        let mut latest: std::collections::BTreeMap<String, Value> =
            std::collections::BTreeMap::new();
        for entry in submissions {
            let Some(problem) = entry["problem"]
                .as_str()
                .or_else(|| entry["task"].as_str())
                .map(str::to_owned)
            else {
                continue;
            };
            latest.insert(problem, entry);
        }
        let rows = latest
            .iter()
            .map(|(problem, entry)| {
                json!({
                    "problem": problem,
                    "id": entry["id"].clone(),
                    "status": entry["status"].clone(),
                    "submitted_at": entry["submitted_at"].clone(),
                })
            })
            .collect::<Vec<_>>();
        let aggregate = match &context.target {
            ProblemTarget::Session { target, .. } => {
                json!({ "session": target.session, "problems": rows })
            }
            ProblemTarget::Unit { unit } => {
                json!({ "unit": unit.binding.unit_id, "problems": rows })
            }
        };
        output::emit(output, &aggregate, |value| {
            let (label, id) = value
                .get("unit")
                .map(|unit| ("unit", unit))
                .or_else(|| value.get("session").map(|session| ("session", session)))
                .unwrap_or(("target", &Value::Null));
            println!("{label:<13} {}", id.as_str().unwrap_or("?"));
            let rows = value["problems"]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .map(|row| {
                            vec![
                                row["problem"].as_str().unwrap_or("?").to_string(),
                                row["id"].as_str().unwrap_or("-").to_string(),
                                row["status"].as_str().unwrap_or("unsubmitted").to_string(),
                            ]
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if rows.is_empty() {
                println!("submissions  none");
            } else {
                println!();
                print_table(&["PROBLEM", "SUBMISSION", "STATUS"], &rows);
            }
        });
        return Ok(());
    }
    // A unit is a single problem: report its latest submission without
    // re-filtering by task name (#579).
    let problem = context
        .problem_key
        .as_deref()
        .filter(|_| context.unit().is_none());
    let submission = value["submissions"]
        .as_array()
        .into_iter()
        .flatten()
        .rfind(|entry| {
            problem.is_none_or(|problem| {
                entry["problem"].as_str() == Some(problem)
                    || entry["task"].as_str() == Some(problem)
            })
        })
        .cloned()
        .ok_or_else(|| CommandError::usage("no submissions for the selected problem"))?;
    let id = submission["id"]
        .as_str()
        .ok_or_else(|| CommandError::failure("submission record has no id"))?;
    let status = if args.watch {
        wait_for_submission(id)?
    } else {
        client::call(proto::SUBMIT_STATUS, json!({ "id": id }))?
    };
    output::emit(output, &status, render_submit_status);
    Ok(())
}

/// §7.1 form-(b) gate for the interactive `ac submit` flow: evaluates
/// the explicit intent and, when the required-test/resource condition
/// is unmet, shows exactly those conditions and asks for the single
/// exception confirmation (setting `confirm_override` on success).
/// Hard stops abort before any send attempt — except auth loss alone,
/// which is left to the send path's re-auth guidance. An evaluation
/// failure never blocks the explicit intent: the pipeline still
/// enforces bytes/target/auth.
fn submit_exception_gate(send_params: &mut Value) -> Result<(), CommandError> {
    let evaluation = {
        let mut evaluate_params = send_params.clone();
        evaluate_params["intent"] = json!("explicit");
        client::call(proto::SUBMIT_EVALUATE, evaluate_params)
    };
    let Ok(evaluation) = evaluation else {
        return Ok(());
    };
    match evaluation["evaluation"]["decision"]["kind"].as_str() {
        Some("needs_override") => {
            if let Some(reasons) = evaluation["evaluation"]["reasons"].as_array() {
                for reason in reasons {
                    eprintln!("unmet       {}", reason["detail"].as_str().unwrap_or("?"));
                }
            }
            eprint!("required-test conditions unmet; send anyway? [y/N] ");
            let mut exception = String::new();
            std::io::stdin()
                .read_line(&mut exception)
                .map_err(|err| CommandError::failure(format!("cannot read confirmation: {err}")))?;
            if !matches!(exception.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                return Err(CommandError::usage(
                    "submission cancelled: exception not confirmed",
                ));
            }
            send_params["confirm_override"] = json!(true);
        }
        Some("blocked") => {
            let reasons = evaluation["evaluation"]["reasons"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for reason in &reasons {
                eprintln!("blocked     {}", reason["detail"].as_str().unwrap_or("?"));
            }
            let auth_only = !reasons.is_empty()
                && reasons
                    .iter()
                    .all(|reason| reason["condition"] == "auth_lost");
            if !auth_only {
                return Err(CommandError::usage(
                    "submission blocked by policy stop conditions",
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

fn problem_first_submit(cli: &Cli, output: Output, args: &SubmitShortcutArgs) -> RunResult {
    use std::io::IsTerminal;

    if output == Output::Json {
        return Err(CommandError::usage(
            "bare `ac submit` is interactive-only; use `ac submit preview`/`ac submit send --json` in automation",
        ));
    }
    if !std::io::stdin().is_terminal() {
        return Err(CommandError::usage(
            "bare `ac submit` requires interactive confirmation; use `ac submit send` in automation",
        ));
    }
    let context = resolve_problem_context(
        cli,
        &merged_problem_args(&args.problem.reference, args.legacy_problem.as_ref())?,
    )?;
    // Bare `ac submit` resolves through `session.resolve_submit`, which
    // has no unit fallback; work-unit submissions go through
    // `ac submit send`/`preview` (#535), which do (#579).
    if context.unit().is_some() {
        return Err(CommandError::usage(
            "bare `ac submit` requires a session-bound problem; for work units use `ac submit send` or `ac submit preview`",
        ));
    }
    require_problem_context(&context, "submit")?;
    // §7: heuristic submissions go through the selected candidate, not
    // the single-source algorithm submission path.
    if context_kind(&context) == CompetitionKind::Heuristic {
        return Err(CommandError::usage(
            "heuristic submissions go through the selected candidate; use `ac heuristic submit`",
        ));
    }
    let automation = prepare_context_problem(&context, args.refresh);
    let source = context
        .source_file()
        .ok_or_else(|| CommandError::usage("cannot determine the problem source file"))?;
    if !source.is_file() {
        return Err(CommandError::usage(format!(
            "submission source does not exist: {}",
            source.display()
        )));
    }
    let params = submit_params_for_context(&context, source, args.language.as_deref())?;
    let preview = client::call(proto::SUBMIT_PREVIEW, params.clone())?;
    render_automation(automation.as_ref());
    render_submit_preview(&preview);
    maybe_open_service_pairing(&preview);
    eprint!("submit these exact bytes? [y/N] ");
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|err| CommandError::failure(format!("cannot read confirmation: {err}")))?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        return Err(CommandError::usage(
            "submission cancelled before any send attempt",
        ));
    }
    // §7.1: the explicit intent is evaluated as form (b); unmet
    // conditions need the single exception confirmation.
    let mut send_params = params;
    submit_exception_gate(&mut send_params)?;
    send_params["expected_sha256"] = preview["submission"]["source"]["sha256"].clone();
    send_params["expected_byte_length"] = preview["submission"]["source"]["byte_length"].clone();
    if send_params["expected_sha256"].is_null() {
        return Err(CommandError::failure(
            "submit preview did not return a source fingerprint",
        ));
    }
    let sent = client::call(proto::SUBMIT_SEND, send_params)?;
    if !args.no_watch {
        if let Some(id) = sent["submission"]["id"].as_str() {
            let status = wait_for_submission(id)?;
            let combined = json!({
                "send": sent,
                "status": status,
                "automation": automation_json(automation.as_ref()),
            });
            output::emit(output, &combined, render_submit_send_watch);
            return Ok(());
        }
    }
    output::emit(output, &sent, render_submit_send);
    Ok(())
}

fn submit_params_for_context(
    context: &ProblemContext,
    source: PathBuf,
    language: Option<&str>,
) -> Result<Value, CommandError> {
    let language = language
        .map(str::to_owned)
        .or_else(|| language_for_path(&source).map(str::to_owned))
        .unwrap_or_else(|| "rust".to_owned());
    let request = SubmitRequest {
        session: Some(context.require_session_target("submit")?.session.clone()),
        source: Some(source),
        cwd: context.cwd_hint(),
        editing_file: context.source_file(),
    };
    let resolved = client::call(
        proto::SESSION_RESOLVE_SUBMIT,
        serde_json::to_value(request)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    let target: SubmitTarget = serde_json::from_value(resolved)
        .map_err(|err| CommandError::failure(format!("cannot decode target: {err}")))?;
    serde_json::to_value(proto::SubmitParams {
        target: proto::SubmitTargetSelector::Session(target),
        language,
        problem: context.problem_key.clone(),
        expected_sha256: None,
        expected_byte_length: None,
        intent: None,
        confirm_override: false,
    })
    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))
}

fn problem_first_analyze(cli: &Cli, output: Output, args: &AnalyzeShortcutArgs) -> RunResult {
    let context = resolve_problem_context(
        cli,
        &merged_problem_args(&args.problem.reference, args.legacy_problem.as_ref())?,
    )?;
    require_problem_context(&context, "analyze")?;
    // Sessionless units skip statement-derived auto-preparation, so
    // their analysis run is submitted directly — `source.analyze` and
    // `spec.get` both accept unit targets (#579). Local units without a
    // persisted spec surface the daemon's error.
    let (status, automation) = if context.unit().is_some() {
        let started = problem_call(
            proto::SOURCE_ANALYZE,
            &proto::SourceAnalyzeParams {
                target: context.operation_target(),
                problem: context.problem_selector.clone(),
                timeout_secs: None,
                job_timeout_secs: None,
            },
        )?;
        let run = started["run"]
            .as_str()
            .ok_or_else(|| CommandError::failure("daemon returned no analysis run id"))?;
        let status = if args.no_wait {
            client::call(proto::SOURCE_ANALYZE_STATUS, json!({ "run": run }))?
        } else {
            wait_for_source_analysis(run)?
        };
        (status, None)
    } else {
        let automation = prepare_context_problem(&context, false);
        let run = automation
            .as_ref()
            .and_then(|report| report.analysis_run.clone());
        let status = if let Some(run) = run {
            if args.no_wait {
                client::call(proto::SOURCE_ANALYZE_STATUS, json!({ "run": run }))?
            } else {
                wait_for_source_analysis(&run)?
            }
        } else {
            return Err(CommandError::failure(
                "automatic source analysis did not produce a run handle",
            ));
        };
        (status, automation)
    };
    let spec = problem_call(
        proto::SPEC_GET,
        &proto::SpecGetParams {
            target: context.operation_target(),
            problem: context.problem_selector.clone(),
        },
    )
    .unwrap_or(Value::Null);
    let value = json!({
        "analysis": status,
        "spec": spec,
    });
    if output == Output::Json {
        let combined =
            json!({ "analyze": value, "automation": automation_json(automation.as_ref()) });
        output::emit(output, &combined, |_| {});
    } else {
        render_automation(automation.as_ref());
        render_source_analyze_status(&value["analysis"]);
        if value["spec"].is_object() {
            render_spec_get(&value["spec"]);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Project commands — the #480 ownership boundary.
// ---------------------------------------------------------------------------

fn project_command(command: &ProjectCommand, cli: &Cli, output: Output) -> RunResult {
    match command {
        ProjectCommand::Init { path } => {
            let root = match path {
                Some(path) => path.clone(),
                None => std::env::current_dir()
                    .map_err(|err| CommandError::usage(format!("cannot resolve cwd: {err}")))?,
            };
            let project = ac_services::paths::ProjectPaths::init(&root)
                .map_err(|err| CommandError::usage(format!("cannot initialize project: {err}")))?;
            let value = json!({
                "root": project.root,
                "ac_dir": project.ac_dir,
                "marker": project.marker,
                "data_dir": project.data.dir,
                "endpoint": project.ac_dir.join("ac.sock"),
            });
            output::emit(output, &value, |v| {
                println!(
                    "initialized ac project at {}",
                    v["root"].as_str().unwrap_or("?")
                );
                println!("  .ac state: {}", v["ac_dir"].as_str().unwrap_or("?"));
            });
            Ok(())
        }
        ProjectCommand::Status => {
            let project = ac_services::paths::ProjectPaths::resolve_current()
                .map_err(|err| CommandError::usage(format!("cannot resolve ac project: {err}")))?;
            let value = json!({
                "root": project.root,
                "ac_dir": project.ac_dir,
                "marker": project.marker,
                "data_dir": project.data.dir,
                "endpoint": project.ac_dir.join("ac.sock"),
            });
            output::emit(output, &value, |v| {
                println!("project root: {}", v["root"].as_str().unwrap_or("?"));
                println!(".ac dir:      {}", v["ac_dir"].as_str().unwrap_or("?"));
                println!("data dir:     {}", v["data_dir"].as_str().unwrap_or("?"));
            });
            Ok(())
        }
        ProjectCommand::UnitInit { path, name } => {
            project_unit_init(path.as_deref(), name.as_deref(), output)
        }
        ProjectCommand::UnitResolve { path } => project_unit_resolve(path.as_deref(), cli, output),
        ProjectCommand::MigrateLayout {
            workspace,
            apply,
            backup_dir,
        } => project_migrate_layout(workspace.as_deref(), *apply, backup_dir.as_deref(), output),
    }
}

/// `ac project migrate-layout`: preview by default, `--apply` executes.
fn project_migrate_layout(
    workspace: Option<&Path>,
    apply: bool,
    backup_dir: Option<&Path>,
    output: Output,
) -> RunResult {
    let start = match workspace {
        Some(path) => std::path::absolute(path)
            .map_err(|err| CommandError::usage(format!("cannot resolve path: {err}")))?,
        None => std::env::current_dir()
            .map_err(|err| CommandError::usage(format!("cannot resolve cwd: {err}")))?,
    };
    let start = ac_services::paths::canonicalize(&start);
    // Nearest ancestor holding `.ac/workspace.json` wins; an explicit
    // `--workspace` that is itself the root also matches.
    let root = start
        .ancestors()
        .find(|dir| dir.join(".ac/workspace.json").is_file())
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            CommandError::usage(format!(
                "no ac contest workspace found at or above {}",
                start.display()
            ))
        })?;
    let options = crate::layout_migration::MigrateOptions {
        apply,
        backup_dir: backup_dir.map(Path::to_path_buf),
    };
    let report = crate::layout_migration::migrate_layout(&root, &options)
        .map_err(|err| CommandError::usage(format!("layout migration failed: {err}")))?;
    let plan = &report.plan;
    let value = json!({
        "applied": report.applied,
        "workspace": plan.workspace_root,
        "backup_dir": plan.backup_dir,
        "already_single_package": plan.already_single_package,
        "manifest_action": plan.manifest.action,
        "manifest": plan.manifest,
        "units": plan.units,
        "moves": plan.moves.iter().map(|m| json!({
            "from": m.from, "to": m.to,
        })).collect::<Vec<_>>(),
        "unit_dir_moves": plan.unit_dir_moves.iter().map(|(f, t)| json!({
            "from": f, "to": t,
        })).collect::<Vec<_>>(),
        "identical": plan.identical,
        "conflicts": plan.conflicts,
        "warnings": plan.warnings,
        "files_moved": report.files_moved,
        "journal": report.journal,
    });
    output::emit(output, &value, |v| {
        if v["already_single_package"].as_bool() == Some(true) {
            println!("workspace already uses the single-package layout; nothing to do");
            return;
        }
        if v["applied"].as_bool() == Some(true) {
            println!(
                "migrated {} to the single-package layout ({} files moved)",
                v["workspace"].as_str().unwrap_or("?"),
                v["files_moved"].as_u64().unwrap_or(0)
            );
            println!("  backup: {}", v["backup_dir"].as_str().unwrap_or("?"));
            if let Some(journal) = v["journal"].as_str() {
                println!("  journal: {journal}");
            }
        } else {
            println!(
                "migration plan for {} (preview — pass --apply to execute)",
                v["workspace"].as_str().unwrap_or("?")
            );
            println!(
                "  {} unit(s), {} file move(s), manifest: {}",
                v["units"].as_array().map_or(0, Vec::len),
                v["moves"].as_array().map_or(0, Vec::len),
                v["manifest_action"].as_str().unwrap_or("?")
            );
            println!("  backup dir: {}", v["backup_dir"].as_str().unwrap_or("?"));
        }
        for conflict in v["conflicts"].as_array().into_iter().flatten() {
            println!("  conflict: {}", conflict.as_str().unwrap_or("?"));
        }
        for warning in v["warnings"].as_array().into_iter().flatten() {
            println!("  warning: {}", warning.as_str().unwrap_or("?"));
        }
    });
    if !plan.conflicts.is_empty() {
        return Err(CommandError::usage(format!(
            "migration has {} conflict(s); resolve them and re-run",
            plan.conflicts.len()
        )));
    }
    Ok(())
}

fn project_unit_init(path: Option<&Path>, name: Option<&str>, output: Output) -> RunResult {
    let project = ac_services::paths::ProjectPaths::resolve_current()
        .map_err(|err| CommandError::usage(format!("cannot resolve ac project: {err}")))?;
    let requested = match path {
        Some(path) => std::path::absolute(path)
            .map_err(|err| CommandError::usage(format!("cannot resolve path: {err}")))?,
        None => std::env::current_dir()
            .map_err(|err| CommandError::usage(format!("cannot resolve cwd: {err}")))?,
    };
    let root = ac_services::paths::canonicalize(&requested);
    let relative = root.strip_prefix(&project.root).map_err(|_| {
        CommandError::usage(format!(
            "work unit {} is outside the ac project {}",
            root.display(),
            project.root.display()
        ))
    })?;
    if relative.as_os_str().is_empty() {
        return Err(CommandError::usage(
            "the ac project root itself cannot be a work unit",
        ));
    }
    let binding = crate::workspace::init_local_unit(&project.root, &root, name.map(str::to_owned))
        .map_err(|err| CommandError::usage(format!("cannot initialize local work unit: {err}")))?;
    let value = json!({
        "unit_id": binding.unit_id,
        "root": root,
        "official": binding.official,
        "source": binding.source,
    });
    output::emit(output, &value, |v| {
        println!(
            "initialized local work unit at {}",
            v["root"].as_str().unwrap_or("?")
        );
        println!("  unit: {}", v["unit_id"].as_str().unwrap_or("?"));
    });
    Ok(())
}

fn project_unit_resolve(path: Option<&Path>, cli: &Cli, output: Output) -> RunResult {
    let mut request = Hints::from_cli(cli)?.target_request();
    if let Some(path) = path {
        request.cwd = Some(
            std::path::absolute(path)
                .map_err(|err| CommandError::usage(format!("cannot resolve path: {err}")))?,
        );
    }
    let value = client::call(
        proto::WORK_UNIT_RESOLVE,
        serde_json::to_value(request)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    output::emit(output, &value, |v| {
        println!(
            "unit          {}",
            v["binding"]["unit_id"].as_str().unwrap_or("?")
        );
        println!("root          {}", v["unit_root"].as_str().unwrap_or("?"));
        if let Some(problem) = v["binding"]["official"]["problem_ref"].as_object() {
            println!(
                "official      {}/{}",
                problem
                    .get("contest")
                    .and_then(Value::as_str)
                    .unwrap_or("?"),
                problem.get("task").and_then(Value::as_str).unwrap_or("?")
            );
        } else {
            println!("official      local");
        }
        if let Some(session) = v["session"].as_str() {
            println!("session       {session}");
        }
        if let Some(source) = v["source"].as_str() {
            println!("source        {source}");
        }
    });
    Ok(())
}

// ---------------------------------------------------------------------------
// Session commands — the implemented surface.
// ---------------------------------------------------------------------------

fn session_command(command: &SessionCommand, cli: &Cli, output: Output) -> RunResult {
    match command {
        SessionCommand::List => {
            let value = client::call(proto::SESSION_LIST, Value::Null)?;
            output::emit(output, &value, render_session_list);
            Ok(())
        }
        SessionCommand::Get { id } => {
            let value = client::call(proto::SESSION_GET, json!({ "id": id.as_str() }))?;
            output::emit(output, &value, render_session);
            Ok(())
        }
        SessionCommand::Create(args) => {
            let workspace = std::path::absolute(&args.workspace)
                .map_err(|err| CommandError::usage(format!("cannot resolve --workspace: {err}")))?;
            if !workspace.is_dir() {
                return Err(CommandError::usage(format!(
                    "workspace directory does not exist: {}",
                    workspace.display()
                )));
            }
            let participation = args
                .participation
                .map(Participation::from)
                .or_else(|| args.contest.as_ref().map(|_| Participation::Contest));
            let params = proto::CreateSessionParams {
                id: args.id.clone(),
                kind: args.kind.into(),
                workspace_root: workspace,
                contest: args.contest.clone(),
                participation,
                account: args.account.clone(),
            };
            let value = client::call(
                proto::SESSION_CREATE,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, render_session);
            Ok(())
        }
        SessionCommand::Delete { id } => {
            let value = client::call(proto::SESSION_DELETE, json!({ "id": id.as_str() }))?;
            output::emit(output, &value, |v| {
                println!("deleted {}", v["id"].as_str().unwrap_or("?"));
            });
            Ok(())
        }
        SessionCommand::Transition { id, transition } => {
            let params = serde_json::to_value(proto::TransitionParams {
                id: id.clone(),
                transition: *transition,
            })
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;
            let value = client::call(proto::SESSION_TRANSITION, params)?;
            output::emit(output, &value, render_session);
            Ok(())
        }
        SessionCommand::Resolve => {
            let hints = Hints::from_cli(cli)?;
            let value = client::call(
                proto::SESSION_RESOLVE,
                serde_json::to_value(hints.target_request())
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, render_resolved_target);
            Ok(())
        }
        SessionCommand::Prepare { id } => {
            let id = resolve_session_arg(cli, id.as_ref())?;
            let value = client::call(proto::SESSION_PREPARE, json!({ "id": id.as_str() }))?;
            output::emit(output, &value, render_prepare_result);
            Ok(())
        }
        SessionCommand::Status { id } => {
            let id = resolve_session_arg(cli, id.as_ref())?;
            let value = client::call(proto::SESSION_STATUS, json!({ "id": id.as_str() }))?;
            output::emit(output, &value, render_session_status);
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Contest commands — the #23 participation flow.
// ---------------------------------------------------------------------------

fn contest_command(command: &ContestCommand, output: Output) -> RunResult {
    match command {
        ContestCommand::List => {
            let value = client::call(proto::CONTEST_LIST, Value::Null)?;
            output::emit(output, &value, render_contest_list);
            Ok(())
        }
        ContestCommand::Show { slug } => {
            let slug = contest_slug_arg(slug)?;
            let value = client::call(proto::CONTEST_SHOW, json!({ "slug": slug }))?;
            output::emit(output, &value, render_contest_show);
            Ok(())
        }
        ContestCommand::Join(args) => {
            let slug = contest_slug_arg(&args.slug)?;
            let workspace = args
                .workspace
                .as_ref()
                .map(std::path::absolute)
                .transpose()
                .map_err(|err| CommandError::usage(format!("cannot resolve --workspace: {err}")))?;
            let params = proto::ContestJoinParams {
                slug,
                id: args.id.clone(),
                kind: args.kind.map(CompetitionKind::from),
                participation: args.participation.map(Participation::from),
                division: args.division.map(ac_session::rules::Division::from),
                workspace,
                account: args.account.clone(),
            };
            let value = client::call(
                proto::CONTEST_JOIN,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, render_join_result);
            Ok(())
        }
    }
}

/// Normalizes a contest argument into a slug: an atcoder.jp contest
/// URL (`https://atcoder.jp/contests/abc351/…`, optionally without
/// scheme) yields its `/contests/<slug>` segment; anything else is
/// passed through as the slug itself.
pub(crate) fn contest_slug_arg(raw: &str) -> Result<String, CommandError> {
    let trimmed = raw.trim();
    let looks_like_url = trimmed.contains("://") || trimmed.contains("atcoder.jp/");
    if !looks_like_url {
        return Ok(trimmed.to_owned());
    }
    let without_scheme = trimmed.split("://").nth(1).unwrap_or(trimmed);
    let path = without_scheme
        .split(['?', '#'])
        .next()
        .unwrap_or(without_scheme);
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    segments
        .windows(2)
        .find(|pair| pair[0] == "contests")
        .map(|pair| pair[1].to_owned())
        .filter(|slug| !slug.is_empty())
        .ok_or_else(|| {
            CommandError::usage(format!(
                "cannot derive a contest slug from `{raw}`; pass the slug (e.g. `abc351`)"
            ))
        })
}

// ---------------------------------------------------------------------------
// Stub-domain commands: resolve the target, then reach the daemon stub.
// ---------------------------------------------------------------------------

/// Resolves the operation target, then calls `method` with the resolved
/// target as params. Resolution failures (ambiguity, unknown session)
/// surface before the backend's `unimplemented`.
fn resolve_then_call(
    cli: &Cli,
    output: Output,
    method: &str,
    for_submit: bool,
    source: Option<PathBuf>,
) -> RunResult {
    let hints = Hints::from_cli(cli)?;
    let (resolve_method, params) = if for_submit {
        (
            proto::SESSION_RESOLVE_SUBMIT,
            serde_json::to_value(hints.submit_request(source))
                .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
        )
    } else {
        (
            proto::SESSION_RESOLVE,
            serde_json::to_value(hints.target_request())
                .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
        )
    };
    let resolved = client::call(resolve_method, params)?;
    let value = client::call(method, json!({ "target": resolved }))?;
    output::emit(output, &value, |_| {});
    Ok(())
}

/// Resolves an optional explicit session id through the standard
/// target hints (`--session`/`--file`/cwd, single-session fallback).
fn resolve_session_arg(cli: &Cli, id: Option<&SessionId>) -> Result<SessionId, CommandError> {
    match id {
        Some(id) => Ok(id.clone()),
        None => Ok(resolve_target(cli)?.session),
    }
}

/// Resolves the operation target for problem commands.
fn resolve_target(cli: &Cli) -> Result<ResolvedTarget, CommandError> {
    let hints = Hints::from_cli(cli)?;
    let resolved = client::call(
        proto::SESSION_RESOLVE,
        serde_json::to_value(hints.target_request())
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    serde_json::from_value(resolved)
        .map_err(|err| CommandError::failure(format!("cannot decode target: {err}")))
}

/// Resolves the operation target for commands that accept sessionless
/// work units (#504): `session.resolve` first (preserving every
/// existing behavior), then `work_unit.resolve` with the same hints so
/// a local unit directory is selectable without a fabricated session.
/// When both fail the session error is reported — it is the primary
/// resolution path.
fn resolve_operation_target(cli: &Cli) -> Result<proto::OperationTarget, CommandError> {
    let hints = Hints::from_cli(cli)?;
    let request = serde_json::to_value(hints.target_request())
        .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;
    Ok(match resolve_session_or_unit(client::call, request)? {
        SessionOrUnit::Session(target) => proto::OperationTarget::Session(target),
        SessionOrUnit::Unit(unit) => proto::OperationTarget::Unit(unit),
    })
}

/// Serializes typed problem params and calls the daemon method.
fn problem_call<T: serde::Serialize>(
    method: &str,
    params: &T,
) -> Result<serde_json::Value, CommandError> {
    let value = serde_json::to_value(params)
        .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;
    client::call(method, value)
}

fn problem_command(command: &ProblemCommand, cli: &Cli, output: Output) -> RunResult {
    match command {
        ProblemCommand::List => {
            let params = proto::ProblemListParams {
                target: resolve_operation_target(cli)?,
            };
            let value = problem_call(proto::PROBLEM_LIST, &params)?;
            output::emit(output, &value, render_problem_list);
            Ok(())
        }
        ProblemCommand::Get { id, lang } => {
            let params = proto::ProblemParams {
                target: resolve_operation_target(cli)?,
                problem: id.clone(),
                lang: lang.clone(),
            };
            let value = problem_call(proto::PROBLEM_GET, &params)?;
            output::emit(output, &value, |v| render_problem(v, lang.as_deref()));
            Ok(())
        }
        ProblemCommand::Copy { id, kind, lang } => {
            let params = proto::ProblemCopyParams {
                target: resolve_target(cli)?,
                problem: id.clone(),
                kind: *kind,
                lang: lang.clone(),
            };
            let value = problem_call(proto::PROBLEM_COPY, &params)?;
            let text = value["text"].as_str().unwrap_or_default().to_owned();
            crate::clipboard::copy(&text)?;
            let result = json!({
                "copied": kind,
                "problem": id,
                "lang": value["lang"],
                "bytes": text.len(),
                "url": value["url"],
            });
            output::emit(output, &result, render_copy_result);
            Ok(())
        }
        ProblemCommand::Samples(args) => {
            let params = proto::ProblemSamplesParams {
                target: resolve_target(cli)?,
                problem: args.id.clone(),
                all: args.all,
                refresh: args.refresh,
                lang: args.lang.clone(),
            };
            let value = problem_call(proto::PROBLEM_SAMPLES, &params)?;
            output::emit(output, &value, render_samples_report);
            Ok(())
        }
        ProblemCommand::SystemCases(args) => {
            let params = proto::ProblemSystemCasesParams {
                target: resolve_target(cli)?,
                problem: args.id.clone(),
                all: args.all,
                link: args.link.clone(),
                path: args.path.clone(),
                refresh: args.refresh,
            };
            let value = problem_call(proto::PROBLEM_SYSTEM_CASES, &params)?;
            output::emit(output, &value, render_system_cases_report);
            Ok(())
        }
        ProblemCommand::Edit { id } => problem_edit(cli, id.as_deref(), output),
    }
}

// ---------------------------------------------------------------------------
// `ac analyze` — static resource analysis surface (#157).
// ---------------------------------------------------------------------------

fn analyze_command(command: &AnalyzeCommand, cli: &Cli, output: Output) -> RunResult {
    match command {
        AnalyzeCommand::Spec { command } => match command {
            SpecCommand::Build(args) => {
                let params = proto::SpecBuildParams {
                    target: resolve_operation_target(cli)?,
                    problem: Some(args.id.clone()),
                    lang: args.lang.clone(),
                    refresh: args.refresh,
                };
                let value = problem_call(proto::SPEC_BUILD, &params)?;
                output::emit(output, &value, render_spec_build);
                Ok(())
            }
            SpecCommand::Get { id } => {
                let params = proto::SpecGetParams {
                    target: resolve_operation_target(cli)?,
                    problem: id.clone(),
                };
                let value = problem_call(proto::SPEC_GET, &params)?;
                output::emit(output, &value, render_spec_get);
                Ok(())
            }
        },
        AnalyzeCommand::Max { command } => match command {
            MaxCommand::Solve(args) => {
                let params = proto::MaxSolveParams {
                    target: resolve_operation_target(cli)?,
                    problem: args.id.clone(),
                    cost: args.cost.clone(),
                    name: args.name.clone(),
                };
                let value = problem_call(proto::MAX_SOLVE, &params)?;
                output::emit(output, &value, render_max_solve);
                Ok(())
            }
        },
        AnalyzeCommand::Io { command } => match command {
            IoCommand::Generate(args) => {
                let params = proto::IoGenerateParams {
                    target: resolve_operation_target(cli)?,
                    problem: args.id.clone(),
                    style: args.style.map(IoStyleArg::name).map(str::to_owned),
                    write: args.write,
                };
                let value = problem_call(proto::IO_GENERATE, &params)?;
                output::emit(output, &value, render_io_generate);
                Ok(())
            }
            IoCommand::Judge(args) => {
                let read_json = |path: &PathBuf| -> Result<serde_json::Value, CommandError> {
                    let text = std::fs::read_to_string(path).map_err(|err| {
                        CommandError::usage(format!("cannot read {}: {err}", path.display()))
                    })?;
                    serde_json::from_str(&text).map_err(|err| {
                        CommandError::usage(format!("invalid JSON in {}: {err}", path.display()))
                    })
                };
                let params = proto::IoJudgeParams {
                    facts: read_json(&args.facts)?,
                    plan: read_json(&args.plan)?,
                };
                let value = problem_call(proto::IO_JUDGE, &params)?;
                output::emit(output, &value, render_io_judge);
                Ok(())
            }
        },
        AnalyzeCommand::Source(args) => analyze_source(args, cli, output),
    }
}

/// `ac analyze source`: submits a daemon-side analysis run (#201
/// RA2-4) and — unless `--no-wait`/`--status`/`--cancel` — polls
/// `source.analyze.status` internally so the default UX stays
/// synchronous and `--json` emits the unchanged `SourceAnalyzeReport`.
fn analyze_source(args: &SourceArgs, cli: &Cli, output: Output) -> RunResult {
    // `--status`/`--cancel` inspect or stop an existing run; they
    // need no target resolution.
    if let Some(run) = args.status.clone().or(args.cancel.clone()) {
        let status_mode = args.status.is_some();
        let method = if status_mode {
            proto::SOURCE_ANALYZE_STATUS
        } else {
            proto::SOURCE_ANALYZE_CANCEL
        };
        let params = proto::SourceAnalyzeRunParams { run };
        let mut value = problem_call(method, &params)?;
        // `--status --json` keeps the historical shape — the status
        // document carries the full report — so paged reports are
        // reassembled before emit. Human `--status` only prints a
        // readiness line and skips the transfer (#265).
        if status_mode && output == Output::Json {
            ensure_source_report(&mut value)?;
        }
        let render = if status_mode {
            render_source_analyze_status
        } else {
            render_source_analyze_cancel
        };
        output::emit(output, &value, render);
        return Ok(());
    }
    let params = proto::SourceAnalyzeParams {
        target: resolve_operation_target(cli)?,
        problem: args.id.clone(),
        timeout_secs: args.timeout_secs,
        job_timeout_secs: args.job_timeout_secs,
    };
    let started = problem_call(proto::SOURCE_ANALYZE, &params)?;
    if args.no_wait {
        output::emit(output, &started, render_source_analyze_submit);
        return Ok(());
    }
    let run = started["run"]
        .as_str()
        .ok_or_else(|| CommandError::failure("daemon returned no analysis run id"))?;
    let status = wait_for_source_analysis(run)?;
    let report = status["report"].clone();
    if report.is_null() {
        return Err(CommandError::failure(
            "analysis finished without a report payload",
        ));
    }
    output::emit(output, &report, render_source_analyze);
    Ok(())
}

fn render_spec_build(value: &serde_json::Value) {
    println!(
        "spec built for {} ({})",
        value["problem"].as_str().unwrap_or("?"),
        value["task"].as_str().unwrap_or("?")
    );
    println!(
        "  lang={} complete={} unparsed={} symbols={} constraints={}",
        value["lang"].as_str().unwrap_or("?"),
        value["complete"].as_bool().unwrap_or(false),
        value["unparsed"].as_u64().unwrap_or(0),
        value["symbols"].as_u64().unwrap_or(0),
        value["constraints"].as_u64().unwrap_or(0),
    );
    if let Some(path) = value["spec_path"].as_str() {
        println!("  spec: {path}");
    }
    if let Some(manual) = value["manual"].as_object() {
        println!(
            "  manual: {} sha256={} unsupported={}",
            manual["source_file"].as_str().unwrap_or("?"),
            manual["sha256"].as_str().unwrap_or("?"),
            manual["unsupported"].as_u64().unwrap_or(0),
        );
        println!(
            "  manual sample references: {}",
            manual["samples"].as_array().map_or(0, Vec::len)
        );
    }
    for conflict in value["conflicts"].as_array().into_iter().flatten() {
        println!("  conflict: {}", conflict.as_str().unwrap_or("?"));
    }
    for diag in value["diagnostics"].as_array().into_iter().flatten() {
        println!("  diagnostic: {}", diag.as_str().unwrap_or("?"));
    }
}

fn render_spec_get(value: &serde_json::Value) {
    let spec = &value["spec"];
    let official = &value["official_spec"];
    let manual = &value["manual"];
    println!(
        "spec for {} ({})",
        value["problem"].as_str().unwrap_or("?"),
        value["task"].as_str().unwrap_or("?")
    );
    let effective_source = if manual.is_object() {
        "manual overlay"
    } else {
        "official spec"
    };
    println!(
        "  effective ({effective_source}): {}",
        spec_projection_summary(spec)
    );
    if official.is_object() {
        println!("  official: {}", spec_projection_summary(official));
    } else {
        println!("  official: unavailable (manual-only local spec)");
    }
    if let Some(path) = value["spec_path"].as_str() {
        println!("  spec: {path}");
    }
    if let Some(source) = value["meta"]["source"].as_str() {
        println!("  official source: {source}");
    }
    if let Some(manual) = manual.as_object() {
        println!(
            "  manual: {} sha256={} unsupported={}",
            manual["source_file"].as_str().unwrap_or("?"),
            manual["sha256"].as_str().unwrap_or("?"),
            manual["unsupported"].as_u64().unwrap_or(0),
        );
        if let Some(samples) = manual["samples"].as_array() {
            for sample in samples {
                println!(
                    "  manual sample {}: {} → {}",
                    sample["name"].as_str().unwrap_or("?"),
                    sample["input"].as_str().unwrap_or("?"),
                    sample["output"].as_str().unwrap_or("?"),
                );
            }
        }
    }
    for conflict in value["conflicts"].as_array().into_iter().flatten() {
        println!("  conflict: {}", conflict.as_str().unwrap_or("?"));
    }
}

fn spec_projection_summary(spec: &serde_json::Value) -> String {
    let unparsed = spec["unparsed"].as_array().map_or(0, Vec::len);
    let time = spec["limits"]["time_ms"]
        .as_u64()
        .map_or_else(|| "unknown".to_owned(), |ms| format!("{ms}ms"));
    let memory = spec["limits"]["memory_bytes"]
        .as_u64()
        .map_or_else(|| "unknown".to_owned(), format_bytes);
    format!(
        "lang={} complete={} unparsed={} symbols={} constraints={} limits={time}/{memory}",
        spec["language"].as_str().unwrap_or("?"),
        unparsed == 0,
        unparsed,
        spec["symbols"].as_array().map_or(0, Vec::len),
        spec["constraints"].as_array().map_or(0, Vec::len),
    )
}

fn render_max_solve(value: &serde_json::Value) {
    println!(
        "max result `{}` for {}",
        value["name"].as_str().unwrap_or("?"),
        value["problem"].as_str().unwrap_or("?")
    );
    println!("  method={} exact={}", value["method"], value["exact"]);
    if let Some(detail) = value["detail"].as_str().filter(|d| !d.is_empty()) {
        println!("  detail: {detail}");
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&value["result"]).unwrap_or_default()
    );
    if let Some(path) = value["path"].as_str() {
        println!("  saved: {path}");
    }
}

fn render_io_generate(value: &serde_json::Value) {
    println!(
        "io skeleton ({}, std_only={}) for {}",
        value["style"].as_str().unwrap_or("?"),
        value["std_only"].as_bool().unwrap_or(false),
        value["problem"].as_str().unwrap_or("?")
    );
    if let Some(path) = value["path"].as_str() {
        println!("  saved: {path}");
    }
    if let Some(source) = value["source"].as_str() {
        println!("{source}");
    }
}

fn render_io_judge(value: &serde_json::Value) {
    if value["accepted"].as_bool() == Some(true) {
        println!("edit accepted");
    } else {
        println!(
            "edit rejected: {}",
            value["rejection"].as_str().unwrap_or("?")
        );
    }
}

/// Polls `source.analyze.status` until the run reaches a terminal
/// phase. Progress goes to stderr so `--json` stdout stays a single
/// document; a `failed`/`cancelled` run surfaces as a command error,
/// matching the old synchronous failure UX.
fn wait_for_source_analysis(run: &str) -> Result<Value, CommandError> {
    // Poll immediately, then back off: a report-cache hit can settle
    // in tens of ms, and a fixed 500 ms pre-sleep would dominate the
    // wall time the quality contract measures (#423).
    let mut delay = std::time::Duration::from_millis(50);
    loop {
        let params = proto::SourceAnalyzeRunParams {
            run: run.to_owned(),
        };
        let mut status = problem_call(proto::SOURCE_ANALYZE_STATUS, &params)?;
        let state = status["status"].as_str().unwrap_or("unknown");
        eprintln!(
            "analyze {run}: {state} ({} ms)",
            status["elapsed_ms"].as_u64().unwrap_or(0)
        );
        match state {
            "finished" => {
                ensure_source_report(&mut status)?;
                return Ok(status);
            }
            "failed" | "blocked" | "cancelled" | "timed_out" => {
                let error = status["error"].as_str().unwrap_or("unknown error");
                return Err(CommandError::failure(format!(
                    "source analysis {state}: {error}"
                )));
            }
            _ => {}
        }
        std::thread::sleep(delay);
        // Cap the backoff at 100 ms: on multi-second cold analyses a
        // 500 ms cadence leaves up to half a second of pure polling
        // tail inside the measured wall time (#409). Status calls are
        // cheap local IPC, so the extra polls cost nothing measurable.
        delay = (delay * 2).min(std::time::Duration::from_millis(100));
    }
}

/// Reassembles a paged `source.analyze` report into `status["report"]`
/// when the daemon omitted it for frame safety (#265). Reports already
/// inlined by `status`, and runs with no report, pass through unchanged.
fn ensure_source_report(status: &mut Value) -> Result<(), CommandError> {
    if status["report"].is_object() || status["report_bytes"].as_u64().unwrap_or(0) == 0 {
        return Ok(());
    }
    let run = status["run"]
        .as_str()
        .ok_or_else(|| CommandError::failure("source analysis status has no run id"))?;
    let client = client::connect()?;
    let report = client::source_analyze_report(&client, run);
    client.close();
    status["report"] = report?;
    Ok(())
}

fn render_source_analyze_submit(value: &serde_json::Value) {
    println!(
        "analysis run {} started for {}",
        value["run"].as_str().unwrap_or("?"),
        value["problem"].as_str().unwrap_or("?")
    );
    println!(
        "  status: {} — `ac analyze source --status {}` / `--cancel {}`",
        value["status"].as_str().unwrap_or("?"),
        value["run"].as_str().unwrap_or("?"),
        value["run"].as_str().unwrap_or("?")
    );
}

fn render_source_analyze_status(value: &serde_json::Value) {
    println!(
        "analysis run {}: {}",
        value["run"].as_str().unwrap_or("?"),
        value["status"].as_str().unwrap_or("?")
    );
    println!(
        "  problem={} elapsed_ms={}",
        value["problem"].as_str().unwrap_or("?"),
        value["elapsed_ms"].as_u64().unwrap_or(0),
    );
    if let Some(task) = value["task"].as_str() {
        println!("  task={task}");
    }
    if let Some(error) = value["error"].as_str().filter(|e| !e.is_empty()) {
        println!("  error: {error}");
    }
    if value["report"].is_object() || value["report_bytes"].as_u64().unwrap_or(0) > 0 {
        println!("  report: ready (`--json` for the full SourceAnalyzeReport)");
    }
}

fn render_source_analyze_cancel(value: &serde_json::Value) {
    println!(
        "cancel requested for analysis run {}",
        value["run"].as_str().unwrap_or("?")
    );
}

fn render_source_analyze(value: &serde_json::Value) {
    let extraction = &value["extraction"];
    println!(
        "source analysis for {} ({})",
        value["problem"].as_str().unwrap_or("?"),
        value["task"].as_str().unwrap_or("?")
    );
    println!(
        "  extraction: {} files={} charon={} toolchain={} cache_hit={} elapsed_ms={}",
        extraction["kind"].as_str().unwrap_or("?"),
        extraction["files"].as_u64().unwrap_or(0),
        extraction["charon_version"].as_str().unwrap_or("?"),
        extraction["toolchain_version"].as_str().unwrap_or("?"),
        extraction["from_cache"].as_bool().unwrap_or(false),
        extraction["elapsed_ms"].as_u64().unwrap_or(0),
    );
    if let Some(binding) = value["binding"].as_object() {
        println!(
            "  binding: status={} bindings={} mismatches={} opaque_reads={}",
            binding["status"].as_str().unwrap_or("?"),
            binding["bindings"].as_array().map_or(0, Vec::len),
            binding["mismatches"].as_array().map_or(0, Vec::len),
            binding["opaque_reads"].as_u64().unwrap_or(0),
        );
    } else {
        println!("  binding: none (no entry trace)");
    }
    let bounds = value["bounds"].as_array().map_or(&[][..], Vec::as_slice);
    println!(
        "  bounds: {} results, program_errors: {}",
        bounds.len(),
        value["program_errors"].as_array().map_or(0, Vec::len),
    );
    // I-19 fit verdicts and I-18 type candidates (#502) — the same
    // `ac-fit` contract values the JSON payload carries.
    let fit = &value["fit"];
    if fit.is_object() {
        println!(
            "  fit: time={} · memory={}",
            fit_verdict_summary(&fit["time"], |v| format!("{v} ms")),
            fit_verdict_summary(&fit["memory"], format_bytes),
        );
    }
    let candidates = value["type_candidates"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    if !candidates.is_empty() {
        println!("  type candidates:");
        for candidate in candidates {
            let tys = candidate["suggestions"]
                .as_array()
                .map(|s| {
                    s.iter()
                        .filter_map(|x| x["ty"].as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let tys = if tys.is_empty() { "(none)" } else { &tys };
            println!(
                "    {} ({}): {}",
                candidate["display"].as_str().unwrap_or("?"),
                candidate["declared"].as_str().unwrap_or("?"),
                tys
            );
        }
    }
    // Human-readable bounds, summary → detail per result (#242). This
    // is the same `bound_display` rendering the TUI bounds browser
    // shows — same scope/cost class/derivation/endpoints/flags and the
    // same axes → expression → endpoints → evidence detail — so the
    // CLI and TUI carry the same meaning (the `--json` payload below
    // remains the canonical document).
    for (index, bound) in bounds.iter().enumerate() {
        println!("  {}", crate::bound_display::summary_text(bound, index));
        for line in crate::bound_display::detail_lines(bound, index) {
            println!("    {}", line.text());
        }
    }
    for note in value["notes"].as_array().into_iter().flatten() {
        println!("  note: {}", note.as_str().unwrap_or("?"));
    }
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_default()
    );
}

/// `problem edit`: opens the problem's `src/main.rs` — or the editing
/// file / cwd-derived source — in `$VISUAL`/`$EDITOR` (default `vi`).
/// The `--file`/cwd hints that resolved the session are what make
/// `ac algorithm test`, `ac submit`, and `ac problem` work from the
/// editor's integrated terminal (UC-05).
fn problem_edit(cli: &Cli, id: Option<&str>, output: Output) -> RunResult {
    let target = resolve_target(cli)?;
    let session = client::call(proto::SESSION_GET, json!({ "id": target.session.as_str() }))?;
    let root = session["workspace_root"]
        .as_str()
        .map(std::path::PathBuf::from)
        .ok_or_else(|| CommandError::failure("session has no workspace_root"))?;
    let meta = crate::workspace::read_meta(&root);
    let file = edit_target(&root, meta.as_ref(), id, target.subject.as_deref())?;
    let editor = open_in_editor(&file)?;
    let result = json!({ "file": file, "editor": editor });
    output::emit(output, &result, |v| {
        println!(
            "opened {} in {}",
            v["file"].as_str().unwrap_or("?"),
            v["editor"].as_str().unwrap_or("?")
        );
    });
    Ok(())
}

/// Determines which file `problem edit` opens.
///
/// - Explicit problem id → `<dir>/src/main.rs` for the matching task.
/// - Editing-file hint inside a problem dir → that file itself.
/// - Otherwise the cwd/subject's problem dir → its `src/main.rs`.
fn edit_target(
    root: &std::path::Path,
    meta: Option<&crate::workspace::WorkspaceMeta>,
    id: Option<&str>,
    subject: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, CommandError> {
    if let Some(id) = id {
        let dir = meta
            .and_then(|m| {
                m.tasks
                    .iter()
                    .find(|(screen, dir)| screen.as_str() == id || dir.as_str() == id)
                    .map(|(_, dir)| dir.clone())
            })
            .or_else(|| {
                let name = crate::workspace::dir_name_for(id);
                meta.is_some_and(|m| m.problems.contains(&name))
                    .then_some(name)
            })
            .or_else(|| {
                // No metadata: fall back to the derived label when the
                // directory actually exists.
                let name = crate::workspace::dir_name_for(id);
                root.join(&name).is_dir().then_some(name)
            })
            .ok_or_else(|| {
                CommandError::usage(format!(
                    "unknown problem `{id}` in workspace {}",
                    root.display()
                ))
            })?;
        return Ok(root.join(dir).join("src").join("main.rs"));
    }
    let subject = subject.ok_or_else(|| {
        CommandError::usage(
            "cannot determine the problem to edit; pass a problem id or run inside the workspace",
        )
    })?;
    // A file hint (existing or not-yet-created) opens directly; only a
    // real directory resolves to its problem's `src/main.rs`.
    if !subject.is_dir() {
        return Ok(subject.to_path_buf());
    }
    // Walk up from the subject to the workspace root; the first
    // component is the problem directory.
    let rel = subject.strip_prefix(root).map_err(|_| {
        CommandError::usage(format!(
            "{} is outside the workspace {}",
            subject.display(),
            root.display()
        ))
    })?;
    let dir = rel
        .components()
        .next()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .filter(|name| !name.is_empty() && name != ".ac")
        .ok_or_else(|| {
            CommandError::usage("working directory is the workspace root; pass a problem id")
        })?;
    let dir_path = root.join(&dir);
    if dir_path.join("Cargo.toml").is_file() {
        Ok(dir_path.join("src").join("main.rs"))
    } else {
        Ok(subject.join("src").join("main.rs"))
    }
}

/// Spawns the configured editor on `file` and waits for it to exit.
/// Resolution: `$AC_EDITOR` → `$VISUAL` → `$EDITOR` → `vi`.
/// Shared with the TUI, which suspends its own terminal state around
/// the call (#239).
pub(crate) fn open_in_editor(file: &std::path::Path) -> Result<String, CommandError> {
    let spec = ["AC_EDITOR", "VISUAL", "EDITOR"]
        .iter()
        .find_map(|var| std::env::var(var).ok().filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| "vi".to_owned());
    let mut parts = spec.split_whitespace();
    let program = parts.next().unwrap_or("vi");
    let status = std::process::Command::new(program)
        .args(parts)
        .arg(file)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status()
        .map_err(|err| CommandError::failure(format!("cannot launch editor {program}: {err}")))?;
    if status.success() {
        Ok(spec)
    } else {
        Err(CommandError::failure(format!(
            "editor {spec} exited with {status}"
        )))
    }
}

fn algorithm_command(command: &AlgorithmCommand, cli: &Cli, output: Output) -> RunResult {
    match command {
        AlgorithmCommand::Test(args) => algorithm_test(cli, output, args),
        AlgorithmCommand::Run(args) => algorithm_run(cli, output, args),
        AlgorithmCommand::Cases(args) => algorithm_cases(cli, output, args),
        AlgorithmCommand::Interactive { command } => interactive_command(command, cli, output),
    }
}

/// Resolves the operation target for algorithm commands.
fn resolve_algorithm_target(cli: &Cli) -> Result<ResolvedTarget, CommandError> {
    let hints = Hints::from_cli(cli)?;
    let params = serde_json::to_value(hints.target_request())
        .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;
    let resolved = client::call(proto::SESSION_RESOLVE, params)?;
    serde_json::from_value(resolved)
        .map_err(|err| CommandError::failure(format!("cannot decode resolved target: {err}")))
}

fn algorithm_test(cli: &Cli, output: Output, args: &TestArgs) -> RunResult {
    let common = &args.common;
    let params = proto::AlgorithmTestParams {
        target: resolve_operation_target(cli)?,
        problem: common.problem.clone(),
        cases: args.cases.clone(),
        samples: !common.no_samples,
        stdin: common.stdin.clone(),
        stdin_file: common.stdin_file.clone(),
        comparator: args.comparator,
        epsilon: args.epsilon,
        release: common.release,
        language: common.language.clone(),
        profile: common.profile.clone(),
        timeout_ms: common.timeout,
        memory_limit_bytes: common.memory_bytes,
        automatic: false,
        request_id: Some(new_test_request_id()),
        offline: false,
    };
    #[cfg(unix)]
    {
        let label = params
            .problem
            .clone()
            .unwrap_or_else(|| "target".to_owned());
        call_algorithm_test_tracked(output, &params, &label, |out, value| {
            output::emit(out, value, render_test_report);
        })
    }
    #[cfg(not(unix))]
    {
        let value = client::call(
            proto::ALGORITHM_TEST,
            serde_json::to_value(&params)
                .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
        )?;
        output::emit(output, &value, render_test_report);
        Ok(())
    }
}

fn algorithm_run(cli: &Cli, output: Output, args: &RunArgs) -> RunResult {
    let common = &args.common;
    let params = proto::AlgorithmRunParams {
        target: resolve_operation_target(cli)?,
        problem: common.problem.clone(),
        case: args.case.clone(),
        stdin: common.stdin.clone(),
        stdin_file: common.stdin_file.clone(),
        samples: !common.no_samples,
        comparator: None,
        release: common.release,
        language: common.language.clone(),
        profile: common.profile.clone(),
        timeout_ms: common.timeout,
        memory_limit_bytes: common.memory_bytes,
    };
    let value = client::call(
        proto::ALGORITHM_RUN,
        serde_json::to_value(&params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    output::emit(output, &value, render_run_report);
    Ok(())
}

fn algorithm_cases(cli: &Cli, output: Output, args: &CasesArgs) -> RunResult {
    let params = proto::AlgorithmCasesParams {
        target: resolve_algorithm_target(cli)?,
        problem: args.problem.clone(),
        lang: args.lang.clone(),
        materialize: !args.list_only,
        seed: args.seed,
        import_yaml: args.import.clone(),
        import_dir: args.import_dir.clone(),
        all: args.all,
        from_spec: args.from_spec,
    };
    let value = client::call(
        proto::ALGORITHM_CASES,
        serde_json::to_value(&params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    let render = if args.import_dir.is_some() {
        render_cases_import_report
    } else {
        render_cases_report
    };
    output::emit(output, &value, render);
    Ok(())
}

// ---------------------------------------------------------------------------
// `algorithm interactive` (#503)
// ---------------------------------------------------------------------------

fn interactive_command(command: &InteractiveCommand, cli: &Cli, output: Output) -> RunResult {
    match command {
        InteractiveCommand::Run(args) => interactive_run(cli, output, args),
        InteractiveCommand::Replay(args) => interactive_replay(cli, output, args),
        InteractiveCommand::List(args) => interactive_list(cli, output, args),
    }
}

fn interactive_solver_params(
    cli: &Cli,
    solver: &InteractiveSolverArgs,
) -> Result<proto::AlgorithmInteractiveParams, CommandError> {
    Ok(proto::AlgorithmInteractiveParams {
        target: resolve_algorithm_target(cli)?,
        problem: solver.problem.clone(),
        release: solver.release,
        language: solver.language.clone(),
        profile: solver.profile.clone(),
        timeout_ms: solver.timeout,
        memory_limit_bytes: solver.memory_bytes,
    })
}

/// Calls `algorithm.interactive.build` and decodes the solver spec +
/// unit case root. Shared by `run` — `replay` runs daemon-side.
fn interactive_build(
    params: &proto::AlgorithmInteractiveParams,
) -> Result<(crate::interactive::SolverSpec, PathBuf, Value), CommandError> {
    let built = client::call(
        proto::ALGORITHM_INTERACTIVE_BUILD,
        serde_json::to_value(params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    let build_ok = built
        .pointer("/build/ok")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !build_ok {
        let error = built
            .pointer("/build/error")
            .and_then(Value::as_str)
            .unwrap_or("unknown build error");
        return Err(CommandError::failure(format!(
            "solver build failed: {error}"
        )));
    }
    let spec = serde_json::from_value::<crate::interactive::SolverSpec>(
        built
            .get("solver")
            .cloned()
            .ok_or_else(|| CommandError::failure("build report has no solver spec"))?,
    )
    .map_err(|err| CommandError::failure(format!("cannot decode solver spec: {err}")))?;
    let case_root = PathBuf::from(
        built
            .get("case_root")
            .and_then(Value::as_str)
            .ok_or_else(|| CommandError::failure("build report has no case_root"))?,
    );
    Ok((spec, case_root, built))
}

/// Best-effort `interactive.session.event` report so observing TUI
/// clients see this manual session's lifecycle cross-TTY (#504).
/// Failures are ignored — the local session is the source of truth.
#[allow(clippy::too_many_arguments)]
fn emit_interactive_session_event(
    params: &proto::AlgorithmInteractiveParams,
    built: &Value,
    session_id: &str,
    phase: &str,
    verdict: Option<Value>,
    turns: Option<u64>,
    tail: Vec<String>,
    detail: Option<String>,
) {
    let event = proto::InteractiveSessionEventParams {
        target: params.target.clone(),
        session_id: session_id.to_owned(),
        problem: built
            .get("problem")
            .and_then(Value::as_str)
            .map(str::to_owned),
        task: built.get("task").and_then(Value::as_str).map(str::to_owned),
        phase: phase.to_owned(),
        verdict,
        turns,
        tail,
        detail,
    };
    let _ = serde_json::to_value(&event)
        .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))
        .and_then(|value| client::call(proto::INTERACTIVE_SESSION_EVENT, value));
}

/// Transcript lines kept per session-event report — mirrors
/// `tui::model::InteractiveSession::TAIL_CAP`.
const INTERACTIVE_TAIL_CAP: usize = 40;

/// One direction-tagged display line for a transcript turn.
fn interactive_turn_line(turn: &crate::interactive::Turn) -> String {
    let direction = match turn.direction {
        crate::interactive::TurnDirection::Solver => "solver → you",
        crate::interactive::TurnDirection::User => "you → solver",
    };
    let line = turn.text.lines().next().unwrap_or("");
    let shortened: String = line.chars().take(100).collect();
    format!("{direction}: {shortened}")
}

/// Direction-tagged transcript tail for session events, bounded to
/// the last `cap` turns and one display line each.
fn interactive_tail(turns: &[crate::interactive::Turn], cap: usize) -> Vec<String> {
    turns
        .iter()
        .rev()
        .take(cap)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(interactive_turn_line)
        .collect()
}

/// `algorithm interactive run`: manual turn-taking session in this
/// terminal. The transcript is recorded when `--record` is given;
/// the I-28 verdict is `manual_completed` at best — never a PASS.
#[allow(clippy::too_many_lines)] // Setup (cancel flag, stdin pump) plus session teardown form one user-visible operation.
fn interactive_run(cli: &Cli, output: Output, args: &InteractiveRunArgs) -> RunResult {
    use std::io::BufRead as _;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let solver_params = interactive_solver_params(cli, &args.solver)?;
    let (spec, case_root, built) = interactive_build(&solver_params)?;
    // #504: report the session lifecycle so observing TUI clients see
    // this manual run cross-TTY. Best-effort — never blocks the run.
    let session_id = format!(
        "run-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis())
    );
    emit_interactive_session_event(
        &solver_params,
        &built,
        &session_id,
        "started",
        None,
        None,
        Vec::new(),
        None,
    );

    // Ctrl-C/Ctrl-TERM sets the cancel flag; the session loop kills
    // and reaps the solver before returning.
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let flag = Arc::clone(&cancel);
        let _ = signal_hook::flag::register(signal_hook::consts::SIGINT, flag);
        let flag = Arc::clone(&cancel);
        let _ = signal_hook::flag::register(signal_hook::consts::SIGTERM, flag);
    }

    // stdin → UserEvent channel on a reader thread so the session
    // loop stays responsive to solver output, timeout, and cancel.
    let (tx, rx) = std::sync::mpsc::channel::<crate::interactive::UserEvent>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut lock = stdin.lock();
        loop {
            let mut buf = Vec::new();
            match lock.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(crate::interactive::UserEvent::Eof);
                    break;
                }
                Ok(_) => {
                    if tx.send(crate::interactive::UserEvent::Line(buf)).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let mut next_input = move || match rx.recv_timeout(std::time::Duration::from_millis(50)) {
        Ok(event) => event,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => crate::interactive::UserEvent::Tick,
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => crate::interactive::UserEvent::Eof,
    };

    let budget = crate::interactive::SessionBudget {
        overall_timeout: args.solver.timeout.map_or(
            crate::interactive::DEFAULT_OVERALL_TIMEOUT,
            std::time::Duration::from_millis,
        ),
        max_output_bytes: None,
    };
    // #504: stream each recorded turn so observing clients see the
    // transcript grow before the terminal lifecycle event lands. The
    // tail mirrors `interactive_tail`'s cap, oldest lines dropped.
    let mut streamed_turns = 0_u64;
    let mut streamed_tail: Vec<String> = Vec::new();
    let mut turn_observer = |turn: &crate::interactive::Turn| {
        streamed_turns = streamed_turns.saturating_add(1);
        streamed_tail.push(interactive_turn_line(turn));
        let excess = streamed_tail.len().saturating_sub(INTERACTIVE_TAIL_CAP);
        if excess > 0 {
            streamed_tail.drain(..excess);
        }
        emit_interactive_session_event(
            &solver_params,
            &built,
            &session_id,
            "turn",
            None,
            Some(streamed_turns),
            streamed_tail.clone(),
            None,
        );
    };
    let stdout = std::io::stdout();
    let mut display = stdout.lock();
    let mut diagnostics = std::io::stderr();
    let outcome = match crate::interactive::run_manual(
        &spec,
        &budget,
        &mut next_input,
        &mut display,
        &mut diagnostics,
        cancel.as_ref(),
        Some("> "),
        Some(&mut turn_observer),
    ) {
        Ok(outcome) => outcome,
        Err(err) => {
            emit_interactive_session_event(
                &solver_params,
                &built,
                &session_id,
                "failed",
                None,
                None,
                Vec::new(),
                Some(format!("interactive session failed: {err}")),
            );
            return Err(CommandError::failure(format!(
                "interactive session failed: {err}"
            )));
        }
    };

    let verdict = outcome.verdict();
    let mut record_path: Option<PathBuf> = None;
    if let Some(name) = &args.record {
        let case = crate::interactive::InteractiveCaseFile::new(
            name,
            &spec,
            outcome.turns.clone(),
            outcome.end.clone(),
        );
        let path = crate::interactive::save_case(&case_root, &case)
            .map_err(|err| CommandError::failure(format!("cannot record case: {err}")))?;
        record_path = Some(path);
    }
    // #504: terminal lifecycle report — verdict, turn count and a
    // bounded transcript tail for observing clients.
    emit_interactive_session_event(
        &solver_params,
        &built,
        &session_id,
        "finished",
        serde_json::to_value(&verdict).ok(),
        Some(u64::try_from(outcome.turns.len()).unwrap_or(u64::MAX)),
        interactive_tail(&outcome.turns, INTERACTIVE_TAIL_CAP),
        Some(format!(
            "{:?} · {} turns{}",
            outcome.end.reason,
            outcome.turns.len(),
            record_path.as_ref().map_or(String::new(), |path| {
                format!(" · recorded {}", path.display())
            }),
        )),
    );

    let report = json!({
        "verdict": verdict,
        "end": outcome.end,
        "turns": outcome.turns.len(),
        "record": record_path,
        "solver": spec.program,
        "exit": outcome.exit.map(|exit| json!({
            "code": exit.code,
            "signal": exit.signal,
            "killed": exit.killed,
            "wall_time_ms": u64::try_from(exit.wall_time.as_millis()).unwrap_or(u64::MAX),
        })),
    });
    if output == Output::Json {
        output::emit(output, &report, |_| {});
    } else {
        println!(
            "session ended: {:?} ({} turns)",
            outcome.end.reason,
            outcome.turns.len()
        );
        println!(
            "verdict: {} — interactive outcomes never count as PASS",
            serde_json::to_string(&verdict).unwrap_or_else(|_| "unknown".to_owned())
        );
        if let Some(path) = &record_path {
            println!("recorded {}", path.display());
            println!(
                "next: ac algorithm interactive replay --case {}",
                args.record.as_deref().unwrap_or("")
            );
        }
        if let Some(warnings) = built.get("warnings").and_then(Value::as_array) {
            for warning in warnings {
                if let Some(text) = warning.as_str() {
                    println!("warning: {text}");
                }
            }
        }
    }
    Ok(())
}

/// `algorithm interactive replay`: daemon-side deterministic replay of
/// a recorded case; renders the I-28 verdict report.
fn interactive_replay(cli: &Cli, output: Output, args: &InteractiveReplayArgs) -> RunResult {
    let params = proto::AlgorithmInteractiveReplayParams {
        solver: interactive_solver_params(cli, &args.solver)?,
        case: args.case.clone(),
        turn_timeout_ms: args.turn_timeout,
        overall_timeout_ms: args.solver.timeout,
    };
    let value = client::call(
        proto::ALGORITHM_INTERACTIVE_REPLAY,
        serde_json::to_value(&params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    output::emit(output, &value, render_interactive_report);
    Ok(())
}

/// `algorithm interactive list`: recorded interactive case names.
fn interactive_list(cli: &Cli, output: Output, args: &InteractiveListArgs) -> RunResult {
    let params = proto::AlgorithmInteractiveListParams {
        target: resolve_algorithm_target(cli)?,
        problem: args.problem.clone(),
    };
    let value = client::call(
        proto::ALGORITHM_INTERACTIVE_LIST,
        serde_json::to_value(&params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    output::emit(output, &value, |value| {
        let problem = value["problem"].as_str().unwrap_or("?");
        let cases = value["cases"].as_array().cloned().unwrap_or_default();
        if cases.is_empty() {
            println!("no interactive cases under {problem}/testcases/interactive/");
        } else {
            println!("interactive cases for {problem}:");
            for case in cases {
                println!("  {}", case.as_str().unwrap_or("?"));
            }
        }
    });
    Ok(())
}

fn render_interactive_report(value: &Value) {
    let verdict = &value["verdict"];
    match verdict {
        Value::String(label) => println!("verdict: {label}"),
        Value::Object(map) => {
            for (kind, detail) in map {
                println!("verdict: {kind}");
                if let Some(obj) = detail.as_object() {
                    if let Some(turn) = obj.get("turn") {
                        println!("  turn: {turn}");
                    }
                    if let Some(text) = obj.get("detail") {
                        println!("  detail: {text}");
                    }
                }
            }
        }
        _ => println!("verdict: {verdict}"),
    }
    println!(
        "turns: {}/{} reproduced",
        value["turns_matched"].as_u64().unwrap_or(0),
        value["turns_total"].as_u64().unwrap_or(0)
    );
    if let Some(deviation) = value.get("deviation") {
        println!(
            "deviation: {} at turn {} ({})",
            deviation["reason"].as_str().unwrap_or("?"),
            deviation["turn"].as_u64().unwrap_or(0),
            deviation["direction"].as_str().unwrap_or("?")
        );
        if let Some(expected) = deviation["expected_preview"].as_str() {
            println!("  expected: {expected}");
        }
        if let Some(actual) = deviation["actual_preview"].as_str() {
            println!("  actual:   {actual}");
        }
    }
    if value["solver_hash_matches"] == Value::Bool(false) {
        println!("warning: solver binary differs from the recorded hash");
    }
    if let Some(interactor) = value.get("interactor") {
        println!(
            "interactor boundary: {} {} (executed: {})",
            interactor["kind"].as_str().unwrap_or("?"),
            interactor["path"].as_str().unwrap_or(""),
            interactor["executed"].as_bool().unwrap_or(false)
        );
    }
    if let Some(warnings) = value.get("warnings").and_then(Value::as_array) {
        for warning in warnings {
            if let Some(text) = warning.as_str() {
                println!("warning: {text}");
            }
        }
    }
    println!("note: interactive verdicts never count as PASS and never trigger submission");
}

fn heuristic_command(command: &HeuristicCommand, cli: &Cli, output: Output) -> RunResult {
    match command {
        HeuristicCommand::Eval(args) => heuristic_eval(cli, output, args),
        HeuristicCommand::Experiments => {
            // Scope to the resolved session when one is unambiguous;
            // otherwise list everything (experiments are global state).
            let session = resolve_target(cli)
                .ok()
                .map(|target| target.session.to_string());
            let params = proto::HeuristicExperimentsParams { session };
            let value = client::call(
                proto::HEURISTIC_EXPERIMENTS,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, render_heuristic_experiments);
            Ok(())
        }
        HeuristicCommand::Compare(args) => {
            let experiment = resolve_experiment_id(cli, args.experiment.as_deref())?;
            let params = proto::HeuristicCompareParams {
                experiment,
                baseline: args.baseline.clone(),
                baseline_experiment: args.baseline_experiment.clone(),
            };
            let value = client::call(
                proto::HEURISTIC_COMPARE,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, render_heuristic_compare);
            Ok(())
        }
        HeuristicCommand::Promote {
            experiment,
            candidate,
        } => {
            let experiment = resolve_experiment_id(cli, experiment.as_deref())?;
            let params = proto::HeuristicPromoteParams {
                experiment,
                candidate: candidate.clone(),
            };
            let value = client::call(
                proto::HEURISTIC_PROMOTE,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, render_heuristic_promote);
            Ok(())
        }
        HeuristicCommand::Selection { experiment } => {
            let experiment = resolve_experiment_id(cli, experiment.as_deref())?;
            let params = proto::HeuristicExperimentParams { experiment };
            let value = client::call(
                proto::HEURISTIC_SELECTION,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, render_heuristic_selection);
            Ok(())
        }
        HeuristicCommand::Submit(args) => heuristic_submit(cli, output, args),
        HeuristicCommand::Submissions { experiment } => {
            let experiment = resolve_experiment_id(cli, experiment.as_deref())?;
            let params = proto::HeuristicExperimentParams { experiment };
            let value = client::call(
                proto::HEURISTIC_SUBMISSIONS,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, render_heuristic_submissions);
            Ok(())
        }
        HeuristicCommand::Toolset { command } => toolset_command(command, cli, output),
        HeuristicCommand::Seeds { command } => seeds_command(command, output),
        HeuristicCommand::Experiment { command } => experiment_command(command, cli, output),
    }
}

fn toolset_command(command: &ToolsetCommand, cli: &Cli, output: Output) -> RunResult {
    match command {
        ToolsetCommand::Prepare(args) => {
            let contest = match &args.contest {
                Some(slug) => slug.clone(),
                None => infer_contest_slug(cli)?,
            };
            let params = proto::HeuristicToolsetPrepareParams {
                contest,
                problem: args.problem.clone(),
                score_direction: match args.score_direction {
                    ScoreDirectionArg::Max => ac_heuristic::toolset::ScoreDirection::Maximize,
                    ScoreDirectionArg::Min => ac_heuristic::toolset::ScoreDirection::Minimize,
                },
                score_kind: match args.score_kind {
                    ScoreKindArg::Absolute => ac_heuristic::toolset::ScoreKind::Absolute,
                    ScoreKindArg::Relative => ac_heuristic::toolset::ScoreKind::RelativeReference,
                },
                protocol: args.protocol.map(|protocol| match protocol {
                    ProtocolArg::Batch => ac_heuristic::toolset::ToolProtocol::Batch,
                    ProtocolArg::Interactive => ac_heuristic::toolset::ToolProtocol::Interactive,
                }),
                time_limit_ms: args.time_limit_ms,
                memory_limit_mb: args.memory_limit_mb,
                seeds_version: args.seeds_version.clone(),
                archive_url: args.archive_url.clone(),
                expected_sha256: args.expected_sha256.clone(),
                rebuild: args.rebuild,
                web_visualizer: args.web_visualizer.clone(),
            };
            let value = client::call(
                proto::HEURISTIC_TOOLSETS_PREPARE,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, render_toolset_prepare);
            Ok(())
        }
        ToolsetCommand::List { contest } => {
            let params = proto::HeuristicToolsetsParams {
                contest: contest.clone(),
            };
            let value = client::call(
                proto::HEURISTIC_TOOLSETS_LIST,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, render_toolsets);
            Ok(())
        }
    }
}

/// Infers the contest slug from the resolved heuristic session, so a
/// joined AHC session does not repeat `--contest` on every toolset
/// command. Sessions without a contest binding (or of another kind)
/// still require the explicit flag.
fn infer_contest_slug(cli: &Cli) -> Result<String, CommandError> {
    let target = resolve_target(cli)?;
    if target.kind != CompetitionKind::Heuristic {
        return Err(CommandError::usage(format!(
            "session `{}` is not heuristic; pass --contest <SLUG>",
            target.session
        )));
    }
    target.contest.ok_or_else(|| {
        CommandError::usage("--contest is required: the resolved session has no contest binding")
    })
}

/// Resolves an optional toolset id: the explicit value wins; otherwise
/// the single `ready` toolset is used. Zero or several ready toolsets
/// are usage errors that name the candidates — never a guess.
fn resolve_toolset_id(explicit: Option<&str>) -> Result<String, CommandError> {
    if let Some(id) = explicit {
        return Ok(id.to_owned());
    }
    let params = proto::HeuristicToolsetsParams { contest: None };
    let value = client::call(
        proto::HEURISTIC_TOOLSETS_LIST,
        serde_json::to_value(&params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    let ready: Vec<String> = value["toolsets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["status"].as_str() == Some("ready"))
        .filter_map(|t| t["id"].as_str().map(str::to_owned))
        .collect();
    match ready.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(CommandError::usage(
            "no ready toolsets; pass --toolset <ID> (`ac heuristic toolset list`)",
        )),
        many => Err(CommandError::usage(format!(
            "multiple ready toolsets; pass --toolset <ID>: {}",
            many.join(", ")
        ))),
    }
}

/// Resolves an optional experiment id: the explicit value wins;
/// otherwise the single experiment visible from the resolved session
/// (or globally when no heuristic session resolves) is used. Zero or
/// several experiments are usage errors naming the candidates.
fn resolve_experiment_id(cli: &Cli, explicit: Option<&str>) -> Result<String, CommandError> {
    if let Some(id) = explicit {
        return Ok(id.to_owned());
    }
    // Scope to the resolved session only when it is a heuristic one;
    // algorithm sessions own no experiments.
    let session = resolve_target(cli)
        .ok()
        .filter(|target| target.kind == CompetitionKind::Heuristic)
        .map(|target| target.session.to_string());
    let params = proto::HeuristicExperimentsParams { session };
    let value = client::call(
        proto::HEURISTIC_EXPERIMENTS,
        serde_json::to_value(&params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    let ids: Vec<String> = value["experiments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["id"].as_str().map(str::to_owned))
        .collect();
    match ids.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(CommandError::usage(
            "no experiments found; pass an experiment id (`ac heuristic experiments`)",
        )),
        many => Err(CommandError::usage(format!(
            "ambiguous experiment; pass an id explicitly: {}",
            many.join(", ")
        ))),
    }
}

fn seeds_command(command: &SeedsCommand, output: Output) -> RunResult {
    match command {
        SeedsCommand::Define(args) => {
            let spec_count = usize::from(args.range.is_some())
                + usize::from(args.values.is_some())
                + usize::from(args.file.is_some());
            if spec_count != 1 {
                return Err(CommandError::usage(
                    "exactly one of --range, --values, or --file is required",
                ));
            }
            let spec = if let Some(range) = &args.range {
                proto::SeedSpecParams::Range {
                    start: range[0],
                    end: range[1],
                    step: range[2],
                }
            } else if let Some(values) = &args.values {
                proto::SeedSpecParams::Values {
                    values: values.clone(),
                }
            } else {
                proto::SeedSpecParams::File {
                    path: args.file.clone().expect("file checked above"),
                }
            };
            let toolset = resolve_toolset_id(args.toolset.as_deref())?;
            let params = proto::HeuristicSeedDefineParams {
                toolset,
                kind: match args.kind {
                    SeedKindArg::Train => proto::SeedKindName::Train,
                    SeedKindArg::Eval => proto::SeedKindName::Eval,
                },
                spec,
            };
            let value = client::call(
                proto::HEURISTIC_SEEDS_DEFINE,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, render_seed_set);
            Ok(())
        }
        SeedsCommand::List { toolset, kind } => {
            let toolset = resolve_toolset_id(toolset.as_deref())?;
            let params = proto::HeuristicSeedsParams {
                toolset,
                kind: kind.map(|kind| match kind {
                    SeedKindArg::Train => proto::SeedKindName::Train,
                    SeedKindArg::Eval => proto::SeedKindName::Eval,
                }),
            };
            let value = client::call(
                proto::HEURISTIC_SEEDS_LIST,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, render_seed_sets);
            Ok(())
        }
    }
}

fn experiment_command(command: &ExperimentCommand, cli: &Cli, output: Output) -> RunResult {
    match command {
        ExperimentCommand::Define(args) => experiment_define(args, cli, output),
        ExperimentCommand::Manifest { experiment } => {
            let experiment = resolve_experiment_id(cli, experiment.as_deref())?;
            let params = proto::HeuristicManifestParams { experiment };
            let value = client::call(
                proto::HEURISTIC_MANIFEST,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, render_manifest);
            Ok(())
        }
        ExperimentCommand::Verify { experiment } => {
            let experiment = resolve_experiment_id(cli, experiment.as_deref())?;
            let params = proto::HeuristicManifestParams { experiment };
            let value = client::call(
                proto::HEURISTIC_VERIFY,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )?;
            output::emit(output, &value, render_verify);
            Ok(())
        }
    }
}

/// `experiment define`: resolves `--candidate`/`--solver`/`--build`/
/// `--param` pairs into candidate specs and calls the daemon.
fn experiment_define(args: &ExperimentDefineArgs, cli: &Cli, output: Output) -> RunResult {
    let candidates = parse_candidates(&args.candidates)?;
    let toolset = resolve_toolset_id(args.toolset.as_deref())?;
    let solvers: std::collections::BTreeMap<String, PathBuf> =
        parse_id_path_pairs(&args.solvers, "--solver")?
            .into_iter()
            .collect();
    let builds = parse_build_specs(&args.builds)?;
    let mut parameters: std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, String>,
    > = std::collections::BTreeMap::new();
    for entry in &args.params {
        let mut parts = entry.splitn(3, '=');
        let (Some(id), Some(key), Some(value)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(CommandError::usage(format!(
                "--param expects ID=KEY=VALUE, got `{entry}`"
            )));
        };
        parameters
            .entry(id.to_owned())
            .or_default()
            .insert(key.to_owned(), value.to_owned());
    }
    let specs = candidates
        .iter()
        .map(|(id, source)| proto::HeuristicCandidateSpec {
            id: id.clone(),
            source: source.clone(),
            solver: solvers.get(id).cloned(),
            build: builds.get(id).cloned(),
            parameters: parameters.remove(id).unwrap_or_default(),
            git_commit: None,
            snapshot: args.snapshot.map(|snapshot| match snapshot {
                SnapshotArg::Reference => {
                    ac_heuristic::experiment::snapshot::SnapshotMode::Reference
                }
                SnapshotArg::Copy => ac_heuristic::experiment::snapshot::SnapshotMode::Copy,
            }),
        })
        .collect::<Vec<_>>();
    if let Some(unknown) = parameters.keys().next() {
        return Err(CommandError::usage(format!(
            "--param references unknown candidate `{unknown}`"
        )));
    }
    if let Some(unknown) = solvers
        .keys()
        .find(|id| !candidates.iter().any(|(cid, _)| cid == *id))
    {
        return Err(CommandError::usage(format!(
            "--solver references unknown candidate `{unknown}`"
        )));
    }
    if let Some(unknown) = builds
        .keys()
        .find(|id| !candidates.iter().any(|(cid, _)| cid == *id))
    {
        return Err(CommandError::usage(format!(
            "--build references unknown candidate `{unknown}`"
        )));
    }
    if let Some(id) = builds.keys().find(|id| solvers.contains_key(*id)) {
        return Err(CommandError::usage(format!(
            "candidate `{id}` sets both --solver and --build"
        )));
    }
    let params = proto::HeuristicExperimentDefineParams {
        id: args.id.clone(),
        session: cli.session.as_ref().map(ToString::to_string),
        problem: args.problem.clone(),
        toolset,
        seed_sets: args.seed_sets.clone(),
        candidates: specs,
    };
    let value = client::call(
        proto::HEURISTIC_EXPERIMENTS_DEFINE,
        serde_json::to_value(&params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    output::emit(output, &value, render_experiment_define);
    Ok(())
}

/// Parses `--candidate` entries into ordered `(id, path)` pairs: either
/// `ID=PATH`, or a bare `PATH` whose id is the file stem
/// (`src/a.rs` → `a`).
fn parse_candidates(entries: &[String]) -> Result<Vec<(String, PathBuf)>, CommandError> {
    entries
        .iter()
        .map(|entry| {
            if let Some((id, path)) = entry.split_once('=') {
                if id.is_empty() || path.is_empty() {
                    return Err(CommandError::usage(format!(
                        "--candidate expects ID=PATH or a file path, got `{entry}`"
                    )));
                }
                return Ok((id.to_owned(), PathBuf::from(path)));
            }
            let path = PathBuf::from(entry);
            let id = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .filter(|stem| !stem.is_empty())
                .ok_or_else(|| {
                    CommandError::usage(format!(
                        "--candidate expects ID=PATH or a file path, got `{entry}`"
                    ))
                })?;
            Ok((id.to_owned(), path))
        })
        .collect()
}

/// Parses repeatable `ID=PATH` arguments into an ordered map; rejects
/// malformed entries and duplicate ids.
fn parse_id_path_pairs(
    entries: &[String],
    flag: &str,
) -> Result<Vec<(String, PathBuf)>, CommandError> {
    let mut pairs = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some((id, path)) = entry.split_once('=') else {
            return Err(CommandError::usage(format!(
                "{flag} expects ID=PATH, got `{entry}`"
            )));
        };
        if id.is_empty() || path.is_empty() {
            return Err(CommandError::usage(format!(
                "{flag} expects ID=PATH, got `{entry}`"
            )));
        }
        pairs.push((id.to_owned(), PathBuf::from(path)));
    }
    Ok(pairs)
}

/// Parses `--build` entries (`ID` or `ID=auto|rustc|cargo`) into
/// per-candidate compile specs; a bare `ID` uses the default spec.
fn parse_build_specs(
    entries: &[String],
) -> Result<
    std::collections::BTreeMap<String, ac_heuristic::experiment::solver_build::SolverBuildSpec>,
    CommandError,
> {
    use ac_heuristic::experiment::build::SolverBuildMode;
    use ac_heuristic::experiment::solver_build::SolverBuildSpec;

    let mut specs = std::collections::BTreeMap::new();
    for entry in entries {
        let (id, mode) = match entry.split_once('=') {
            Some((id, mode)) => (id, Some(mode)),
            None => (entry.as_str(), None),
        };
        if id.is_empty() {
            return Err(CommandError::usage(format!(
                "--build expects ID[=MODE], got `{entry}`"
            )));
        }
        let mode = match mode {
            None | Some("auto") => SolverBuildMode::Auto,
            Some("rustc") => SolverBuildMode::Rustc,
            Some("cargo") => SolverBuildMode::Cargo,
            Some(other) => {
                return Err(CommandError::usage(format!(
                    "--build mode must be auto|rustc|cargo, got `{other}`"
                )));
            }
        };
        specs.insert(
            id.to_owned(),
            SolverBuildSpec {
                mode,
                ..SolverBuildSpec::default()
            },
        );
    }
    Ok(specs)
}

/// `heuristic submit`: resolves the session, then lets the daemon
/// verify the pinned source fingerprint and run the submission
/// pipeline with the experiment/candidate linkage.
fn heuristic_submit(cli: &Cli, output: Output, args: &HeuristicSubmitArgs) -> RunResult {
    let hints = Hints::from_cli(cli)?;
    let params = serde_json::to_value(hints.target_request())
        .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;
    let resolved = client::call(proto::SESSION_RESOLVE, params)?;
    let target: ResolvedTarget = serde_json::from_value(resolved)
        .map_err(|err| CommandError::failure(format!("cannot decode target: {err}")))?;
    let experiment = resolve_experiment_id(cli, args.experiment.as_deref())?;
    let params = proto::HeuristicSubmitParams {
        target,
        experiment,
        candidate: args.candidate.clone(),
        language: args.language.clone(),
        problem: args.problem.clone(),
        division: args.division.map(ac_session::rules::Division::from),
    };
    let value = client::call(
        proto::HEURISTIC_SUBMIT,
        serde_json::to_value(&params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    output::emit(output, &value, render_heuristic_submit);
    Ok(())
}

/// `heuristic eval`: asynchronous by default (#77) — the daemon
/// orchestrates the run and the request returns a run target
/// immediately. `--wait` polls until terminal (the synchronous mode);
/// `--status`/`--cancel` inspect or stop the run.
fn heuristic_eval(cli: &Cli, output: Output, args: &EvalArgs) -> RunResult {
    let experiment = resolve_experiment_id(cli, args.experiment.as_deref())?;
    if args.status || args.cancel {
        let method = if args.status {
            proto::HEURISTIC_EVAL_STATUS
        } else {
            proto::HEURISTIC_EVAL_CANCEL
        };
        let params = proto::HeuristicExperimentParams { experiment };
        let value = client::call(
            method,
            serde_json::to_value(&params)
                .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
        )?;
        let render = if args.status {
            render_heuristic_eval_status
        } else {
            render_heuristic_eval_cancel
        };
        output::emit(output, &value, render);
        return Ok(());
    }

    let params = proto::HeuristicEvalParams {
        experiment,
        holdout: args.holdout,
        candidates: args.candidates.clone(),
    };
    let value = client::call(
        proto::HEURISTIC_EVAL,
        serde_json::to_value(&params)
            .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
    )?;
    // `--wait`: poll the run target until the experiment settles.
    if args.wait && value["status"].as_str() == Some("running") {
        if let Some(target) = value["target"].as_str() {
            let status = wait_for_eval(target)?;
            output::emit(output, &status, render_heuristic_eval_status);
            return Ok(());
        }
    }
    output::emit(output, &value, render_heuristic_eval);
    Ok(())
}

/// Polls `heuristic.eval.status` until the experiment reaches a
/// terminal state or the orchestrator reports a terminal phase.
/// Progress goes to stderr so `--json` stdout stays a single document.
fn wait_for_eval(target: &str) -> Result<Value, CommandError> {
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let params = proto::HeuristicExperimentParams {
            experiment: target.to_owned(),
        };
        let status = client::call(
            proto::HEURISTIC_EVAL_STATUS,
            serde_json::to_value(&params)
                .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
        )?;
        let state = status["status"].as_str().unwrap_or("unknown");
        let counts = &status["counts"];
        let count = |key: &str| counts[key].as_u64().unwrap_or(0);
        let terminal = count("completed") + count("failed") + count("cancelled");
        eprintln!(
            "eval {}: {} — {}/{} trials terminal, {} running, {} pending",
            target,
            state,
            terminal,
            count("total"),
            count("running"),
            count("pending"),
        );
        let phase = status["run"]["phase"].as_str().unwrap_or("running");
        if matches!(state, "completed" | "failed" | "cancelled")
            || matches!(phase, "finished" | "cancelled" | "failed")
        {
            return Ok(status);
        }
    }
}

fn submit_command(command: &SubmitCommand, cli: &Cli, output: Output) -> RunResult {
    match command {
        SubmitCommand::Preview {
            source,
            language,
            problem,
            copy,
        } => submit_preview(
            cli,
            output,
            source.clone(),
            language.as_deref(),
            problem.clone(),
            *copy,
        ),
        SubmitCommand::Evaluate {
            source,
            language,
            problem,
        } => submit_evaluate(
            cli,
            output,
            source.clone(),
            language.as_deref(),
            problem.clone(),
        ),
        SubmitCommand::Send {
            source,
            language,
            problem,
            confirm_override,
            watch,
        } => {
            let value = submit_send(
                cli,
                source.clone(),
                language.as_deref(),
                problem.clone(),
                *confirm_override,
            )?;
            if *watch {
                if let Some(id) = value["submission"]["id"].as_str() {
                    let status = wait_for_submission(id)?;
                    let combined = json!({ "send": value, "status": status });
                    output::emit(output, &combined, render_submit_send_watch);
                    return Ok(());
                }
            }
            output::emit(output, &value, render_submit_send);
            Ok(())
        }
        SubmitCommand::Status { id, watch } => {
            let id = match id {
                Some(id) => id.clone(),
                None => latest_submission_id(cli)?,
            };
            if *watch {
                let status = wait_for_submission(&id)?;
                output::emit(output, &status, render_submit_status);
            } else {
                let value = client::call(proto::SUBMIT_STATUS, json!({ "id": id }))?;
                output::emit(output, &value, render_submit_status);
            }
            Ok(())
        }
        SubmitCommand::List => {
            let hints = Hints::from_cli(cli)?;
            let params = serde_json::to_value(hints.target_request())
                .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;
            let resolved = client::call(proto::SESSION_RESOLVE, params)?;
            let value = client::call(proto::SUBMIT_LIST, json!({ "target": resolved }))?;
            output::emit(output, &value, render_submit_list);
            Ok(())
        }
    }
}

fn results_command(command: &ResultsCommand, cli: &Cli, output: Output) -> RunResult {
    match command {
        ResultsCommand::List => resolve_then_call(cli, output, proto::RESULTS_LIST, false, None),
        ResultsCommand::Show { id: _ } => {
            resolve_then_call(cli, output, proto::RESULTS_SHOW, false, None)
        }
    }
}

// ---------------------------------------------------------------------------
// Auth commands (#73): the cookie value arrives via stdin only — never
// argv — and crosses IPC to the daemon's shared client.
// ---------------------------------------------------------------------------

fn auth_command(command: &AuthCommand, output: Output) -> RunResult {
    match command {
        AuthCommand::Login(args) => browser_login_command(output, args),
        AuthCommand::Import => {
            let cookie = crate::auth::read_cookie_input()?;
            let params = serde_json::to_value(proto::AuthImportParams { cookie })
                .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;
            let value = client::call(proto::AUTH_IMPORT, params)?;
            output::emit(output, &value, render_auth_report);
            Ok(())
        }
        AuthCommand::Status => {
            let value = client::call(proto::AUTH_STATUS, Value::Null)?;
            output::emit(output, &value, render_auth_report);
            Ok(())
        }
        AuthCommand::Logout => {
            let value = client::call(proto::AUTH_LOGOUT, Value::Null)?;
            output::emit(output, &value, |v| {
                println!("state        {}", v["state"].as_str().unwrap_or("?"));
                println!("stored       false");
            });
            Ok(())
        }
    }
}

/// Conventional solver entrypoints probed when `submit` gets no
/// explicit file and no `--file` hint: `<cwd>/src/main.rs` first, then
/// `<cwd>/main.rs` (a terminal inside the problem directory).
fn default_submit_source(cwd: &std::path::Path) -> Option<PathBuf> {
    [cwd.join("src").join("main.rs"), cwd.join("main.rs")]
        .into_iter()
        .find(|path| path.is_file())
}

/// Maps a source-file extension to a submit-form language pattern.
/// Only unambiguous names are mapped; anything else falls back to the
/// `rust` default and `--language` remains the explicit override.
pub(crate) fn language_for_path(path: &std::path::Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    Some(match ext {
        "rs" => "rust",
        "py" | "pyi" => "python",
        "cpp" | "cc" | "cxx" | "c++" => "c++",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "go" => "go",
        "rb" => "ruby",
        "js" | "mjs" | "cjs" => "javascript",
        "scala" => "scala",
        "swift" => "swift",
        "hs" => "haskell",
        "jl" => "julia",
        "dart" => "dart",
        "php" => "php",
        "pl" | "pm" => "perl",
        "fs" | "fsx" => "f#",
        "ex" | "exs" => "elixir",
        "clj" | "cljs" => "clojure",
        "lua" => "lua",
        _ => return None,
    })
}

/// Resolves the submit target conservatively, then wraps it with the
/// language/problem overrides into [`proto::SubmitParams`] for
/// `submit.preview`/`submit.send`.
fn submit_params(
    cli: &Cli,
    source: Option<PathBuf>,
    language: Option<&str>,
    problem: Option<String>,
) -> Result<serde_json::Value, CommandError> {
    let hints = Hints::from_cli(cli)?;
    // Source precedence: explicit arg → `--file` hint → the
    // conventional `<cwd>/src/main.rs`/`main.rs` entrypoint.
    let source = source
        .or_else(|| hints.editing_file.clone())
        .or_else(|| default_submit_source(&hints.cwd));
    let language = language
        .map(str::to_owned)
        .or_else(|| {
            source
                .as_deref()
                .and_then(language_for_path)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "rust".to_owned());
    let request = hints.submit_request(source.clone());
    let params = serde_json::to_value(&request)
        .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;
    let resolved = client::call(proto::SESSION_RESOLVE_SUBMIT, params.clone());
    let target = match resolved {
        Ok(value) => proto::SubmitTargetSelector::Session(
            serde_json::from_value(value)
                .map_err(|err| CommandError::failure(format!("cannot decode target: {err}")))?,
        ),
        Err(submit_err) => {
            // #535: sessionless work units submit through their own
            // binding — official attachment, recorded source, stable
            // unit id — so fall back to binding-first unit resolution
            // before reporting the session failure.
            let unit = client::call(proto::WORK_UNIT_RESOLVE, params).map_err(|_| submit_err)?;
            let unit: ac_session::resolve::ResolvedUnitTarget = serde_json::from_value(unit)
                .map_err(|err| {
                    CommandError::failure(format!("cannot decode unit target: {err}"))
                })?;
            // A relative source hint resolves against the client cwd;
            // the daemon applies the same project-relative rule to
            // binding-recorded paths.
            let source = source.map(|path| {
                if path.is_absolute() {
                    path
                } else {
                    hints.cwd.join(path)
                }
            });
            proto::SubmitTargetSelector::Unit(proto::UnitSubmitTarget {
                target: Box::new(unit),
                source,
            })
        }
    };
    serde_json::to_value(proto::SubmitParams {
        target,
        language,
        problem,
        expected_sha256: None,
        expected_byte_length: None,
        intent: None,
        confirm_override: false,
    })
    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))
}

/// `submit preview`: the daemon fixes the exact bytes, resolves the
/// live language, and returns the full confirmation view. `--copy`
/// puts the exact payload on the clipboard (byte-identical; never
/// transcoded).
fn submit_preview(
    cli: &Cli,
    output: Output,
    source: Option<PathBuf>,
    language: Option<&str>,
    problem: Option<String>,
    copy: bool,
) -> RunResult {
    let params = submit_params(cli, source, language, problem)?;
    let value = client::call(proto::SUBMIT_PREVIEW, params)?;
    if copy {
        let text = value["copy_text"].as_str().ok_or_else(|| {
            CommandError::usage("submission payload is not valid UTF-8; cannot copy")
        })?;
        copy_to_clipboard(text).map_err(CommandError::failure)?;
        eprintln!("copied {} bytes to clipboard", text.len());
    }
    output::emit(output, &value, render_submit_preview);
    Ok(())
}

/// `submit evaluate`: read-only policy evaluation (§7, I-22) — never
/// sends and never mutates automation state.
fn submit_evaluate(
    cli: &Cli,
    output: Output,
    source: Option<PathBuf>,
    language: Option<&str>,
    problem: Option<String>,
) -> RunResult {
    let mut params = submit_params(cli, source, language, problem)?;
    params["intent"] = json!("explicit");
    let value = client::call(proto::SUBMIT_EVALUATE, params)?;
    output::emit(output, &value, render_submit_evaluate);
    Ok(())
}

/// `submit send`: plan → persist intent → single POST attempt through
/// the daemon's submission pipeline. Returns the daemon result so the
/// caller can extend it (`--watch`).
fn submit_send(
    cli: &Cli,
    source: Option<PathBuf>,
    language: Option<&str>,
    problem: Option<String>,
    confirm_override: bool,
) -> Result<Value, CommandError> {
    let mut params = submit_params(cli, source, language, problem)?;
    params["confirm_override"] = json!(confirm_override);
    ensure_browser_challenge(&params)?;
    client::call(proto::SUBMIT_SEND, params)
}

/// Preflights the submit form's browser challenge (issue #494): when
/// `AtCoder` requires Turnstile and no extension poller is paired, the
/// pairing URL is opened in a supported browser so the subsequent send
/// can mint a token. The send itself waits for the pairing to land.
fn ensure_browser_challenge(params: &Value) -> Result<(), CommandError> {
    let preview = client::call(proto::SUBMIT_PREVIEW, params.clone())?;
    maybe_open_service_pairing(&preview);
    Ok(())
}

/// Opens the service pairing URL when the previewed submit form requires
/// Turnstile and no extension poller has been seen recently.
fn maybe_open_service_pairing(preview: &Value) {
    let challenge = &preview["challenge"];
    if challenge["required"].as_bool() != Some(true) || challenge["paired"].as_bool() == Some(true)
    {
        return;
    }
    eprintln!("submit requires a browser challenge (Cloudflare Turnstile)");
    eprintln!("pairing the 'ac AtCoder session bridge' extension…");
    open_service_pairing();
}

/// Opens this project's daemon bridge pairing URL in a browser that can
/// host the extension, mirroring `ac login`'s browser selection. The
/// content script pairs on page load — no clicks required.
fn open_service_pairing() {
    let Ok(project) = ac_services::paths::ProjectPaths::resolve_current() else {
        return;
    };
    let Some(url) = crate::browser::bridge::service_pairing_url(&project.ac_dir) else {
        eprintln!("no daemon bridge pairing is available; run `ac login` once first");
        return;
    };
    let opened = match crate::browser::auth::detect_default_browser() {
        crate::browser::auth::DefaultBrowser::Supported { .. } => {
            crate::browser::auth::open_url(&url).is_ok()
        }
        _ => match crate::browser::auth::installed_fallback_browser() {
            Some((bundle_id, _)) => {
                crate::browser::auth::open_url_in_browser(bundle_id, &url).is_ok()
            }
            None => crate::browser::auth::open_url(&url).is_ok(),
        },
    };
    if !opened {
        eprintln!("could not open the pairing page automatically; open {url} manually");
    }
}

/// `submit status --watch`: polls until the submission reaches a
/// terminal state (`final`/`not_accepted`); progress goes to stderr so
/// `--json` stdout stays a single document.
fn wait_for_submission(id: &str) -> Result<Value, CommandError> {
    loop {
        let value = client::call(proto::SUBMIT_STATUS, json!({ "id": id }))?;
        let state = value["submission"]["state"].as_str().unwrap_or("?");
        eprintln!("submission {id}: {state}");
        if matches!(state, "final" | "not_accepted") {
            return Ok(value);
        }
        std::thread::sleep(std::time::Duration::from_secs(3));
    }
}

/// `submit status` without an id: the resolved session's latest
/// submission (the list is oldest-first).
fn latest_submission_id(cli: &Cli) -> Result<String, CommandError> {
    let hints = Hints::from_cli(cli)?;
    let params = serde_json::to_value(hints.target_request())
        .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;
    let resolved = client::call(proto::SESSION_RESOLVE, params)?;
    let value = client::call(proto::SUBMIT_LIST, json!({ "target": resolved }))?;
    value["submissions"]
        .as_array()
        .and_then(|entries| entries.last())
        .and_then(|entry| entry["id"].as_str().map(str::to_owned))
        .ok_or_else(|| {
            CommandError::usage("no submissions in the resolved session; pass a submission id")
        })
}

/// Copies `text` verbatim to the system clipboard: `pbcopy` on macOS,
/// `xclip`/`xsel`/`wl-copy` on Linux, `clip` on Windows (spike #14).
/// The first available tool wins; tools that exit non-zero or reject
/// the write are skipped.
fn copy_to_clipboard(text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    const CANDIDATES: &[(&str, &[&str])] = &[
        ("pbcopy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
        ("wl-copy", &[]),
        ("clip", &[]),
    ];
    let mut last_err = "no clipboard tool found".to_owned();
    for (program, args) in CANDIDATES {
        let Ok(mut child) = Command::new(program)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        let mut stdin = child.stdin.take().expect("piped stdin");
        let write_result = stdin
            .write_all(text.as_bytes())
            .and_then(|()| stdin.flush());
        drop(stdin);
        match child.wait() {
            Ok(status) if status.success() && write_result.is_ok() => return Ok(()),
            Ok(_) => last_err = format!("{program} exited unsuccessfully"),
            Err(err) => last_err = format!("{program}: {err}"),
        }
    }
    Err(last_err)
}

// ---------------------------------------------------------------------------
// Daemon commands.
// ---------------------------------------------------------------------------

fn daemon_command(command: Option<&DaemonCommand>, output: Output) -> RunResult {
    match command {
        // Bare `ac daemon` runs the daemon in the foreground.
        None => crate::daemon::run(),
        Some(DaemonCommand::Status) => {
            let value = match client::probe_call(proto::PING, Value::Null)? {
                Some(pong) => {
                    let sessions =
                        client::probe_call(proto::SESSION_LIST, Value::Null)?.and_then(|v| {
                            serde_json::from_value::<SessionList>(v)
                                .ok()
                                .map(|list| list.sessions.len())
                        });
                    json!({
                        "running": true,
                        "version": pong["version"],
                        "build": pong["build"],
                        "client_version": env!("CARGO_PKG_VERSION"),
                        "client_build": client::BUILD_ID,
                        "stale": client::daemon_version_stale(pong["version"].as_str())
                            || client::daemon_build_stale(pong["build"].as_str()),
                        "pid": pong["pid"],
                        "sessions": sessions,
                        "activity": pong["activity"],
                        "state": pong["state"],
                        "state_root_mismatch": client::daemon_state_root_mismatch(&pong),
                    })
                }
                None => json!({ "running": false }),
            };
            output::emit(output, &value, |v| {
                if v["running"].as_bool() == Some(true) {
                    println!(
                        "daemon running (v{}, pid {}, sessions: {})",
                        v["version"].as_str().unwrap_or("?"),
                        v["pid"],
                        v["sessions"]
                            .as_u64()
                            .map_or("?".to_string(), |n| n.to_string())
                    );
                    if let Some((jobs_running, jobs_queued, evals_running)) = activity_counts(v) {
                        println!(
                            "  activity: {jobs_running} job(s) running / {jobs_queued} queued, \
                             {evals_running} eval(s) in flight"
                        );
                    }
                    if v["stale"].as_bool() == Some(true) {
                        println!(
                            "  note: daemon is stale (v{} vs client v{}); run `ac daemon restart`",
                            v["version"].as_str().unwrap_or("?"),
                            v["client_version"].as_str().unwrap_or("?")
                        );
                    }
                    if v["state_root_mismatch"].as_bool() == Some(true) {
                        println!(
                            "  note: daemon state root differs from this client's project \
                             resolution; check --project/cwd, then `ac daemon restart`"
                        );
                    }
                } else {
                    println!("daemon not running");
                }
            });
            Ok(())
        }
        Some(DaemonCommand::Stop) => {
            let value = client::stop_daemon()?;
            output::emit(output, &value, |v| {
                if v["stopped"].as_bool() == Some(true) {
                    println!("daemon stopped (pid {})", v["pid"]);
                    print_in_flight_note(v, "when the daemon stopped");
                } else {
                    println!("daemon not running");
                }
            });
            Ok(())
        }
        Some(DaemonCommand::Restart) => {
            let value = client::restart_daemon()?;
            output::emit(output, &value, |v| {
                println!(
                    "daemon restarted (v{}, pid {})",
                    v["version"].as_str().unwrap_or("?"),
                    v["pid"]
                );
                print_in_flight_note(v, "before the restart");
            });
            Ok(())
        }
    }
}

/// Reads the `activity` object carried by `ping`-derived payloads
/// (#93) as `(jobs_running, jobs_queued, evals_running)`. `None` when
/// the daemon predates the field — older daemons simply omit it.
fn activity_counts(value: &Value) -> Option<(u64, u64, u64)> {
    let activity = value.get("activity").filter(|a| a.is_object())?;
    let count = |v: &Value| v.as_u64().unwrap_or(0);
    Some((
        count(&activity["jobs"]["running"]),
        count(&activity["jobs"]["queued"]),
        count(&activity["evals"]["running"]),
    ))
}

/// One-line in-flight-work note for `daemon stop`/`restart` (#93).
/// Silent when nothing was running or the daemon is too old to report
/// activity; never blocks the lifecycle command itself.
fn print_in_flight_note(value: &Value, when: &str) {
    let Some((jobs_running, jobs_queued, evals_running)) = activity_counts(value) else {
        return;
    };
    let jobs = jobs_running + jobs_queued;
    if jobs + evals_running == 0 {
        return;
    }
    println!(
        "  note: {jobs} job(s) and {evals_running} eval(s) were in flight {when}; \
         they are adopted or resumed on the next daemon start"
    );
}

// ---------------------------------------------------------------------------
// Human renderers. Each takes the daemon's JSON result value.
// ---------------------------------------------------------------------------

/// Renders the `auth_report` payload shared by `auth import` and
/// `auth status`. Never prints cookie values — only state, hints, and
/// the account handle.
fn render_auth_report(value: &Value) {
    let opt = |v: &Value| {
        v.as_str()
            .filter(|s| !s.is_empty())
            .map_or_else(|| "-".to_string(), str::to_string)
    };
    let fields: &[(&str, String)] = &[
        ("state", opt(&value["state"])),
        ("stored", value["stored"].to_string()),
        ("account", opt(&value["account"])),
        (
            "expiry",
            value["expiry"]
                .as_i64()
                .map_or_else(|| "-".to_string(), |unix| unix.to_string()),
        ),
    ];
    let width = fields.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    for (key, val) in fields {
        println!("{key:<width$}  {val}");
    }
    let live = &value["live"];
    if live["ok"].as_bool() == Some(true) {
        println!(
            "{:<width$}  {} (GET /settings)",
            "live",
            live["state"].as_str().unwrap_or("?")
        );
    } else {
        println!(
            "{:<width$}  check failed: {}",
            "live",
            live["error"].as_str().unwrap_or("?")
        );
        println!("reauth      {}", opt(&value["reauth"]));
    }
}

fn render_session_list(value: &Value) {
    let list: SessionList = match serde_json::from_value(value.clone()) {
        Ok(list) => list,
        Err(err) => {
            eprintln!("error: cannot decode session list: {err}");
            return;
        }
    };
    if list.sessions.is_empty() {
        println!("no sessions");
        return;
    }
    let rows: Vec<Vec<String>> = list
        .sessions
        .iter()
        .map(|s| {
            vec![
                s.id.to_string(),
                kind_label(s.kind).to_string(),
                phase_label(s.phase).to_string(),
                s.contest
                    .as_ref()
                    .map_or_else(|| "-".to_string(), |b| b.slug.clone()),
                s.workspace_root.display().to_string(),
            ]
        })
        .collect();
    print_table(&["ID", "KIND", "PHASE", "CONTEST", "WORKSPACE"], &rows);
}

fn render_session(value: &Value) {
    let session: ContestSession = match serde_json::from_value(value.clone()) {
        Ok(session) => session,
        Err(err) => {
            eprintln!("error: cannot decode session: {err}");
            return;
        }
    };
    let rules = match &session.rules {
        ac_session::rules::RulesAvailability::Available(rules) => {
            let kind = serde_json::to_value(rules.kind)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| format!("{:?}", rules.kind).to_lowercase());
            format!("available ({kind})")
        }
        ac_session::rules::RulesAvailability::Unknown(reason) => {
            let reason = serde_json::to_value(reason)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| format!("{reason:?}").to_lowercase());
            format!("unknown ({reason})")
        }
    };
    let fields: &[(&str, String)] = &[
        ("id", session.id.to_string()),
        ("kind", kind_label(session.kind).to_string()),
        ("phase", phase_label(session.phase).to_string()),
        (
            "participation",
            participation_label(session.participation).to_string(),
        ),
        (
            "contest",
            session
                .contest
                .as_ref()
                .map_or_else(|| "-".to_string(), |b| b.slug.clone()),
        ),
        (
            "account",
            session.account.clone().unwrap_or_else(|| "-".to_string()),
        ),
        ("workspace", session.workspace_root.display().to_string()),
        ("rules", rules),
        ("jobs", session.jobs.len().to_string()),
        ("created", unix_secs(session.created_at)),
        ("phase_entered", unix_secs(session.phase_entered_at)),
    ];
    let width = fields.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    for (key, val) in fields {
        println!("{key:<width$}  {val}");
    }
}

fn render_resolved_target(value: &Value) {
    let target: ResolvedTarget = match serde_json::from_value(value.clone()) {
        Ok(target) => target,
        Err(err) => {
            eprintln!("error: cannot decode resolved target: {err}");
            return;
        }
    };
    let fields: &[(&str, String)] = &[
        ("session", target.session.to_string()),
        ("kind", kind_label(target.kind).to_string()),
        (
            "contest",
            target.contest.clone().unwrap_or_else(|| "-".to_string()),
        ),
        ("phase", phase_label(target.phase).to_string()),
        (
            "participation",
            participation_label(target.participation).to_string(),
        ),
        (
            "subject",
            target
                .subject
                .as_ref()
                .map_or_else(|| "-".to_string(), |p| p.display().to_string()),
        ),
    ];
    let width = fields.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    for (key, val) in fields {
        println!("{key:<width$}  {val}");
    }
}

fn render_submit_preview(value: &Value) {
    let submission = &value["submission"];
    let source = &submission["source"];
    let language = &submission["language"];
    let opt = |v: &Value| {
        v.as_str()
            .filter(|s| !s.is_empty())
            .map_or_else(|| "-".to_string(), str::to_string)
    };
    let fields: &[(&str, String)] = &[
        ("session", opt(&submission["session_id"])),
        ("contest", opt(&submission["contest"])),
        ("problem", opt(&submission["problem"])),
        ("division", opt(&submission["division"])),
        ("account", opt(&submission["account"])),
        (
            "language",
            format!(
                "{} (query {:?}, id {})",
                opt(&language["name"]),
                opt(&language["query"]),
                opt(&language["id"])
            ),
        ),
        ("source", opt(&source["path"])),
        ("sha256", opt(&source["sha256"])),
        (
            "byte_length",
            source["byte_length"]
                .as_u64()
                .map_or_else(|| "?".to_string(), |n| n.to_string()),
        ),
    ];
    let width = fields.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    for (key, val) in fields {
        println!("{key:<width$}  {val}");
    }
    if let Some(template) = value["workspace"]["template"].as_object() {
        println!(
            "template     {} v{} ({})",
            template["name"].as_str().unwrap_or("?"),
            template["version"].as_str().unwrap_or("?"),
            template["sha256"].as_str().unwrap_or("?")
        );
    }
    let challenge = &value["challenge"];
    if challenge["required"].as_bool() == Some(true) {
        let paired = if challenge["paired"].as_bool() == Some(true) {
            "paired"
        } else {
            "not paired"
        };
        println!("challenge    turnstile ({paired})");
    }
}

/// `submit evaluate`: policy/condition/gate summary (§7, I-22). The
/// daemon's JSON stays authoritative; this view lists the decision
/// and every stop reason verbatim.
fn render_submit_evaluate(value: &Value) {
    let eval = &value["evaluation"];
    let opt = |v: &Value| {
        v.as_str()
            .filter(|s| !s.is_empty())
            .map_or_else(|| "-".to_string(), str::to_string)
    };
    let fields: &[(&str, String)] = &[
        ("policy", opt(&eval["policy"])),
        ("required", opt(&eval["required_cases"])),
        (
            "condition",
            if eval["condition"]["eligible"].as_bool() == Some(true) {
                format!(
                    "eligible ({}/{} comparable passed)",
                    eval["condition"]["comparable_passed"], eval["condition"]["comparable_total"]
                )
            } else {
                "unmet".to_string()
            },
        ),
        ("decision", opt(&eval["decision"]["kind"])),
        ("evidence", opt(&eval["evidence"]["state"])),
    ];
    let width = fields.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    for (key, val) in fields {
        println!("{key:<width$}  {val}");
    }
    if let Some(reasons) = eval["reasons"].as_array() {
        for reason in reasons {
            println!("reason       {}", reason["detail"].as_str().unwrap_or("?"));
        }
    }
    if let Some(reasons) = eval["condition"]["reasons"].as_array() {
        for reason in reasons {
            println!("condition    {}", reason.as_str().unwrap_or("?"));
        }
    }
}

fn render_submit_send(value: &Value) {
    let outcome = &value["outcome"];
    let submission = &value["submission"];
    println!("outcome      {}", outcome["result"].as_str().unwrap_or("?"));
    if let Some(reason) = outcome["reason"].as_str() {
        eprintln!("reason       {reason}");
    }
    println!("submission   {}", submission["id"].as_str().unwrap_or("?"));
    println!(
        "state        {}",
        submission["state"].as_str().unwrap_or("?")
    );
    if let Some(verdict) = submission["verdict"].as_str() {
        println!("verdict      {verdict}");
    }
}

/// `submit send --watch`: the send outcome followed by the terminal
/// status reached by polling.
fn render_submit_send_watch(value: &Value) {
    render_submit_send(&value["send"]);
    println!("-- watch --");
    render_submit_status(&value["status"]);
}

fn render_submit_status(value: &Value) {
    let submission = &value["submission"];
    let opt = |v: &Value| {
        v.as_str()
            .filter(|s| !s.is_empty())
            .map_or_else(|| "-".to_string(), str::to_string)
    };
    let fields: &[(&str, String)] = &[
        ("id", opt(&submission["id"])),
        ("state", opt(&submission["state"])),
        ("verdict", opt(&submission["verdict"])),
        ("official_id", opt(&submission["official_id"])),
        ("problem", opt(&submission["problem"])),
        ("language", opt(&submission["language_name"])),
        ("attempts", submission["attempt_count"].to_string()),
        ("match", opt(&submission["match_confidence"])),
    ];
    let width = fields.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    for (key, val) in fields {
        println!("{key:<width$}  {val}");
    }
    if let Some(reason) = submission["last_error"].as_str() {
        eprintln!("last_error   {reason}");
    }
    if let Some(reconcile) = value["reconcile"].as_object() {
        println!(
            "reconcile    {}",
            reconcile["result"].as_str().unwrap_or("?")
        );
    }
}

fn render_submit_list(value: &Value) {
    let entries = value["submissions"].as_array().cloned().unwrap_or_default();
    if entries.is_empty() {
        println!("no submissions");
        return;
    }
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|s| {
            let diff = &s["resubmission_diff"];
            let diff_label = if diff.is_null() {
                "-".to_string()
            } else if diff["sha256_changed"].as_bool() == Some(true) {
                format!("changed vs {}", diff["previous_id"].as_str().unwrap_or("?"))
            } else {
                "same bytes".to_string()
            };
            vec![
                s["id"].as_str().unwrap_or("?").to_string(),
                s["state"].as_str().unwrap_or("?").to_string(),
                s["verdict"].as_str().unwrap_or("-").to_string(),
                s["problem"].as_str().unwrap_or("-").to_string(),
                s["language_name"].as_str().unwrap_or("-").to_string(),
                s["byte_length"].to_string(),
                diff_label,
            ]
        })
        .collect();
    print_table(
        &[
            "ID", "STATE", "VERDICT", "PROBLEM", "LANGUAGE", "BYTES", "DIFF",
        ],
        &rows,
    );
}

fn render_heuristic_eval(value: &Value) {
    println!(
        "experiment   {}",
        value["experiment"].as_str().unwrap_or("?")
    );
    if value["holdout"].as_bool() == Some(true) {
        println!(
            "holdout      {}",
            value["holdout_experiment"].as_str().unwrap_or("?")
        );
    }
    let status = value["status"].as_str().unwrap_or("?");
    if status != "running" {
        println!("status       {status}");
        if value["target"].is_null() {
            println!("no seed sets to evaluate");
        }
        return;
    }
    let target = value["target"].as_str().unwrap_or("?");
    println!("target       {target}");
    println!("status       running (async)");
    let seed_sets = value["seed_sets"]
        .as_array()
        .map(|sets| {
            sets.iter()
                .filter_map(|set| set.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    if !seed_sets.is_empty() {
        println!("seed_sets    {seed_sets}");
    }
    println!(
        "next         `ac heuristic eval {target} --status` (progress), `--wait` (block), `--cancel` (stop)"
    );
}

fn render_heuristic_eval_status(value: &Value) {
    println!(
        "experiment   {}",
        value["experiment"].as_str().unwrap_or("?")
    );
    println!("status       {}", value["status"].as_str().unwrap_or("?"));
    if let Some(elapsed) = value["elapsed_ms"].as_i64() {
        println!("elapsed      {}.{:03}s", elapsed / 1000, elapsed % 1000);
    }
    let counts = &value["counts"];
    let count = |key: &str| counts[key].as_u64().unwrap_or(0);
    println!(
        "trials       {} completed, {} failed, {} cancelled, {} running, {} pending ({})",
        count("completed"),
        count("failed"),
        count("cancelled"),
        count("running"),
        count("pending"),
        count("total"),
    );
    if !value["run"].is_null() {
        let run = &value["run"];
        let error = run["error"]
            .as_str()
            .map(|error| format!(" — {error}"))
            .unwrap_or_default();
        println!(
            "run          {}{error}",
            run["phase"].as_str().unwrap_or("?")
        );
    }
    for trial in value["current"].as_array().into_iter().flatten() {
        println!(
            "  running    {} candidate={} seed={} job={} ({})",
            trial["trial"].as_str().unwrap_or("?"),
            trial["candidate"].as_str().unwrap_or("?"),
            trial["seed"].as_str().unwrap_or("?"),
            trial["job"].as_str().unwrap_or("-"),
            trial["job_status"].as_str().unwrap_or("-"),
        );
    }
    if !value["last_error"].is_null() {
        let error = &value["last_error"];
        println!(
            "last error   {} candidate={} seed={} failure={} detail={}",
            error["trial"].as_str().unwrap_or("?"),
            error["candidate"].as_str().unwrap_or("?"),
            error["seed"].as_str().unwrap_or("?"),
            error["failure"].as_str().unwrap_or("?"),
            error["detail"].as_str().unwrap_or("-"),
        );
    }
}

fn render_heuristic_eval_cancel(value: &Value) {
    let experiment = value["experiment"].as_str().unwrap_or("?");
    println!("experiment   {experiment}");
    println!(
        "cancel       requested — in-flight trials are stopping; partial results are preserved"
    );
    println!("next         `ac heuristic eval {experiment} --status`");
}

fn render_heuristic_experiments(value: &Value) {
    let experiments = value["experiments"].as_array().cloned().unwrap_or_default();
    if experiments.is_empty() {
        println!("no experiments");
        return;
    }
    let rows: Vec<Vec<String>> = experiments
        .iter()
        .map(|e| {
            vec![
                e["id"].as_str().unwrap_or("?").to_string(),
                e["status"].as_str().unwrap_or("?").to_string(),
                e["problem"].as_str().unwrap_or("-").to_string(),
                e["toolset"].as_str().unwrap_or("-").to_string(),
                e["candidates"]
                    .as_array()
                    .map(|c| {
                        c.iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default(),
                e["promoted_candidate"].as_str().unwrap_or("-").to_string(),
            ]
        })
        .collect();
    print_table(
        &[
            "ID",
            "STATUS",
            "PROBLEM",
            "TOOLSET",
            "CANDIDATES",
            "PROMOTED",
        ],
        &rows,
    );
}

fn render_heuristic_compare(value: &Value) {
    println!(
        "experiment   {}",
        value["experiment"].as_str().unwrap_or("?")
    );
    println!(
        "baseline     {} / {}",
        value["baseline"]["experiment"].as_str().unwrap_or("?"),
        value["baseline"]["candidate"].as_str().unwrap_or("?")
    );
    let differences = value["conditions"]["differences"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if differences.is_empty() {
        println!("conditions    identical");
    } else {
        println!("conditions    {} difference(s):", differences.len());
        for diff in &differences {
            println!(
                "  {}: subject={} baseline={}",
                diff["field"].as_str().unwrap_or("?"),
                diff["subject"].as_str().unwrap_or("?"),
                diff["baseline"].as_str().unwrap_or("?")
            );
        }
    }
    let candidates = value["candidates"].as_array().cloned().unwrap_or_default();
    if candidates.is_empty() {
        println!("no candidates to compare");
        return;
    }
    let rows: Vec<Vec<String>> = candidates
        .iter()
        .map(|c| {
            let stats = &c["aggregate"]["stats"];
            let stat = |key: &str| {
                stats[key]
                    .as_f64()
                    .map_or_else(|| "-".to_string(), |v| format!("{v:.2}"))
            };
            let versus = &c["versus_baseline"];
            let pairing = if versus.is_null() {
                "-".to_string()
            } else {
                format!(
                    "{}/{}/{} (n={})",
                    versus["improved"], versus["regressed"], versus["tied"], versus["paired"]
                )
            };
            vec![
                c["candidate"].as_str().unwrap_or("?").to_string(),
                c["aggregate"]["valid"].to_string(),
                stat("sum"),
                stat("mean"),
                stat("median"),
                format!("{}..{}", stat("q1"), stat("q3")),
                stat("variance"),
                pairing,
                versus["outliers"]
                    .as_array()
                    .map_or(0, Vec::len)
                    .to_string(),
            ]
        })
        .collect();
    print_table(
        &[
            "CANDIDATE",
            "VALID",
            "SUM",
            "MEAN",
            "MEDIAN",
            "Q1..Q3",
            "VAR",
            "W/L/T (n)",
            "OUTLIERS",
        ],
        &rows,
    );
    println!("note: scores are local evaluation results, not official ranks");
}

fn render_heuristic_promote(value: &Value) {
    println!(
        "experiment   {}",
        value["experiment"].as_str().unwrap_or("?")
    );
    if let Some(previous) = value["previous"].as_str() {
        println!("previous     {previous}");
    }
    println!(
        "promoted     {}",
        value["candidate"].as_str().unwrap_or("?")
    );
    if let Some(sha) = value["pin"]["source"]["sha256"].as_str() {
        println!("source       {}…", &sha[..sha.len().min(16)]);
    }
}

fn render_heuristic_selection(value: &Value) {
    println!(
        "experiment   {}",
        value["experiment"].as_str().unwrap_or("?")
    );
    match value["candidate"].as_str() {
        Some(candidate) => println!("promoted     {candidate}"),
        None => println!("promoted     (none)"),
    }
}

fn render_heuristic_submit(value: &Value) {
    let outcome = &value["outcome"];
    let submission = &value["submission"];
    println!("outcome      {}", outcome["result"].as_str().unwrap_or("?"));
    if let Some(reason) = outcome["reason"].as_str() {
        eprintln!("reason       {reason}");
    }
    println!("submission   {}", submission["id"].as_str().unwrap_or("?"));
    println!(
        "state        {}",
        submission["state"].as_str().unwrap_or("?")
    );
    println!(
        "experiment   {}",
        value["experiment"].as_str().unwrap_or("?")
    );
    let source = &value["source"];
    println!(
        "candidate    {} ({})",
        source["candidate"].as_str().unwrap_or("?"),
        source["sha256"].as_str().unwrap_or("?")
    );
    if submission["verdict"].as_str().is_some() {
        println!(
            "verdict      {}",
            submission["verdict"].as_str().unwrap_or("?")
        );
    }
}

fn render_heuristic_submissions(value: &Value) {
    let entries = value["submissions"].as_array().cloned().unwrap_or_default();
    if entries.is_empty() {
        println!("no submissions");
        return;
    }
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|s| {
            vec![
                s["id"].as_str().unwrap_or("?").to_string(),
                s["state"].as_str().unwrap_or("?").to_string(),
                s["verdict"].as_str().unwrap_or("-").to_string(),
                s["problem"].as_str().unwrap_or("-").to_string(),
                s["candidate"].as_str().unwrap_or("-").to_string(),
                s["official_id"].as_str().unwrap_or("-").to_string(),
            ]
        })
        .collect();
    print_table(
        &["ID", "STATE", "VERDICT", "PROBLEM", "CANDIDATE", "OFFICIAL"],
        &rows,
    );
}

fn render_toolset_prepare(value: &Value) {
    let toolset = &value["toolset"];
    println!("toolset      {}", toolset["id"].as_str().unwrap_or("?"));
    println!("status       {}", value["status"].as_str().unwrap_or("?"));
    println!(
        "problem      {}",
        toolset["problem"].as_str().unwrap_or("?")
    );
    println!(
        "protocol     {}",
        toolset["protocol"].as_str().unwrap_or("?")
    );
    println!(
        "source       {}",
        toolset["source_url"].as_str().unwrap_or("?")
    );
    println!(
        "install      {}",
        value["install_root"].as_str().unwrap_or("?")
    );
    if let Some(archive) = toolset["archive_sha256"].as_str() {
        println!("archive      {}…", &archive[..archive.len().min(16)]);
    }
    if let Some(seeds) = toolset["seeds_version"].as_str() {
        println!("seeds        {seeds}");
    }
    let probe = value["probe"].as_array().cloned().unwrap_or_default();
    if !probe.is_empty() {
        println!(
            "probe        {}",
            probe
                .iter()
                .map(|p| {
                    format!(
                        "{}:{}",
                        p["tool"].as_str().unwrap_or("?"),
                        if p["ok"].as_bool() == Some(true) {
                            "ok"
                        } else {
                            "fail"
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
}

fn render_toolsets(value: &Value) {
    let toolsets = value["toolsets"].as_array().cloned().unwrap_or_default();
    if toolsets.is_empty() {
        println!("no toolsets");
        return;
    }
    let rows: Vec<Vec<String>> = toolsets
        .iter()
        .map(|t| {
            vec![
                t["id"].as_str().unwrap_or("?").to_string(),
                t["contest"].as_str().unwrap_or("-").to_string(),
                t["problem"].as_str().unwrap_or("-").to_string(),
                t["status"].as_str().unwrap_or("?").to_string(),
                t["protocol"].as_str().unwrap_or("-").to_string(),
                t["score_direction"].as_str().unwrap_or("-").to_string(),
            ]
        })
        .collect();
    print_table(
        &["ID", "CONTEST", "PROBLEM", "STATUS", "PROTOCOL", "SCORE"],
        &rows,
    );
}

fn render_seed_set(value: &Value) {
    println!("seed set     {}", value["id"].as_str().unwrap_or("?"));
    println!("toolset      {}", value["toolset"].as_str().unwrap_or("?"));
    println!("kind         {}", value["kind"].as_str().unwrap_or("?"));
    println!(
        "seeds        {}",
        value["entries"].as_array().map_or(0, Vec::len)
    );
}

fn render_seed_sets(value: &Value) {
    let sets = value["seed_sets"].as_array().cloned().unwrap_or_default();
    if sets.is_empty() {
        println!("no seed sets");
        return;
    }
    let rows: Vec<Vec<String>> = sets
        .iter()
        .map(|s| {
            vec![
                s["id"].as_str().unwrap_or("?").to_string(),
                s["kind"].as_str().unwrap_or("?").to_string(),
                s["entries"].as_array().map_or(0, Vec::len).to_string(),
            ]
        })
        .collect();
    print_table(&["ID", "KIND", "SEEDS"], &rows);
}

fn render_experiment_define(value: &Value) {
    let record = &value["experiment"];
    println!("experiment   {}", record["id"].as_str().unwrap_or("?"));
    println!("status       {}", record["status"].as_str().unwrap_or("?"));
    println!("problem      {}", record["problem"].as_str().unwrap_or("?"));
    println!("toolset      {}", record["toolset"].as_str().unwrap_or("?"));
    let candidates = record["candidates"].as_array().map_or(0, Vec::len);
    println!("candidates   {candidates}");
    if let Some(format) = value["manifest"]["format"].as_u64() {
        println!("manifest     v{format}");
    }
}

fn render_manifest(value: &Value) {
    println!(
        "experiment   {}",
        value["experiment"].as_str().unwrap_or("?")
    );
    println!("format       v{}", value["format"].as_u64().unwrap_or(0));
    println!(
        "toolset      {}",
        value["toolset"]["id"].as_str().unwrap_or("?")
    );
    let seed_sets = value["seed_sets"].as_array().map_or(0, Vec::len);
    println!("seed sets    {seed_sets}");
    let candidates = value["candidates"].as_array().cloned().unwrap_or_default();
    let rows: Vec<Vec<String>> = candidates
        .iter()
        .map(|c| {
            vec![
                c["id"].as_str().unwrap_or("?").to_string(),
                c["source"]["sha256"]
                    .as_str()
                    .map_or("-".to_string(), |sha| {
                        format!("{}…", &sha[..sha.len().min(12)])
                    }),
                c["build"]["build_id"].as_str().map_or_else(
                    || "-".to_string(),
                    |id| format!("{}…", &id[..id.len().min(18)]),
                ),
                c["source"]["mode"].as_str().unwrap_or("-").to_string(),
            ]
        })
        .collect();
    if !rows.is_empty() {
        print_table(&["CANDIDATE", "SOURCE_SHA", "SOLVER", "SNAPSHOT"], &rows);
    }
}

fn render_verify(value: &Value) {
    println!(
        "experiment   {}",
        value["experiment"].as_str().unwrap_or("?")
    );
    println!(
        "reproducible {}",
        if value["reproducible"].as_bool() == Some(true) {
            "yes"
        } else {
            "no"
        }
    );
    let pins = value["pins"].as_array().cloned().unwrap_or_default();
    let rows: Vec<Vec<String>> = pins
        .iter()
        .map(|p| {
            vec![
                p["candidate"].as_str().unwrap_or("?").to_string(),
                p["pin"].as_str().unwrap_or("?").to_string(),
                p["status"].as_str().unwrap_or("?").to_string(),
            ]
        })
        .collect();
    if !rows.is_empty() {
        print_table(&["CANDIDATE", "PIN", "STATUS"], &rows);
    }
}

fn render_contest_list(value: &Value) {
    let entries = value["contests"].as_array().cloned().unwrap_or_default();
    if entries.is_empty() {
        println!("no contests");
        return;
    }
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|c| {
            vec![
                c["id"].as_str().unwrap_or("?").to_string(),
                c["name"].as_str().unwrap_or("?").to_string(),
                c["starts_at"].as_str().unwrap_or("-").to_string(),
                c["duration"].as_str().unwrap_or("-").to_string(),
                c["rated_range"].as_str().unwrap_or("-").to_string(),
            ]
        })
        .collect();
    print_table(&["ID", "NAME", "STARTS", "DURATION", "RATED"], &rows);
}

fn render_contest_show(value: &Value) {
    let fields: Vec<(&str, String)> = [
        ("slug", value["slug"].as_str().unwrap_or("?").to_string()),
        ("title", value["title"].as_str().unwrap_or("-").to_string()),
        (
            "duration",
            value["duration"].as_str().unwrap_or("-").to_string(),
        ),
        (
            "rated_range",
            value["rated_range"].as_str().unwrap_or("-").to_string(),
        ),
        (
            "registerable",
            value["registerable"].as_bool().unwrap_or(false).to_string(),
        ),
        (
            "divisions",
            value["rules"]["divisions"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|d| d.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "-".to_string()),
        ),
        (
            "long_term",
            value["rules"]["long_term"]
                .as_bool()
                .unwrap_or(false)
                .to_string(),
        ),
    ]
    .into_iter()
    .collect();
    let width = fields.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    for (key, val) in &fields {
        println!("{key:<width$}  {val}");
    }
    if let Some(period) = value["period"].as_object() {
        println!(
            "period       {} → {} (unix)",
            period["starts_at"], period["ends_at"]
        );
    }
}

fn render_join_result(value: &Value) {
    render_session(&value["session"]);
    println!();
    if let Some(root) = value["workspace"]["root"].as_str() {
        println!("workspace    {root}");
    }
    if let Some(problems) = value["workspace"]["problems"].as_array() {
        let names: Vec<&str> = problems.iter().filter_map(|p| p["name"].as_str()).collect();
        println!("problems     {}", names.join(", "));
    }
    if let Some(reg) = value["registration"].as_str() {
        println!("registration {reg}");
    }
    if let Some(job) = value["job_id"].as_str() {
        println!("job          {job} (cargo build --workspace)");
    }
    if let Some(warnings) = value["warnings"].as_array() {
        for warning in warnings.iter().filter_map(|w| w.as_str()) {
            eprintln!("warning: {warning}");
        }
    }
}

fn render_prepare_result(value: &Value) {
    render_session(&value["session"]);
    println!();
    if let Some(root) = value["workspace"]["root"].as_str() {
        println!("workspace    {root}");
    }
    if let Some(problems) = value["workspace"]["problems"].as_array() {
        println!("problems     {}", problems.len());
    }
    if let Some(warnings) = value["workspace"]["warnings"].as_array() {
        for warning in warnings.iter().filter_map(|w| w.as_str()) {
            eprintln!("warning: {warning}");
        }
    }
}

fn render_problem_list(value: &Value) {
    let problems = value["problems"].as_array().cloned().unwrap_or_default();
    if problems.is_empty() {
        println!("no problems");
        return;
    }
    let rows: Vec<Vec<String>> = problems
        .iter()
        .map(|p| {
            vec![
                p["task"].as_str().unwrap_or("?").to_string(),
                p["name"].as_str().unwrap_or("?").to_string(),
                p["dir"].as_str().unwrap_or("-").to_string(),
                p["time_limit"].as_str().unwrap_or("-").to_string(),
                p["memory_limit"].as_str().unwrap_or("-").to_string(),
            ]
        })
        .collect();
    print_table(&["PROBLEM", "NAME", "DIR", "TIME", "MEM"], &rows);
}

/// Renders `problem.get`: header with limits/score/provenance, then the
/// selected language's statement sections and samples as plain text.
/// Math and images are not rendered — the source URL is printed so the
/// browser remains the path for rich content (UC-05).
fn render_problem(value: &Value, lang: Option<&str>) {
    let name = value["name"].as_str().unwrap_or("");
    println!(
        "problem     {}{}",
        value["problem"].as_str().unwrap_or("?"),
        if name.is_empty() {
            String::new()
        } else {
            format!(" ({name})")
        }
    );
    let fields: &[(&str, String)] = &[
        (
            "contest",
            value["contest"].as_str().unwrap_or("-").to_string(),
        ),
        ("dir", value["dir"].as_str().unwrap_or("-").to_string()),
        (
            "score",
            value["score"]
                .as_i64()
                .map_or_else(|| "-".to_string(), |s| format!("{s} points")),
        ),
        (
            "time_limit",
            value["time_limit"].as_str().unwrap_or("-").to_string(),
        ),
        (
            "memory_limit",
            value["memory_limit"].as_str().unwrap_or("-").to_string(),
        ),
        ("url", value["url"].as_str().unwrap_or("-").to_string()),
        (
            "fetched_at",
            value["fetched_at"]
                .as_i64()
                .map_or_else(|| "?".to_string(), |ms| format!("{ms} (unix ms)")),
        ),
        (
            "cache",
            if value["stale"].as_bool() == Some(true) {
                "stale".to_string()
            } else if value["from_cache"].as_bool() == Some(true) {
                "hit".to_string()
            } else {
                "miss".to_string()
            },
        ),
    ];
    let width = fields.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    for (key, val) in fields {
        println!("{key:<width$}  {val}");
    }

    let statements = value["statements"].as_array().cloned().unwrap_or_default();
    let selected = statements
        .iter()
        .find(|s| {
            lang.is_some_and(|l| {
                s["lang"]
                    .as_str()
                    .is_some_and(|sl| sl.eq_ignore_ascii_case(l))
            })
        })
        .or_else(|| {
            statements.iter().find(|s| {
                s["lang"]
                    .as_str()
                    .is_some_and(|sl| sl.eq_ignore_ascii_case("ja"))
            })
        })
        .or_else(|| statements.first());
    let Some(statement) = selected else {
        eprintln!("note: no statement languages parsed");
        return;
    };
    if let Some(sl) = statement["lang"].as_str() {
        println!("\nlang        {sl}");
    }
    for section in statement["sections"].as_array().into_iter().flatten() {
        println!("\n== {} ==", section["title"].as_str().unwrap_or(""));
        if let Some(body) = section["body_text"].as_str() {
            println!("{body}");
        }
    }
    for (index, sample) in statement["samples"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let n = index + 1;
        println!("\nSample Input {n}");
        print!("{}", sample["input"].as_str().unwrap_or(""));
        println!("\nSample Output {n}");
        print!("{}", sample["output"].as_str().unwrap_or(""));
    }
    println!(
        "\nnote: math, tables, and images may need the browser — {}",
        value["url"].as_str().unwrap_or("?")
    );
}

/// Renders `problem.samples`: one line per problem with the persisted
/// sample count and provenance, or the per-problem error in `--all`.
fn render_samples_report(value: &Value) {
    let problems = value["problems"].as_array().cloned().unwrap_or_default();
    if problems.is_empty() {
        println!("no problems");
        return;
    }
    for outcome in &problems {
        if let Some(error) = outcome["error"].as_str() {
            println!(
                "{}: FAILED — {error}",
                outcome["problem"].as_str().unwrap_or("?")
            );
            continue;
        }
        let cache = if outcome["stale"].as_bool() == Some(true) {
            "stale"
        } else if outcome["from_cache"].as_bool() == Some(true) {
            "cache"
        } else {
            "fetch"
        };
        println!(
            "{} ({}): {} samples → testcases/samples/ [{cache}, {}]",
            outcome["problem"].as_str().unwrap_or("?"),
            outcome["task"].as_str().unwrap_or("?"),
            outcome["samples"].as_u64().unwrap_or(0),
            outcome["lang"].as_str().unwrap_or("?"),
        );
    }
}

/// Renders `problem.system_cases`: one line per problem with the
/// persisted case count and source, the `not_found` note, or the
/// per-problem error in `--all`.
fn render_system_cases_report(value: &Value) {
    let problems = value["problems"].as_array().cloned().unwrap_or_default();
    if problems.is_empty() {
        println!("no problems");
        return;
    }
    for outcome in &problems {
        let problem = outcome["problem"].as_str().unwrap_or("?");
        let task = outcome["task"].as_str().unwrap_or("?");
        if let Some(error) = outcome["error"].as_str() {
            println!("{problem} ({task}): FAILED — {error}");
        } else if let Some(reason) = outcome["reason"].as_str() {
            println!("{problem} ({task}): no system testcases — {reason}");
        } else {
            println!(
                "{} ({}): {} cases → testcases/system/ [{} files, {} via {}]",
                problem,
                task,
                outcome["cases"].as_u64().unwrap_or(0),
                outcome["files"].as_u64().unwrap_or(0),
                outcome["source_kind"].as_str().unwrap_or("?"),
                outcome["source"].as_str().unwrap_or("?"),
            );
        }
    }
}

fn render_copy_result(value: &Value) {
    let kind = value["copied"].as_str().unwrap_or("?");
    let problem = value["problem"].as_str().unwrap_or("?");
    let bytes = value["bytes"].as_u64().unwrap_or(0);
    let lang = value["lang"]
        .as_str()
        .map(|l| format!(" ({l})"))
        .unwrap_or_default();
    println!("copied {kind}{lang} for {problem} ({bytes} bytes)");
}

fn render_session_status(value: &Value) {
    render_session(&value["session"]);
    println!();
    println!(
        "timing       {}",
        value["timing"].as_str().unwrap_or("unknown")
    );
    if let Some(remaining) = value["remaining_seconds"].as_i64() {
        println!("remaining    {remaining}s");
    }
    if let Some(offset) = value["clock_offset"].as_f64() {
        println!("clock_offset {offset:+.1}s (server - local)");
    }
}

/// Local verdict labels for human output; these describe local runs
/// only and are never official judge results (ADR-0005).
fn local_verdict_label(verdict: &str) -> &'static str {
    match verdict {
        "CasePass" => "PASS",
        "ExecutionPass" => "EXEC",
        "CaseFail" => "FAIL",
        _ => "ERROR",
    }
}

fn local_failure_label(failure: &Value) -> String {
    failure.as_str().map_or_else(
        || "Error".to_owned(),
        |f| {
            f.chars().next().map_or_else(
                || f.to_owned(),
                |c| c.to_uppercase().collect::<String>() + &f[1..],
            )
        },
    )
}

fn render_metrics(metrics: &Value) -> String {
    if metrics.is_null() {
        return "-".to_owned();
    }
    let wall = metrics["wall_time_ms"].as_u64().unwrap_or(0);
    let rss = metrics["peak_rss_bytes"].as_u64().unwrap_or(0);
    format!("{wall}ms {}", format_bytes(rss))
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes;
    let mut divisor = 1u64;
    let mut unit = 0;
    while value >= 1024 && unit + 1 < UNITS.len() {
        value /= 1024;
        divisor = divisor.saturating_mul(1024);
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes}B")
    } else {
        // One decimal digit without floats: `value` is already scaled.
        let scaled = bytes.saturating_mul(10) / divisor;
        format!("{}.{}{}", scaled / 10, scaled % 10, UNITS[unit])
    }
}

fn render_case_rows(cases: &[Value]) -> Vec<Vec<String>> {
    cases
        .iter()
        .map(|case| {
            let verdict = case["verdict"].as_str().unwrap_or("Error");
            let mut result = local_verdict_label(verdict).to_string();
            if verdict == "Error" {
                result = format!("ERROR({})", local_failure_label(&case["failure"]));
            }
            if let Some(diff) = case["comparison"]["first_diff"].as_object() {
                if case["comparison"]["matched"].as_bool() == Some(false) {
                    result = format!("FAIL(diff L{})", diff["line"].as_u64().unwrap_or(0));
                }
            }
            vec![
                case["name"].as_str().unwrap_or("?").to_string(),
                case["kind"].as_str().unwrap_or("?").to_string(),
                result,
                render_metrics(&case["metrics"]),
            ]
        })
        .collect()
}

fn render_warnings(value: &Value) {
    if let Some(warnings) = value["warnings"].as_array() {
        for warning in warnings.iter().filter_map(|w| w.as_str()) {
            eprintln!("warning: {warning}");
        }
    }
}

/// One-line summary of an `ac-fit` [`ResourceFit`](ac_fit::ResourceFit)
/// JSON value: verdict plus the declared limit and its origin when
/// present. `fmt_limit` renders the limit in the resource's unit.
fn fit_verdict_summary(fit: &Value, fmt_limit: impl Fn(u64) -> String) -> String {
    let verdict = fit["verdict"].as_str().unwrap_or("insufficient_evidence");
    let Some(limit) = fit["limit"].as_object() else {
        return verdict.to_owned();
    };
    let value = limit["value"].as_u64().unwrap_or(0);
    let origin = limit["origin"].as_str().unwrap_or("?");
    format!("{verdict} · {} · {origin}", fmt_limit(value))
}

fn render_test_report(value: &Value) {
    let problem = value["problem"].as_str().unwrap_or("?");
    let task = value["task"].as_str();
    println!(
        "problem      {}{}",
        problem,
        task.map_or_else(String::new, |t| format!(" ({t})"))
    );
    let profile = &value["profile"];
    println!(
        "profile      {} ({}, {})",
        profile["id"].as_str().unwrap_or("?"),
        profile["origin"].as_str().unwrap_or("?"),
        if profile["workspace_build"].as_bool() == Some(true) {
            "workspace build"
        } else {
            "judge profile"
        }
    );
    render_test_settings(value, profile);
    let build = &value["build"];
    println!(
        "build        {} ({}{}, {}ms)",
        if build["ok"].as_bool() == Some(true) {
            "ok"
        } else {
            "FAILED"
        },
        build["mode"].as_str().unwrap_or("?"),
        if build["release"].as_bool() == Some(true) {
            ", release"
        } else {
            ", debug"
        },
        build["wall_time_ms"].as_u64().unwrap_or(0)
    );
    if build["ok"].as_bool() != Some(true) {
        if let Some(error) = build["error"].as_str() {
            eprintln!("build error: {}", error.lines().next().unwrap_or(""));
        }
        render_warnings(value);
        return;
    }
    let cases = value["cases"].as_array().cloned().unwrap_or_default();
    if cases.is_empty() {
        println!("cases        none");
        render_warnings(value);
        return;
    }
    println!();
    print_table(
        &["CASE", "KIND", "RESULT", "TIME/RSS"],
        &render_case_rows(&cases),
    );
    let summary = &value["summary"];
    println!(
        "\nsummary      {} cases: {} pass, {} exec, {} fail, {} error (max {}ms, {} RSS)",
        summary["total"].as_u64().unwrap_or(0),
        summary["case_pass"].as_u64().unwrap_or(0),
        summary["execution_pass"].as_u64().unwrap_or(0),
        summary["case_fail"].as_u64().unwrap_or(0),
        summary["error"].as_u64().unwrap_or(0),
        summary["max_wall_time_ms"].as_u64().unwrap_or(0),
        format_bytes(summary["max_peak_rss_bytes"].as_u64().unwrap_or(0)),
    );
    // I-19 measured fit verdicts (#502): the same `ac-fit` contract the
    // report JSON carries — measured evidence only, never a proof.
    let fit = &value["fit"];
    if fit.is_object() {
        println!(
            "fit          time {} · memory {}",
            fit_verdict_summary(&fit["time"], |v| format!("{v} ms")),
            fit_verdict_summary(&fit["memory"], format_bytes),
        );
    }
    // First-diff detail for mismatches.
    for case in &cases {
        let Some(diff) = case["comparison"]["first_diff"].as_object() else {
            continue;
        };
        if case["comparison"]["matched"].as_bool() != Some(false) {
            continue;
        }
        println!(
            "\n{} diff at line {}:",
            case["name"].as_str().unwrap_or("?"),
            diff["line"].as_u64().unwrap_or(0)
        );
        if let Some(expected) = diff["expected"].as_str() {
            println!("  expected: {}", expected.trim_end());
        }
        if let Some(actual) = diff["actual"].as_str() {
            println!("  actual:   {}", actual.trim_end());
        }
    }
    render_warnings(value);
}

fn render_test_settings(value: &Value, profile: &Value) {
    let settings = &value["settings"];
    if let Some(name) = settings["display_name"]["value"].as_str() {
        println!("name         {name}");
    }
    println!(
        "mode         {} ({}) · auto-test {} ({}) · submit {} ({})",
        settings["problem_kind"]["value"]
            .as_str()
            .unwrap_or("batch"),
        setting_source_label(&settings["problem_kind"]["source"]),
        settings["auto_test"]["value"].as_bool().unwrap_or(true),
        setting_source_label(&settings["auto_test"]["source"]),
        settings["submit_policy"]["value"]
            .as_str()
            .unwrap_or("test_only"),
        setting_source_label(&settings["submit_policy"]["source"]),
    );
    let checker = &value["checker"];
    let checker_path = checker["path"]
        .as_str()
        .map_or_else(String::new, |path| format!(", path {path}"));
    println!(
        "checker      {} ({}){}{}",
        checker["kind"].as_str().unwrap_or("exact"),
        setting_source_label(&checker["source"]),
        checker_path,
        checker["sha256"]
            .as_str()
            .map_or_else(String::new, |hash| format!(", sha256 {hash}")),
    );
    let limits = &value["limits"];
    println!(
        "limits       {}ms / {} ({}, time {}, memory {}){}",
        limits["time_limit_ms"]
            .as_u64()
            .map_or_else(|| "unknown".to_owned(), |millis| millis.to_string()),
        limits["memory_limit_bytes"]
            .as_u64()
            .map_or_else(|| "unknown".to_string(), format_bytes),
        limits["source"].as_str().unwrap_or("?"),
        setting_source_label(&limits["time_source"]),
        setting_source_label(&limits["memory_source"]),
        profile["language"]
            .as_str()
            .map_or_else(String::new, |l| format!(", lang {l}"))
    );
    if limits["official_time_limit_ms"].is_u64() || limits["official_memory_limit_bytes"].is_u64() {
        println!(
            "official     {}ms / {}",
            limits["official_time_limit_ms"]
                .as_u64()
                .map_or_else(|| "unknown".to_owned(), |millis| millis.to_string()),
            limits["official_memory_limit_bytes"]
                .as_u64()
                .map_or_else(|| "unknown".to_owned(), format_bytes),
        );
    }
}

fn setting_source_label(value: &Value) -> String {
    let kind = value["kind"].as_str().unwrap_or("unknown");
    value["path"]
        .as_str()
        .map_or_else(|| kind.to_owned(), |path| format!("{kind}:{path}"))
}

/// Human rendering for `algorithm.cases` (#26).
fn render_cases_report(value: &Value) {
    println!(
        "problem      {}{}",
        value["problem"].as_str().unwrap_or("?"),
        value["task"]
            .as_str()
            .map_or_else(String::new, |t| format!(" ({t})"))
    );
    println!(
        "statement    {}",
        value["lang"].as_str().unwrap_or("unavailable")
    );
    println!(
        "seed base    {:#x}",
        value["seed_base"].as_u64().unwrap_or(0)
    );
    if let Some(reason) = value["unsupported"].as_str() {
        println!("unsupported  {reason}");
        return;
    }
    let cases = value["cases"].as_array().cloned().unwrap_or_default();
    if cases.is_empty() {
        println!("cases        none");
    } else {
        println!();
        print_table(
            &["CASE", "MODE", "SEED", "FILE"],
            &cases
                .iter()
                .map(|case| {
                    vec![
                        case["name"].as_str().unwrap_or("?").to_string(),
                        case["mode"].as_str().unwrap_or("?").to_string(),
                        case["seed"].as_u64().unwrap_or(0).to_string(),
                        case["path"]
                            .as_str()
                            .map_or_else(|| "-".to_owned(), ToString::to_string),
                    ]
                })
                .collect::<Vec<_>>(),
        );
    }
    let skipped = value["skipped"].as_array().cloned().unwrap_or_default();
    for skip in &skipped {
        eprintln!(
            "skipped      {}: {}",
            skip["mode"].as_str().unwrap_or("?"),
            skip["reason"].as_str().unwrap_or("?")
        );
    }
    if value["materialized"].as_bool() == Some(true) {
        println!("\nmaterialized under testcases/generated/");
    } else if !cases.is_empty() {
        println!("\n(list only; pass without --list-only to write testcases/generated/)");
    }
}

/// Human rendering for `algorithm.cases --import-dir` (#101).
fn render_cases_import_report(value: &Value) {
    println!(
        "import dir    {}",
        value["import_dir"].as_str().unwrap_or("?")
    );
    let problems = value["problems"].as_array().cloned().unwrap_or_default();
    let mut total_cases = 0usize;
    let mut total_written = 0usize;
    let mut total_errors = 0usize;
    for problem in &problems {
        let name = problem["problem"].as_str().unwrap_or("?");
        let task = problem["task"]
            .as_str()
            .map_or_else(String::new, |t| format!(" ({t})"));
        let cases = problem["cases"].as_array().cloned().unwrap_or_default();
        let written = problem["written"].as_array().cloned().unwrap_or_default();
        let errors = problem["errors"].as_array().cloned().unwrap_or_default();
        total_cases += cases.len();
        total_written += written.len();
        total_errors += errors.len();
        println!(
            "\n{}{}: {} cases, {} files{}",
            name,
            task,
            cases.len(),
            written.len(),
            if value["materialized"].as_bool() == Some(true) {
                ""
            } else {
                " (list only)"
            }
        );
        for error in &errors {
            eprintln!("  error       {}", error.as_str().unwrap_or("?"));
        }
    }
    println!(
        "\nsummary       {} problems, {} cases, {} files, {} errors",
        problems.len(),
        total_cases,
        total_written,
        total_errors
    );
    let unmatched = value["unmatched"].as_array().cloned().unwrap_or_default();
    for name in &unmatched {
        eprintln!(
            "unmatched     {} (no problem directory with that name)",
            name.as_str().unwrap_or("?")
        );
    }
    if value["materialized"].as_bool() != Some(true) && total_cases > 0 {
        println!("(list only; pass without --list-only to write testcases/ files)");
    }
}

fn render_run_report(value: &Value) {
    let exec = &value["execution"];
    let verdict = exec["verdict"].as_str().unwrap_or("Error");
    let mut result = local_verdict_label(verdict).to_string();
    if verdict == "Error" {
        result = format!("ERROR({})", local_failure_label(&exec["failure"]));
    }
    println!(
        "problem      {}{}",
        value["problem"].as_str().unwrap_or("?"),
        value["task"]
            .as_str()
            .map_or_else(String::new, |t| format!(" ({t})"))
    );
    println!(
        "profile      {} ({}, {})",
        value["profile"]["id"].as_str().unwrap_or("?"),
        value["profile"]["origin"].as_str().unwrap_or("?"),
        if value["profile"]["workspace_build"].as_bool() == Some(true) {
            "workspace build"
        } else {
            "judge profile"
        }
    );
    let build = &value["build"];
    println!(
        "build        {} ({}{}, {}ms)",
        if build["ok"].as_bool() == Some(true) {
            "ok"
        } else {
            "FAILED"
        },
        build["mode"].as_str().unwrap_or("?"),
        if build["release"].as_bool() == Some(true) {
            ", release"
        } else {
            ", debug"
        },
        build["wall_time_ms"].as_u64().unwrap_or(0)
    );
    println!(
        "result       {} ({})",
        result,
        exec["name"].as_str().unwrap_or("?")
    );
    println!("metrics      {}", render_metrics(&exec["metrics"]));
    if let Some(message) = exec["message"].as_str() {
        eprintln!("message: {message}");
    }
    let stdout = &value["stdout"];
    println!(
        "stdout       {} bytes{}",
        stdout["bytes"].as_u64().unwrap_or(0),
        if stdout["truncated"].as_bool() == Some(true) {
            " (truncated)"
        } else {
            ""
        }
    );
    if !stdout["preview"].as_str().unwrap_or("").is_empty() {
        print!("{}", stdout["preview"].as_str().unwrap_or(""));
        if !stdout["preview"].as_str().unwrap_or("").ends_with('\n') {
            println!();
        }
    }
    render_warnings(value);
}

fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.len()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.len());
        }
    }
    let print_row = |cells: &[String]| {
        let line = cells
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{c:<width$}", width = widths[i]))
            .collect::<Vec<_>>()
            .join("  ");
        println!("{}", line.trim_end());
    };
    print_row(&headers.iter().map(|h| (*h).to_string()).collect::<Vec<_>>());
    for row in rows {
        print_row(row);
    }
}

fn kind_label(kind: CompetitionKind) -> &'static str {
    match kind {
        CompetitionKind::Algorithm => "algorithm",
        CompetitionKind::Heuristic => "heuristic",
    }
}

fn phase_label(phase: SessionPhase) -> &'static str {
    match phase {
        SessionPhase::Created => "created",
        SessionPhase::Registered => "registered",
        SessionPhase::Prepared => "prepared",
        SessionPhase::Active => "active",
        SessionPhase::Paused => "paused",
        SessionPhase::Finished => "finished",
        SessionPhase::Abandoned => "abandoned",
    }
}

fn participation_label(mode: Participation) -> &'static str {
    match mode {
        Participation::Practice => "practice",
        Participation::Contest => "contest",
        Participation::Virtual => "virtual",
    }
}

fn unix_secs(time: std::time::SystemTime) -> String {
    time.duration_since(std::time::UNIX_EPOCH)
        .map_or_else(|_| "?".to_string(), |d| d.as_secs().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_problem_command_and_new_unit_resolution_parse() {
        Cli::try_parse_from(["ac", "problem", "list"]).expect("legacy problem command");
        Cli::try_parse_from(["ac", "project", "unit-resolve", "practice"])
            .expect("work-unit command");
        Cli::try_parse_from(["ac", "--json", "project", "unit-init", "practice"])
            .expect("work-unit init JSON invocation");
    }

    #[test]
    fn contest_slug_accepts_urls_and_slugs() {
        assert_eq!(contest_slug_arg("abc351").unwrap(), "abc351");
        assert_eq!(
            contest_slug_arg("https://atcoder.jp/contests/abc351").unwrap(),
            "abc351"
        );
        assert_eq!(
            contest_slug_arg("https://atcoder.jp/contests/ahc174/tasks/ahc174_a").unwrap(),
            "ahc174"
        );
        assert_eq!(
            contest_slug_arg("atcoder.jp/contests/abc351?lang=ja").unwrap(),
            "abc351"
        );
        assert!(contest_slug_arg("https://atcoder.jp/users/me").is_err());
    }

    #[test]
    fn merged_problem_args_accepts_same_reference_in_legacy_form() {
        let positional = vec!["abc486".to_owned(), "c".to_owned()];
        let merged = merged_problem_args(&positional, Some(&"abc486_c".to_owned())).unwrap();
        assert_eq!(merged, positional);
        let merged = merged_problem_args(&[], Some(&"c".to_owned())).unwrap();
        assert_eq!(merged, vec!["c".to_owned()]);
    }

    #[test]
    fn merged_problem_args_rejects_conflicting_selectors() {
        let positional = vec!["abc486".to_owned(), "c".to_owned()];
        assert!(merged_problem_args(&positional, Some(&"abc486_d".to_owned())).is_err());
        assert!(merged_problem_args(&positional, Some(&"c".to_owned())).is_err());
    }

    #[test]
    fn language_inference_maps_common_extensions() {
        assert_eq!(
            language_for_path(std::path::Path::new("src/main.rs")),
            Some("rust")
        );
        assert_eq!(
            language_for_path(std::path::Path::new("sol.py")),
            Some("python")
        );
        assert_eq!(
            language_for_path(std::path::Path::new("main.cpp")),
            Some("c++")
        );
        assert_eq!(language_for_path(std::path::Path::new("main")), None);
        assert_eq!(language_for_path(std::path::Path::new("data.txt")), None);
    }

    #[test]
    fn candidates_accept_bare_paths() {
        let pairs =
            parse_candidates(&["a=src/a.rs".to_owned(), "src/b.rs".to_owned()]).expect("parse");
        assert_eq!(pairs[0], ("a".to_owned(), PathBuf::from("src/a.rs")));
        assert_eq!(pairs[1], ("b".to_owned(), PathBuf::from("src/b.rs")));
        assert!(parse_candidates(&["=src/a.rs".to_owned()]).is_err());
        assert!(parse_candidates(&[String::new()]).is_err());
    }

    #[test]
    fn login_print_userscript_needs_no_daemon() {
        let cli = Cli::try_parse_from(["ac", "login", "--print-userscript"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Commands::Login(ref args)) if args.print_userscript
        ));
        assert!(dispatch(&cli, Output::Human).is_ok());
    }

    #[test]
    fn login_export_extension_writes_bundled_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("bridge");
        let cli = Cli::try_parse_from(["ac", "login", "--export-extension", dir.to_str().unwrap()])
            .unwrap();
        let Some(Commands::Login(ref args)) = cli.command else {
            panic!("expected login command");
        };
        assert_eq!(args.export_extension.as_deref(), Some(dir.as_path()));
        dispatch(&cli, Output::Human).unwrap();
        for name in ["manifest.json", "background.js", "content.js"] {
            assert!(dir.join(name).is_file(), "missing {name}");
        }
    }

    /// A sessionless local work-unit target document, as
    /// `work_unit.resolve` returns it for `ac project unit-init` units
    /// (#579).
    fn local_unit_target(unit_root: &Path) -> ac_session::resolve::ResolvedUnitTarget {
        ac_session::resolve::ResolvedUnitTarget {
            binding: ac_services::work_unit::WorkUnitBinding::new_local(
                "hello",
                ac_services::work_unit::UnitKind::Algorithm,
                None,
            ),
            unit_root: unit_root.to_path_buf(),
            kind: CompetitionKind::Algorithm,
            session: None,
            phase: None,
            participation: None,
            subject: None,
            source: None,
            record_dir: None,
        }
    }

    fn session_target_doc() -> Value {
        serde_json::to_value(ResolvedTarget {
            session: SessionId::new("s1"),
            kind: CompetitionKind::Algorithm,
            contest: None,
            phase: SessionPhase::Active,
            participation: Participation::Practice,
            subject: None,
            unit_id: None,
            problem_ref: None,
            unit_root: None,
        })
        .expect("serialize target")
    }

    #[test]
    fn session_or_unit_resolution_prefers_session_without_unit_call() {
        use std::cell::RefCell;
        let calls = RefCell::new(Vec::new());
        let result = resolve_session_or_unit(
            |method, _params| {
                calls.borrow_mut().push(method.to_owned());
                Ok(session_target_doc())
            },
            json!({ "cwd": "/tmp" }),
        )
        .expect("session resolve");
        assert!(matches!(result, SessionOrUnit::Session(_)));
        assert_eq!(calls.borrow().as_slice(), [proto::SESSION_RESOLVE]);
    }

    #[test]
    fn session_or_unit_resolution_falls_back_to_unit() {
        let unit = local_unit_target(Path::new("/proj/hello"));
        let unit_doc = serde_json::to_value(&unit).expect("serialize unit");
        let result = resolve_session_or_unit(
            |method, _params| match method {
                proto::SESSION_RESOLVE => Err(CommandError::usage(
                    "no session or work-unit binding matches the target hints",
                )),
                proto::WORK_UNIT_RESOLVE => Ok(unit_doc.clone()),
                other => panic!("unexpected method {other}"),
            },
            json!({ "cwd": "/proj/hello" }),
        )
        .expect("unit fallback");
        let SessionOrUnit::Unit(resolved) = result else {
            panic!("expected unit target");
        };
        assert_eq!(resolved.binding.unit_id, unit.binding.unit_id);
        assert!(resolved.session.is_none());
    }

    #[test]
    fn session_or_unit_resolution_reports_session_error_when_both_fail() {
        let result = resolve_session_or_unit(
            |method, _params| match method {
                proto::SESSION_RESOLVE => Err(CommandError::usage("session resolve failed")),
                proto::WORK_UNIT_RESOLVE => Err(CommandError::usage("unit resolve failed")),
                other => panic!("unexpected method {other}"),
            },
            json!({ "cwd": "/nowhere" }),
        );
        let err = result.expect_err("both resolutions fail");
        assert!(err.to_string().contains("session resolve failed"));
    }

    #[test]
    fn unit_problem_context_exposes_unit_operation_target() {
        let tmp = tempfile::tempdir().unwrap();
        let unit_root = ac_session::paths::canonicalize(&tmp.path().join("hello"));
        std::fs::create_dir_all(unit_root.join("src")).unwrap();
        std::fs::write(unit_root.join("src/main.rs"), "fn main() {}\n").unwrap();
        let context = unit_problem_context(local_unit_target(&unit_root), None);
        assert!(matches!(
            context.operation_target(),
            proto::OperationTarget::Unit(_)
        ));
        assert_eq!(context.problem_dir.as_deref(), Some(unit_root.as_path()));
        assert_eq!(
            context.source_file().as_deref(),
            Some(unit_root.join("src/main.rs").as_path())
        );
        assert!(require_problem_context(&context, "run").is_ok());
        assert!(context.require_session_target("submit").is_err());
        // Statement-derived auto-preparation is session-scoped (#579).
        assert!(prepare_context_problem(&context, false).is_none());
    }

    /// An `abc486` session whose workspace meta maps task `abc486_c`
    /// onto directory `c`, at the given lifecycle phase (#466 P03).
    fn qualified_session(id: &str, root: &Path, phase: SessionPhase) -> ContestSession {
        let ac = root.join(".ac");
        std::fs::create_dir_all(&ac).unwrap();
        let meta = json!({
            "format_version": crate::workspace::WORKSPACE_FORMAT_VERSION,
            "contest": "abc486",
            "problems": ["c"],
            "tasks": { "abc486_c": "c" },
            "template": { "name": "rust", "version": "1", "sha256": "x" },
            "updated_at": 0,
        });
        std::fs::write(
            ac.join("workspace.json"),
            serde_json::to_string(&meta).unwrap(),
        )
        .unwrap();
        let mut session = ContestSession::new(
            SessionId::new(id),
            CompetitionKind::Algorithm,
            root.to_path_buf(),
        );
        session.contest = Some(ac_session::session::ContestBinding {
            slug: "abc486".to_owned(),
            kind: None,
        });
        session.phase = phase;
        session
    }

    fn abc486_reference() -> crate::problem_target::ProblemReference {
        crate::problem_target::parse_problem_args(&["abc486".to_owned(), "c".to_owned()])
            .expect("qualified reference")
    }

    fn test_hints(cwd: &Path) -> Hints {
        Hints {
            session: None,
            cwd: cwd.to_path_buf(),
            editing_file: None,
        }
    }

    #[test]
    fn qualified_session_selects_finished_when_no_open_match() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("past");
        std::fs::create_dir_all(&root).unwrap();
        let sessions = vec![qualified_session("s-past", &root, SessionPhase::Finished)];
        let picked = pick_qualified_session(
            sessions,
            &test_hints(tmp.path()),
            &abc486_reference(),
            "abc486",
        )
        .expect("finished contest stays eligible for practice");
        assert_eq!(picked.id.as_str(), "s-past");
    }

    #[test]
    fn qualified_session_never_selects_abandoned() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("dead");
        std::fs::create_dir_all(&root).unwrap();
        let sessions = vec![qualified_session("s-dead", &root, SessionPhase::Abandoned)];
        let err = pick_qualified_session(
            sessions,
            &test_hints(tmp.path()),
            &abc486_reference(),
            "abc486",
        )
        .expect_err("abandoned sessions are never auto-selected");
        assert!(err.to_string().contains("no session for `abc486`"));
    }

    #[test]
    fn qualified_session_prefers_open_over_finished() {
        let tmp = tempfile::tempdir().unwrap();
        let open_root = tmp.path().join("open");
        let done_root = tmp.path().join("done");
        std::fs::create_dir_all(&open_root).unwrap();
        std::fs::create_dir_all(&done_root).unwrap();
        // The finished workspace sits under cwd; open sessions still win.
        let sessions = vec![
            qualified_session("s-done", &done_root, SessionPhase::Finished),
            qualified_session("s-open", &open_root, SessionPhase::Active),
        ];
        let picked = pick_qualified_session(
            sessions,
            &test_hints(&done_root),
            &abc486_reference(),
            "abc486",
        )
        .expect("open session selected");
        assert_eq!(picked.id.as_str(), "s-open");
    }

    #[test]
    fn test_shortcut_case_modes_and_offline_are_mutually_exclusive() {
        assert!(Cli::try_parse_from(["ac", "test", "--full", "--stress"]).is_err());
        assert!(Cli::try_parse_from(["ac", "test", "--full", "--offline"]).is_err());
        assert!(Cli::try_parse_from(["ac", "test", "--stress", "--offline"]).is_err());
        assert!(Cli::try_parse_from(["ac", "test", "--offline"]).is_ok());
        assert!(Cli::try_parse_from(["ac", "test", "--full"]).is_ok());
    }
}
