//! `ac` command line: clap tree, dispatch, and the session command
//! group. Domain groups whose backends land later (#22–#39) resolve
//! their target first, then hit the daemon's `unimplemented` stub —
//! see [`crate::proto::STUB_METHODS`] and `docs/cli.md`.

use std::path::PathBuf;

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
    about = "AtCoder integrated competitive-programming environment (provisional name)"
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
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Competition sessions (競技): create, inspect, resolve targets.
    Session {
        #[command(subcommand)]
        command: SessionCommand,
    },
    /// `AtCoder` contests: discovery, detail, and the join flow.
    Contest {
        #[command(subcommand)]
        command: ContestCommand,
    },
    /// Problems (問題) within a session.
    Problem {
        #[command(subcommand)]
        command: ProblemCommand,
    },
    /// Algorithm competition engine.
    Algorithm {
        #[command(subcommand)]
        command: AlgorithmCommand,
    },
    /// Heuristic competition engine.
    Heuristic {
        #[command(subcommand)]
        command: HeuristicCommand,
    },
    /// Submission pipeline (提出).
    Submit {
        #[command(subcommand)]
        command: SubmitCommand,
    },
    /// Results and history (成績).
    Results {
        #[command(subcommand)]
        command: ResultsCommand,
    },
    /// Report availability and versions of external tools this project relies on.
    Doctor,
    /// Daemon control; bare `ac daemon` runs the daemon in the foreground.
    Daemon {
        #[command(subcommand)]
        command: Option<DaemonCommand>,
    },
    /// Print shell completions for bash, zsh, or fish.
    Completions {
        /// Target shell.
        shell: clap_complete::Shell,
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
        /// Session id.
        id: SessionId,
    },
    /// Show session phase plus official-window timing.
    Status {
        /// Session id.
        id: SessionId,
    },
}

#[derive(Subcommand)]
enum ContestCommand {
    /// List contests from the official list page.
    List,
    /// Show one contest's detail, registration signal, and rules facts.
    Show {
        /// Contest slug (e.g. `abc351`).
        slug: String,
    },
    /// Join a contest: official registration, session creation, rules
    /// fetch, and workspace generation.
    Join(JoinArgs),
}

#[derive(clap::Args)]
struct JoinArgs {
    /// Contest slug to join (e.g. `abc351`, `ahc001`).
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
    /// Show one problem.
    Get {
        /// Problem id (e.g. `abc351_a`).
        id: String,
    },
}

#[derive(Subcommand)]
enum AlgorithmCommand {
    /// Run local tests for the resolved target.
    Test,
    /// List generated test cases.
    Cases,
}

#[derive(Subcommand)]
enum HeuristicCommand {
    /// Run a heuristic evaluation.
    Eval,
    /// List recorded experiments.
    Experiments,
}

