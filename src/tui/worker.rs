//! Non-blocking job runner for in-TUI operations.
//!
//! Every job calls the same `commands::*` cores as the CLI on a named
//! `std::thread`; `set_op_source("tui")` marks the resulting
//! `.atc/activities/<pid>-<seq>.json` records so the dashboard can
//! distinguish TUI-spawned work. Progress/results flow back through
//! the shared `.atc/` files — no duplicated business logic, no
//! channels for job state. Completion toasts arrive via `UiMsg`.

use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use crate::commands;
use crate::commands::submit::SubmitPlan;
use crate::state::WorkspaceRoot;
use crate::tui::state::ToastKind;

/// UI-bound message from a finished (or failed) worker job.
#[derive(Debug)]
pub enum UiMsg {
    /// Toast to display (auto-dismiss per kind).
    Toast {
        /// Severity.
        kind: ToastKind,
        /// Message text.
        text: String,
    },
    /// Submission stopped or needs an official-page check.
    SubmitFailed(crate::error::AppError),
    /// Result of checking the official form before TUI confirmation.
    SubmitPrepared {
        /// Opening action tied to this result.
        request: u64,
        /// Verified plan or recovery instructions.
        outcome: crate::error::Result<Arc<SubmitPlan>>,
    },
    /// `atc doctor` rows for the diagnostics modal.
    DoctorDone(Vec<commands::doctor::Check>),
    RustUpdateDone {
        request: u64,
        contest: String,
        result: Result<crate::rust_env::update::Report, String>,
    },
    /// A test or prepare job released its slot in the save scheduler.
    CargoDone,
}

/// A unit of work the UI thread hands to a worker.
#[derive(Clone, Debug)]
pub enum Job {
    /// `atc test [problem]` (None = all joined). `problem` is a
    /// selector string — the official task id is used for
    /// dashboard-spawned jobs since it is unique workspace-wide.
    Test {
        /// Problem selector.
        problem: Option<String>,
    },
    /// Explicit preparation or a silent save-triggered prebuild.
    Prepare {
        /// Problem selector, if scoped to a joined contest or solution.
        problem: Option<String>,
        /// Prepare dependencies without running a solution build.
        dependencies_only: bool,
        /// Background prebuilds do not interrupt the editor workflow.
        quiet: bool,
    },
    /// Fetch submit details before the POST path.
    PrepareSubmit {
        /// Pinned problem selection.
        problem: Box<crate::workspace::ProblemRef>,
        /// Requested official Rust option.
        language: String,
        /// Opening action tied to this result.
        request: u64,
    },
    /// Execute the exact TUI-confirmed submission.
    Submit(Arc<SubmitPlan>),
    /// `atc join <target>`.
    Join {
        /// Contest id or problem reference.
        target: String,
    },
    /// `atc get [problem]` (refresh cases).
    Get {
        /// Problem selector.
        problem: Option<String>,
    },
    /// `atc login` (bridge pairing + Turnstile).
    Login,
    /// `atc logout`.
    Logout,
    /// `atc doctor` diagnostics.
    Doctor,
    /// Revalidate the official Rust environment.
    SyncRust,
    /// Inspect the generated Rust files, or apply an inspected plan.
    RustUpdate {
        request: u64,
        contest: String,
        plan: Option<String>,
    },
    /// Refresh `.atc/cache/contests.json` from atcoder.jp (silent).
    FetchContests,
    /// Refresh `.atc/cache/diffs.json` from kenkoooo (silent).
    FetchDiffs,
    /// Refresh `.atc/cache/history_<handle>.json` (silent).
    FetchHistory {
        /// `AtCoder` handle to fetch.
        handle: String,
    },
    /// Refresh `.atc/cache/submissions_<handle>.json` (silent).
    FetchSubmissions {
        /// `AtCoder` handle to fetch.
        handle: String,
    },
    /// Resolve the account handle for a session that lacks one
    /// (cookie imported without `/settings` parse). Silent.
    ResolveHandle,
}

