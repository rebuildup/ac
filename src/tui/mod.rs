//! Resident interactive dashboard launched by bare `atc` on a TTY.
//!
//! Dual-path live monitor: every tick the panel re-reads
//! `.atc/activities/<pid>-<seq>.json` (parallel CLI *and* TUI jobs),
//! `.atc/results/<contest>/<task>.json`, `session.json`,
//! `config.json`, each problem's `src/<label>.rs` mtime, and the
//! selected problem's `cases/<label>/` I/O files. The problem list
//! itself is filesystem-derived (`<contest>/cases/<label>/` +
//! `src/<label>.rs`). Actions
//! (test/submit/join/get/login/logout/doctor) spawn the same
//! `commands::*` cores on worker threads; their progress flows back
//! through `.atc/` — identical to running the CLI in another pane.
//!
//! Overlays (command palette, settings, join/submit/doctor/help
//! modals) and toasts are pure `AppState` mutations driven by
//! `input.rs`; worker completions arrive over an mpsc channel.

mod input;
mod layout;
mod overlays;
mod render;
mod state;
mod theme;
mod widgets;
mod worker;

use std::io::{self, IsTerminal};
use std::sync::mpsc;
use std::sync::{Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::Duration;

use crossterm::event::{DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::commands::doctor::Check;
use crate::error::{AppError, Result};
use crate::tui::layout::Rects;
use crate::tui::state::{AppState, DoctorRow};
use crate::tui::worker::UiMsg;
use crate::workspace::{require_root, scope_here};

/// Poll interval: file sync + input latency stay under ~150 ms.
const TICK: Duration = Duration::from_millis(150);

/// Whether bare `atc` may launch the panel: never under `--json`, and
/// only when both stdin and stdout are terminals.
#[must_use]
pub fn launchable(json: bool) -> bool {
    can_launch(json, io::stdin().is_terminal(), io::stdout().is_terminal())
}

/// Pure launch decision, factored out for tests.
#[must_use]
fn can_launch(json: bool, stdin_tty: bool, stdout_tty: bool) -> bool {
    !json && stdin_tty && stdout_tty
}

/// Runs the panel until `q`/`Ctrl+C`.
///
/// # Errors
///
/// Terminal setup failures, project/state errors, I/O errors.
pub fn run() -> Result<()> {
    let project = require_root()?;
    // A resident TUI is a long-lived `atc` process: keep the bridge
    // slot ensured so the extension can reach `/state` (and the
    // session relay) for the whole session, not only
    // while a worker command runs.
    crate::bridge::ensure_state(&project);
    let guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))
        .map_err(|e| AppError::env(format!("terminal init failed: {e}")))?;
    terminal
        .clear()
        .map_err(|e| AppError::env(format!("terminal clear failed: {e}")))?;

    let (tx, rx) = mpsc::channel::<UiMsg>();
    let mut state = AppState::new(&project);
    // The dashboard opens on the same scope the CLI would resolve
    // from this directory; invalid problem metadata fails loudly
    // here instead of silently widening the selection.
    state.apply_scope(&scope_here(&project)?);
    state.sync(&project);
    let mut rects = draw::render_frame(&mut terminal, &state)?;

    loop {
        drain_messages(&mut state, &rx);
        state.sync(&project);
        if crossterm::event::poll(TICK)
            .map_err(|e| AppError::env(format!("terminal poll failed: {e}")))?
        {
            match crossterm::event::read()
                .map_err(|e| AppError::env(format!("terminal read failed: {e}")))?
            {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    input::handle_key(&mut state, &project, key, &rects);
                }
                Event::Mouse(mouse) => input::handle_mouse(&mut state, &rects, mouse),
                _ => {}
            }
        }
        if state.quit {
            break;
        }
        state.queue_saved_source();
        for job in state.pending_jobs.drain(..) {
            if job.builds() {
                state.save_jobs.started();
            }
            worker::spawn(project.clone(), job, tx.clone());
        }
        // Selection/filter changes outside the arrow keys (contest
        // switch, palette goto, auto-follow, watch-join) leave the
        // rail window stale; re-anchor it now that `rects` is known.
        if state.rail_anchor_pending {
            state.rail_anchor_pending = false;
            state.ensure_rail_visible(layout::rail_visible_rows(&rects));
        }
        state.tick += 1;
        rects = draw::render_frame(&mut terminal, &state)?;
    }
    drop(guard);
    Ok(())
}

