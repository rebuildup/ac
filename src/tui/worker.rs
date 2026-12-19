//! Worker-thread spawning for TUI jobs. Each worker runs the same
//! core logic as the CLI commands (`join_target`, `run_tests`,
//! `submit_solution`, `login_flow`, `refresh_targets`) and reports
//! progress/results over an `mpsc` channel — no business logic is
//! duplicated here.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use crate::commands::get::refresh_targets;
use crate::commands::join::join_target;
use crate::commands::login::login_flow;
use crate::commands::submit::submit_solution;
use crate::commands::test::{DEFAULT_TIMEOUT_SECS, run_tests};
use crate::state::Project;
use crate::tui::event::{SpawnSpec, UiEvent};

/// Spawns the worker for `spec`. The sender is cloned per worker;
/// callers keep the original receiver.
pub fn spawn(spec: SpawnSpec, project: Project, tx: Sender<UiEvent>) {
    thread::Builder::new()
        .name(format!("ac-tui-{}", spec.kind.label()))
        .spawn(move || run(spec, project, tx))
        .expect("spawn tui worker");
}

fn phase_tx(tx: &Sender<UiEvent>) -> impl Fn(&str) + Sync {
    let tx = tx.clone();
    move |text: &str| {
        let _ = tx.send(UiEvent::Phase(text.to_owned()));
    }
}

fn note_tx(tx: &Sender<UiEvent>) -> impl Fn(&str) + Sync {
    let tx = tx.clone();
    move |text: &str| {
        let _ = tx.send(UiEvent::Notice(text.to_owned()));
    }
}

fn finish(tx: &Sender<UiEvent>, result: crate::error::Result<()>) {
    let error = result.err().map(|e| e.to_string());
    let _ = tx.send(UiEvent::JobFinished { error });
}

fn run(spec: SpawnSpec, project: Project, tx: Sender<UiEvent>) {
    let phase = phase_tx(&tx);
    let result = match spec.kind {
        crate::tui::event::JobKind::Join => {
            let Some(target) = spec.arg else {
                return finish(
                    &tx,
                    Err(crate::error::AppError::usage("join needs a target")),
                );
            };
            join_target(&project, &target, &phase, &note_tx(&tx)).map(|joined| {
                let _ = tx.send(UiEvent::ProblemsChanged);
                let _ = tx.send(UiEvent::Notice(format!(
                    "joined {} problem(s)",
                    joined.len()
                )));
            })
        }
        crate::tui::event::JobKind::Get => refresh_targets(&project, None, &phase).map(|r| {
            let _ = tx.send(UiEvent::Refreshed { count: r.len() });
        }),
        crate::tui::event::JobKind::Test => {
            let slug = spec.arg.unwrap_or_default();
            run_tests(
                &project,
                Some(&slug),
                None,
                Duration::from_secs(DEFAULT_TIMEOUT_SECS),
                &phase,
            )
            .map(|report| {
                let _ = tx.send(UiEvent::TestDone {
                    slug,
                    report: Box::new(report),
                });
            })
        }
        crate::tui::event::JobKind::Submit => {
            let slug = spec.arg.clone().unwrap_or_default();
            submit_solution(&project, Some(&slug), "rust", &phase, &note_tx(&tx)).map(|report| {
                let _ = tx.send(UiEvent::SubmitDone {
                    slug,
                    report: Box::new(report),
                });
            })
        }
        crate::tui::event::JobKind::Login => {
            let tx2 = tx.clone();
            login_flow(
                &project,
                &move |url: &str, _port: u16, _dir: &PathBuf| {
                    let _ = tx2.send(UiEvent::Pairing(url.to_owned()));
                },
                &phase,
            )
            .map(|account| {
                let _ = tx.send(UiEvent::LoginDone { account });
            })
        }
    };
    finish(&tx, result);
}