impl Job {
    /// Short label for toasts.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Test { problem } => {
                format!("test {}", problem.as_deref().unwrap_or("all"))
            }
            Self::Prepare {
                dependencies_only: true,
                ..
            } => "prepare dependencies".to_owned(),
            Self::Prepare { problem, .. } => {
                format!("prepare {}", problem.as_deref().unwrap_or("solution"))
            }
            Self::PrepareSubmit { problem, .. } => format!("check {}", problem.key()),
            Self::Submit(plan) => format!("submit {}", plan.problem.key()),
            Self::Join { target } => format!("join {target}"),
            Self::Get { problem } => {
                format!("get {}", problem.as_deref().unwrap_or("all"))
            }
            Self::Login => "login".to_owned(),
            Self::Logout => "logout".to_owned(),
            Self::Doctor => "doctor".to_owned(),
            Self::SyncRust => "sync Rust environment".to_owned(),
            Self::RustUpdate { contest, .. } => format!("update Rust environment for {contest}"),
            Self::FetchContests => "fetch contests".to_owned(),
            Self::FetchDiffs => "fetch diffs".to_owned(),
            Self::FetchHistory { handle } => format!("fetch history {handle}"),
            Self::FetchSubmissions { handle } => format!("fetch submissions {handle}"),
            Self::ResolveHandle => "resolve account".to_owned(),
        }
    }

    /// Cache fetches degrade silently: no success/failure toasts.
    #[must_use]
    pub fn silent(&self) -> bool {
        matches!(
            self,
            Self::PrepareSubmit { .. }
                | Self::Prepare { quiet: true, .. }
                | Self::FetchContests
                | Self::FetchDiffs
                | Self::FetchHistory { .. }
                | Self::FetchSubmissions { .. }
                | Self::ResolveHandle
        )
    }

    pub(crate) fn builds(&self) -> bool {
        matches!(self, Self::Test { .. } | Self::Prepare { .. })
    }
}

/// Spawns `job` on a named worker thread. Completion/failure is
/// reported through `tx` as a toast; job progress lands in
/// `.atc/activities/` via the shared command cores.
pub fn spawn(project: WorkspaceRoot, job: Job, tx: Sender<UiMsg>) {
    let label = job.label();
    thread::Builder::new()
        .name(format!("atc-tui-{label}"))
        .spawn(move || {
            crate::activity::set_op_source("tui");
            let silent = job.silent();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_job(&project, &job, &tx)
            }));
            if job.builds() {
                send(&tx, UiMsg::CargoDone);
            }
            match outcome {
                // Silent jobs (cache fetches) report nothing at all.
                _ if silent => {}
                Ok(Ok(())) if job.builds() || matches!(job, Job::RustUpdate { .. }) => {}
                Ok(Ok(())) => send(
                    &tx,
                    UiMsg::Toast {
                        kind: ToastKind::Success,
                        text: format!("{label} finished"),
                    },
                ),
                Ok(Err(err)) if matches!(job, Job::Submit(_)) => {
                    send(&tx, UiMsg::SubmitFailed(err));
                }
                Ok(Err(err)) => send(
                    &tx,
                    UiMsg::Toast {
                        kind: ToastKind::Error,
                        text: format!("{label} failed: {err}"),
                    },
                ),
                Err(_) => send(
                    &tx,
                    UiMsg::Toast {
                        kind: ToastKind::Error,
                        text: format!("{label} panicked"),
                    },
                ),
            }
        })
        .expect("spawn tui worker");
}

fn send(tx: &Sender<UiMsg>, msg: UiMsg) {
    let _ = tx.send(msg);
}

/// Routes command-core notices and warnings to the UI.
fn forward_note(tx: &Sender<UiMsg>, note: &str) {
    if note.contains("http") || note.starts_with("warning") {
        send(
            tx,
            UiMsg::Toast {
                kind: if note.starts_with("warning") {
                    ToastKind::Warn
                } else {
                    ToastKind::Info
                },
                text: note.to_owned(),
            },
        );
    }
}

fn run_test(
    scope: &crate::workspace::Scope,
    problem: Option<&str>,
    tx: &Sender<UiMsg>,
) -> crate::error::Result<()> {
    let report = commands::test::run_tests(
        &scope.root,
        scope,
        problem,
        None,
        Duration::from_secs(30),
        &commands::test::TestEvents {
            phase: &|_| {},
            note: &|note| forward_note(tx, note),
            finished_target: &|_| {},
        },
    )?;
    let (kind, outcome) = if report.all_pass {
        (ToastKind::Success, "all cases passed")
    } else {
        (ToastKind::Error, "some cases failed")
    };
    send(
        tx,
        UiMsg::Toast {
            kind,
            text: format!("{outcome} · {}", report.timing),
        },
    );
    Ok(())
}

fn run_login(project: &WorkspaceRoot, tx: &Sender<UiMsg>) -> crate::error::Result<()> {
    let noop = &|_: &str| {};
    let account = commands::login::login_flow(
        project,
        false,
        &|_url, _port, _dir| {
            send(
                tx,
                UiMsg::Toast {
                    kind: ToastKind::Info,
                    text: "Sign in in the browser. If it did not open, cancel and run atc login --show-pairing-url".to_owned(),
                },
            );
        },
        noop,
    )?;
    if let Some(handle) = account {
        send(
            tx,
            UiMsg::Toast {
                kind: ToastKind::Success,
                text: format!("logged in as {handle}"),
            },
        );
    }
    Ok(())
}