/// Applies every queued worker message to the dashboard state.
fn drain_messages(state: &mut AppState, rx: &mpsc::Receiver<UiMsg>) {
    while let Ok(msg) = rx.try_recv() {
        match msg {
            UiMsg::Toast { kind, text } => state.push_toast(kind, text),
            UiMsg::SubmitFailed(err) => submit_feedback(state, &err),
            UiMsg::SubmitPrepared { request, outcome } => {
                if matches!(state.overlay, state::Overlay::SubmitPreparing { request: pending, .. } if request == pending)
                {
                    match outcome {
                        Ok(plan) => state.overlay = state::Overlay::SubmitConfirm(plan),
                        Err(err) => submit_feedback(state, &err),
                    }
                }
            }
            UiMsg::DoctorDone(checks) => {
                state.doctor_checks = Some(checks.iter().map(doctor_row).collect());
            }
            UiMsg::RustUpdateDone {
                request,
                contest,
                result,
            } => {
                if let state::Overlay::RustUpdate {
                    request: current,
                    contest: active,
                    result: shown,
                    scroll,
                } = &mut state.overlay
                    && *current == request
                    && *active == contest
                {
                    *shown = Some(result);
                    *scroll = 0;
                }
            }
            UiMsg::CargoDone => state.save_jobs.finished(),
        }
    }
}

fn submit_feedback(state: &mut AppState, err: &AppError) {
    state.overlay = state::Overlay::SubmitFeedback {
        message: err.to_string(),
        browser_url: err.browser_url().map(str::to_owned),
    };
}

/// Maps a doctor [`Check`] to a display row.
fn doctor_row(check: &Check) -> DoctorRow {
    DoctorRow {
        name: check.name.to_owned(),
        status: if check.ok {
            "ok".to_owned()
        } else if check.warn {
            "warn".to_owned()
        } else {
            "fail".to_owned()
        },
        detail: check.detail.clone(),
    }
}

/// Draws one frame through the terminal, returning the [`Rects`].
mod draw {
    use super::{AppError, AppState, Rects, Result};
    use ratatui::Terminal;
    use ratatui::backend::CrosstermBackend;
    use std::io;

    /// Renders via [`crate::tui::render`] inside `terminal.draw`.
    pub(crate) fn render_frame(
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
        state: &AppState,
    ) -> Result<Rects> {
        let mut rects = Rects::empty();
        terminal
            .draw(|frame| rects = crate::tui::render::render(frame, state))
            .map_err(|e| AppError::env(format!("terminal draw failed: {e}")))?;
        Ok(rects)
    }
}

/// Terminal mode guard: raw mode + alternate screen + mouse capture +
/// hidden cursor, restored on drop *and* on panic via a chained panic
/// hook. The hook restores only for panics on the thread that entered
/// the guard: worker jobs run under `catch_unwind`, and the panic hook
/// fires before the catch — an unguarded restore would tear down the
/// UI mid-session on any worker panic.
struct TerminalGuard;

/// Thread that currently owns the terminal (`None` = disarmed). The
/// panic hook compares it against the panicking thread.
static TERMINAL_OWNER: Mutex<Option<ThreadId>> = Mutex::new(None);

fn terminal_owner() -> MutexGuard<'static, Option<ThreadId>> {
    TERMINAL_OWNER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `true` when a panic on the current thread should restore the