#[derive(Subcommand)]
enum SubmitCommand {
    /// Preview the fixed submission: resolved problem/language plus the
    /// exact bytes, SHA-256, and byte length that `submit send` would post.
    Preview {
        /// Explicit source file; defaults to the editing-file hint.
        source: Option<PathBuf>,
        /// Language name/pattern resolved on the live submit form.
        #[arg(long, default_value = "rust")]
        language: String,
        /// Task screen name; derived from the workspace when omitted.
        #[arg(long)]
        problem: Option<String>,
        /// Copy the exact payload bytes to the clipboard.
        #[arg(long)]
        copy: bool,
    },
    /// Submit the resolved source through the submission pipeline.
    Send {
        /// Explicit source file; defaults to the editing-file hint.
        source: Option<PathBuf>,
        /// Language name/pattern resolved on the live submit form.
        #[arg(long, default_value = "rust")]
        language: String,
        /// Task screen name; derived from the workspace when omitted.
        #[arg(long)]
        problem: Option<String>,
    },
    /// Show submission status; advances tracking/reconciliation one step.
    Status {
        /// Submission id.
        id: String,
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
enum DaemonCommand {
    /// Report daemon reachability and session count without spawning it.
    Status,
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
        // Canonicalize when the file exists so the hint matches the
        // daemon's canonicalized workspace roots; fall back to a plain
        // absolute path for not-yet-created files.
        let editing_file = cli
            .file
            .as_deref()
            .map(|path| path.canonicalize().or_else(|_| std::path::absolute(path)))
            .transpose()
            .map_err(|err| CommandError::failure(format!("cannot resolve --file: {err}")))?;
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

/// Entry point; maps the parsed command onto a [`RunResult`].
pub fn run() -> std::process::ExitCode {
    let cli = Cli::parse();
    let output = if cli.json {
        Output::Json
    } else {
        Output::Human
    };
    client::finish(dispatch(&cli, output))
}

fn dispatch(cli: &Cli, output: Output) -> RunResult {
    match &cli.command {
        Commands::Session { command } => session_command(command, cli, output),
        Commands::Contest { command } => contest_command(command, output),
        Commands::Problem { command } => problem_command(command, cli, output),
        Commands::Algorithm { command } => algorithm_command(command, cli, output),
        Commands::Heuristic { command } => heuristic_command(command, cli, output),
        Commands::Submit { command } => submit_command(command, cli, output),
        Commands::Results { command } => results_command(command, cli, output),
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
            let value = client::call(proto::SESSION_PREPARE, json!({ "id": id.as_str() }))?;
            output::emit(output, &value, render_prepare_result);
            Ok(())
        }
        SessionCommand::Status { id } => {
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
            let value = client::call(proto::CONTEST_SHOW, json!({ "slug": slug }))?;
            output::emit(output, &value, render_contest_show);
            Ok(())
        }
        ContestCommand::Join(args) => {
            let workspace = args
                .workspace
                .as_ref()
                .map(std::path::absolute)
                .transpose()
                .map_err(|err| CommandError::usage(format!("cannot resolve --workspace: {err}")))?;
            let params = proto::ContestJoinParams {
                slug: args.slug.clone(),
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

fn problem_command(command: &ProblemCommand, cli: &Cli, output: Output) -> RunResult {
    match command {
        ProblemCommand::List => resolve_then_call(cli, output, proto::PROBLEM_LIST, false, None),
        ProblemCommand::Get { id: _ } => {
            resolve_then_call(cli, output, proto::PROBLEM_GET, false, None)
        }
    }
}

fn algorithm_command(command: &AlgorithmCommand, cli: &Cli, output: Output) -> RunResult {
    match command {
        AlgorithmCommand::Test => {
            resolve_then_call(cli, output, proto::ALGORITHM_TEST, false, None)
        }
        AlgorithmCommand::Cases => {
            resolve_then_call(cli, output, proto::ALGORITHM_CASES, false, None)
        }
    }
}

fn heuristic_command(command: &HeuristicCommand, cli: &Cli, output: Output) -> RunResult {
    match command {
        HeuristicCommand::Eval => {
            resolve_then_call(cli, output, proto::HEURISTIC_EVAL, false, None)
        }
        HeuristicCommand::Experiments => {
            resolve_then_call(cli, output, proto::HEURISTIC_EXPERIMENTS, false, None)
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
            language,
            problem.clone(),
            *copy,
        ),
        SubmitCommand::Send {
            source,
            language,
            problem,
        } => submit_send(cli, output, source.clone(), language, problem.clone()),
        SubmitCommand::Status { id } => {
            let value = client::call(proto::SUBMIT_STATUS, json!({ "id": id }))?;
            output::emit(output, &value, render_submit_status);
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

/// Resolves the submit target conservatively, then wraps it with the
/// language/problem overrides into [`proto::SubmitParams`] for
/// `submit.preview`/`submit.send`.
fn submit_params(
    cli: &Cli,
    source: Option<PathBuf>,
    language: &str,
    problem: Option<String>,
) -> Result<serde_json::Value, CommandError> {
    let hints = Hints::from_cli(cli)?;
    let request = hints.submit_request(source);
    let params = serde_json::to_value(&request)
        .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;
    let resolved = client::call(proto::SESSION_RESOLVE_SUBMIT, params)?;
    let target: SubmitTarget = serde_json::from_value(resolved)
        .map_err(|err| CommandError::failure(format!("cannot decode target: {err}")))?;
    serde_json::to_value(proto::SubmitParams {
        target,
        language: language.to_owned(),
        problem,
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
    language: &str,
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

/// `submit send`: plan → persist intent → single POST attempt through
/// the daemon's submission pipeline.
fn submit_send(
    cli: &Cli,
    output: Output,
    source: Option<PathBuf>,
    language: &str,
    problem: Option<String>,
) -> RunResult {
    let params = submit_params(cli, source, language, problem)?;
    let value = client::call(proto::SUBMIT_SEND, params)?;
    output::emit(output, &value, render_submit_send);
    Ok(())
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
                        "pid": pong["pid"],
                        "sessions": sessions,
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
                } else {
                    println!("daemon not running");
                }
            });
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Human renderers. Each takes the daemon's JSON result value.
// ---------------------------------------------------------------------------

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