/// Executes one job through the shared command core. Jobs always
/// resolve against the whole workspace (collection scope): the
/// dashboard shows every joined problem regardless of the directory
/// `atc` was launched from.
fn run_job(project: &WorkspaceRoot, job: &Job, tx: &Sender<UiMsg>) -> crate::error::Result<()> {
    let noop = &|_: &str| {};
    let scope = crate::workspace::Scope {
        root: project.clone(),
        kind: crate::workspace::ScopeKind::Collection,
    };
    match job {
        Job::Test { problem } => run_test(&scope, problem.as_deref(), tx)?,
        Job::Prepare {
            problem,
            dependencies_only,
            quiet,
        } => {
            let scope = if *dependencies_only && problem.is_none() {
                crate::workspace::scope::resolve_scope(&scope.root, &scope.root.root)?
            } else {
                scope
            };
            let result =
                commands::test::prepare::prepare(&scope, problem.as_deref(), *dependencies_only)?;
            if !quiet {
                send(
                    tx,
                    UiMsg::Toast {
                        kind: ToastKind::Success,
                        text: result.to_string(),
                    },
                );
            }
        }
        Job::PrepareSubmit {
            problem,
            language,
            request,
        } => {
            let outcome =
                commands::submit::prepare_confirmation(project, &scope, problem, language)
                    .map(Arc::new);
            send(
                tx,
                UiMsg::SubmitPrepared {
                    request: *request,
                    outcome,
                },
            );
        }
        Job::Submit(plan) => {
            commands::submit::submit_solution(
                project,
                &scope,
                Some(&plan.problem.key()),
                Some(&plan.requested_language),
                Some(plan),
                noop,
                &|note| forward_note(tx, note),
            )?;
        }
        Job::Join { target } => {
            commands::join::join_target(project, target, noop, &|note| forward_note(tx, note))?;
        }
        Job::Get { problem } => {
            commands::get::refresh_targets(project, &scope, problem.as_deref(), noop)?;
        }
        Job::Login => run_login(project, tx)?,
        Job::Logout => commands::logout::logout_session(project)?,
        Job::Doctor => {
            let checks = commands::doctor::diagnose();
            send(tx, UiMsg::DoctorDone(checks));
        }
        Job::SyncRust => forward_note(tx, &crate::rust_env::sync_from_tui(project)?),
        Job::RustUpdate {
            request,
            contest,
            plan,
        } => send(
            tx,
            UiMsg::RustUpdateDone {
                request: *request,
                contest: contest.clone(),
                result: crate::rust_env::update::run_for_contest(project, contest, plan.as_deref())
                    .map_err(|error| error.to_string()),
            },
        ),
        Job::FetchContests => {
            let _ = crate::cache::refresh_contests(project);
        }
        Job::FetchDiffs => {
            let _ = crate::cache::refresh_diffs(project);
        }
        Job::FetchHistory { handle } => {
            let _ = crate::cache::refresh_history(project, handle);
        }
        Job::FetchSubmissions { handle } => {
            let _ = crate::cache::refresh_submissions(project, handle);
        }
        Job::ResolveHandle => {
            resolve_handle(project);
        }
    }
    Ok(())
}

/// Fills in `session.json`'s `handle` when a session credential
/// exists but the account name was never recorded (e.g. `/settings`
/// parse miss during `atc login`). The dashboard re-reads the file
/// every tick, so persisting is enough — no message needed.
fn resolve_handle(project: &WorkspaceRoot) {
    let Some(info) = crate::state::load_session_info(project) else {
        return;
    };
    if info.handle.is_some() {
        return;
    }
    let generation = info.generation.clone();
    let client = crate::http::Client::new(project.clone());
    let outcome = crate::atcoder::check_session(&client);
    // A definitive rejection — `/settings` redirected to `/login`
    // (`Anonymous`, or the request-layer "session expired" usage
    // error) — means the credential is dead: drop it so the UI stops
    // claiming "signed in". Both the handle write and the delete are
    // generation-conditional under the credentials lock: a session
    // imported by a concurrent `atc login`, a logout, or a cookie
    // rotation mid-request can never be clobbered. The generation —
    // not the cookie — is the staleness key because AtCoder rotates
    // `REVEL_SESSION` within one login.
    let dead = match &outcome {
        Ok((crate::http::AuthState::Anonymous, _)) => true,
        Err(err) => err.code() == 1,
        _ => false,
    };
    match outcome {
        Ok((crate::http::AuthState::Authenticated, Some(handle))) => {
            let _ = crate::state::save_session_handle_for_generation(
                project,
                &handle,
                generation.as_deref(),
            );
        }
        _ if dead => {
            let _ = crate::state::clear_session_for_generation(project, generation.as_deref());
        }
        _ => {}
    }
}