/// terminal — i.e. the guard is armed and this thread entered it.
fn panic_owns_terminal() -> bool {
    *terminal_owner() == Some(std::thread::current().id())
}

impl TerminalGuard {
    fn enter() -> Result<Self> {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if panic_owns_terminal() {
                restore_terminal();
            }
            previous(info);
        }));
        if let Err(err) = enable_raw_mode() {
            return Err(AppError::env(format!("raw mode failed: {err}")));
        }
        if let Err(err) = execute!(
            io::stdout(),
            EnterAlternateScreen,
            EnableMouseCapture,
            crossterm::cursor::Hide
        ) {
            // The guard is not yet constructed, so `Drop` cannot run:
            // roll back the partial setup manually.
            restore_terminal();
            return Err(AppError::env(format!("terminal setup failed: {err}")));
        }
        *terminal_owner() = Some(std::thread::current().id());
        Ok(Self)
    }
}

fn restore_terminal() {
    let _ = execute!(
        io::stdout(),
        DisableMouseCapture,
        LeaveAlternateScreen,
        crossterm::cursor::Show
    );
    let _ = disable_raw_mode();
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        *terminal_owner() = None;
        restore_terminal();
    }
}

#[cfg(test)]
mod tests {
    use super::{UiMsg, can_launch, doctor_row, drain_messages};
    use crate::commands::doctor::Check;
    use crate::tui::state::ToastKind;
    use std::sync::mpsc;

    #[test]
    fn launch_requires_tty_and_no_json() {
        assert!(can_launch(false, true, true));
        assert!(!can_launch(true, true, true)); // --json never launches
        assert!(!can_launch(false, false, true)); // piped stdin
        assert!(!can_launch(false, true, false)); // piped stdout
        assert!(!can_launch(false, false, false));
    }

    #[test]
    fn doctor_rows_map_status() {
        let check = Check {
            name: "cargo",
            ok: false,
            warn: true,
            detail: "missing".to_owned(),
            data: None,
        };
        let row = doctor_row(&check);
        assert_eq!(row.status, "warn");
        assert_eq!(row.name, "cargo");
        let ok = Check {
            name: "rust",
            ok: true,
            warn: false,
            detail: String::new(),
            data: None,
        };
        assert_eq!(doctor_row(&ok).status, "ok");
    }

    #[test]
    fn pending_jobs_spawned_and_drained() {
        // drain_messages applies worker messages without panicking.
        let (tx, rx) = mpsc::channel();
        tx.send(UiMsg::Toast {
            kind: ToastKind::Info,
            text: "hi".to_owned(),
        })
        .expect("send");
        let mut state = crate::tui::state::fixture_state(&[]);
        drain_messages(&mut state, &rx);
        assert_eq!(state.toasts.len(), 1);
    }

    #[test]
    fn panic_restore_only_for_owner_thread() {
        use std::sync::mpsc::channel;
        // Disarmed: no thread owns the terminal.
        assert!(!super::panic_owns_terminal());

        // Arm the guard for a worker thread: only that thread may
        // restore — this (main) thread must not while it is armed.
        let (id_tx, id_rx) = channel();
        let (go_tx, go_rx) = channel();
        let worker = std::thread::spawn(move || {
            id_tx.send(std::thread::current().id()).expect("send id");
            go_rx.recv().expect("go");
            super::panic_owns_terminal()
        });
        let worker_id = id_rx.recv().expect("recv id");
        *super::terminal_owner() = Some(worker_id);
        go_tx.send(()).expect("go");
        assert!(worker.join().expect("join worker"));
        assert!(!super::panic_owns_terminal());

        // Re-arm for this thread: now it owns the terminal.
        *super::terminal_owner() = Some(std::thread::current().id());
        assert!(super::panic_owns_terminal());
        *super::terminal_owner() = None;
        assert!(!super::panic_owns_terminal());
    }
}
