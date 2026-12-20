//! Non-blocking job runner for in-TUI operations.
//!
//! Every job calls the same `commands::*` cores as the CLI on a named
//! `std::thread`; `set_op_source("tui")` marks the resulting
//! `.ac/activities/<pid>-<seq>.json` records so the dashboard can
//! distinguish TUI-spawned work. Progress/results flow back through
//! the shared `.ac/` files — no duplicated business logic, no
//! channels for job state. Completion toasts arrive via `UiMsg`.

use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use crate::commands;
use crate::state::Project;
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
    /// `ac doctor` rows for the diagnostics modal.
    DoctorDone(Vec<commands::doctor::Check>),
}

/// A unit of work the UI thread hands to a worker.
#[derive(Clone, Debug)]
pub enum Job {
    /// `ac test [slug]` (None = all joined).
    Test {
        /// Problem slug selector.
        slug: Option<String>,
    },
    /// `ac submit <slug>` (language from config when `None`).
    Submit {
        /// Problem slug.
        slug: String,
        /// Language override.
        language: Option<String>,
    },
    /// `ac join <target>`.
    Join {
        /// Contest id or problem reference.
        target: String,
    },
    /// `ac get [slug]` (refresh cases).
    Get {
        /// Problem slug selector.
        slug: Option<String>,
    },
    /// `ac login` (bridge pairing + Turnstile).
    Login,
    /// `ac logout`.
    Logout,
    /// `ac doctor` diagnostics.
    Doctor,
    /// Refresh `.ac/cache/contests.json` from atcoder.jp (silent).
    FetchContests,
    /// Refresh `.ac/cache/diffs.json` from kenkoooo (silent).
    FetchDiffs,
    /// Refresh `.ac/cache/history_<handle>.json` (silent).
    FetchHistory {
        /// `AtCoder` handle to fetch.
        handle: String,
    },
    /// Refresh `.ac/cache/submissions_<handle>.json` (silent).
    FetchSubmissions {
        /// `AtCoder` handle to fetch.
        handle: String,
    },
}

impl Job {
    /// Short label for toasts.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Test { slug } => format!("test {}", slug.as_deref().unwrap_or("all")),
            Self::Submit { slug, .. } => format!("submit {slug}"),
            Self::Join { target } => format!("join {target}"),
            Self::Get { slug } => format!("get {}", slug.as_deref().unwrap_or("all")),
            Self::Login => "login".to_owned(),
            Self::Logout => "logout".to_owned(),
            Self::Doctor => "doctor".to_owned(),
            Self::FetchContests => "fetch contests".to_owned(),
            Self::FetchDiffs => "fetch diffs".to_owned(),
            Self::FetchHistory { handle } => format!("fetch history {handle}"),
            Self::FetchSubmissions { handle } => format!("fetch submissions {handle}"),
        }
    }

    /// Cache fetches degrade silently: no success/failure toasts.
    #[must_use]
    pub fn silent(&self) -> bool {
        matches!(
            self,
            Self::FetchContests
                | Self::FetchDiffs
                | Self::FetchHistory { .. }
                | Self::FetchSubmissions { .. }
        )
    }
}

/// Spawns `job` on a named worker thread. Completion/failure is
/// reported through `tx` as a toast; job progress lands in
/// `.ac/activities/` via the shared command cores.
pub fn spawn(project: Project, job: Job, tx: Sender<UiMsg>) {
    let label = job.label();
    thread::Builder::new()
        .name(format!("ac-tui-{label}"))
        .spawn(move || {
            crate::activity::set_op_source("tui");
            let silent = job.silent();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_job(&project, &job, &tx)
            }));
            match outcome {
                // Silent jobs (cache fetches) report nothing at all.
                _ if silent => {}
                Ok(Ok(())) => send(
                    &tx,
                    UiMsg::Toast {
                        kind: ToastKind::Success,
                        text: format!("{label} finished"),
                    },
                ),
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

/// Executes one job through the shared command core.
fn run_job(project: &Project, job: &Job, tx: &Sender<UiMsg>) -> crate::error::Result<()> {
    let noop = &|_: &str| {};
    match job {
        Job::Test { slug } => {
            commands::test::run_tests(
                project,
                slug.as_deref(),
                None,
                Duration::from_secs(30),
                noop,
            )?;
        }
        Job::Submit { slug, language } => {
            commands::submit::submit_solution(
                project,
                Some(slug),
                language.as_deref(),
                noop,
                &|note| {
                    // Route explanation / wake URL also lands in the
                    // activity notice; surface pairing URLs as toasts.
                    if note.contains("http") {
                        send(
                            tx,
                            UiMsg::Toast {
                                kind: ToastKind::Info,
                                text: note.to_owned(),
                            },
                        );
                    }
                },
            )?;
        }
        Job::Join { target } => {
            commands::join::join_target(project, target, noop, noop)?;
        }
        Job::Get { slug } => {
            commands::get::refresh_targets(project, slug.as_deref(), noop)?;
        }
        Job::Login => {
            let account = commands::login::login_flow(
                project,
                &|url, _port, _dir| {
                    send(
                        tx,
                        UiMsg::Toast {
                            kind: ToastKind::Info,
                            text: format!("login pairing URL: {url}"),
                        },
                    );
                },
                noop,
            )?;
            if let Some(handle) = account {
                let _ = crate::state::save_session_handle(project, &handle);
                send(
                    tx,
                    UiMsg::Toast {
                        kind: ToastKind::Success,
                        text: format!("logged in as {handle}"),
                    },
                );
            }
        }
        Job::Logout => {
            commands::logout::logout_session(project)?;
        }
        Job::Doctor => {
            let checks = commands::doctor::diagnose();
            send(tx, UiMsg::DoctorDone(checks));
        }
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
    }
    Ok(())
}
