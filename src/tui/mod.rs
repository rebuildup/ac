//! Minimal non-blocking TUI launched by bare `ac` on a TTY.
//!
//! Architecture (design constraint: no 778 KB TUI regression):
//! `ratatui` + `crossterm` only, no tokio, no daemon. The main loop
//! polls input every 80 ms so `q`/`Ctrl+C` and scrolling always work;
//! every command runs on a worker thread and reports over `mpsc`.
//! Business logic is *not* duplicated — workers call the same
//! `commands::*` core functions the CLI uses.

mod event;
mod keys;
mod render;
mod state;
mod views;
mod worker;

use std::io::{self, IsTerminal};
use std::sync::mpsc;
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::error::{AppError, Result};
use crate::state::require_project;
use crate::tui::event::{Intent, UiEvent};
use crate::tui::keys::Key;
use crate::tui::state::AppState;

/// Poll interval: keeps input latency low while leaving CPU idle.
const TICK: Duration = Duration::from_millis(80);

/// Whether bare `ac` may launch the TUI: never under `--json`, and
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

/// Runs the TUI until `q`/`Ctrl+C`.
///
/// # Errors
///
/// Terminal setup failures, project/state errors, I/O errors.
pub fn run() -> Result<()> {
    let project = require_project()?;
    let guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))
        .map_err(|e| AppError::env(format!("terminal init failed: {e}")))?;
    terminal
        .clear()
        .map_err(|e| AppError::env(format!("terminal clear failed: {e}")))?;

    let (tx, rx) = mpsc::channel::<UiEvent>();
    let mut state = AppState::new(&project)?;

    loop {
        while let Ok(event) = rx.try_recv() {
            state.apply_event(event);
        }
        if let Err(err) = state.sync_project(&project) {
            state.apply_event(UiEvent::Notice(format!("state reload failed: {err}")));
        }
        if let Some(slug) = state.selected_entry().map(|e| e.slug.clone()) {
            state.ensure_statement(&project, &slug);
        }

        if crossterm::event::poll(TICK)
            .map_err(|e| AppError::env(format!("terminal poll failed: {e}")))?
        {
            if let Event::Key(key) = crossterm::event::read()
                .map_err(|e| AppError::env(format!("terminal read failed: {e}")))?
            {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if let Some(intent) = dispatch(&mut state, key) {
                    execute_intent(intent, &state, &project, &tx);
                }
            }
        }
        state.tick += 1;
        terminal
            .draw(|frame| render::render(frame, &state))
            .map_err(|e| AppError::env(format!("terminal draw failed: {e}")))?;
        if state.quit {
            break;
        }
    }
    drop(guard);
    Ok(())
}

/// Maps a crossterm key to the state machine and returns its intent.
fn dispatch(state: &mut AppState, key: crossterm::event::KeyEvent) -> Option<Intent> {
    let key = match (key.code, key.modifiers) {
        (KeyCode::Up, _) => Key::Up,
        (KeyCode::Down, _) => Key::Down,
        (KeyCode::PageUp, _) => Key::PageUp,
        (KeyCode::PageDown, _) => Key::PageDown,
        (KeyCode::Enter, _) => Key::Enter,
        (KeyCode::Esc, _) => Key::Esc,
        (KeyCode::Backspace, _) => Key::Backspace,
        (KeyCode::Char('c'), m) if m.contains(KeyModifiers::CONTROL) => Key::CtrlC,
        (KeyCode::Char('u'), m) if m.contains(KeyModifiers::CONTROL) => Key::HalfUp,
        (KeyCode::Char('d'), m) if m.contains(KeyModifiers::CONTROL) => Key::HalfDown,
        (KeyCode::Char(c), _) => Key::Char(c),
        _ => return None,
    };
    let intent = state.handle_key(key);
    (intent != Intent::None).then_some(intent)
}

/// Performs the side effect an intent asked for.
fn execute_intent(
    intent: Intent,
    state: &AppState,
    project: &crate::state::Project,
    tx: &mpsc::Sender<UiEvent>,
) {
    match intent {
        Intent::None => {}
        Intent::Spawn(spec) => worker::spawn(spec, project.clone(), tx.clone()),
        Intent::OpenProblem => {
            if let Some(entry) = state.selected_entry() {
                let _ = crate::browser::open_url(&entry.url);
            }
        }
    }
}

/// Terminal mode guard: raw mode + alternate screen + hidden cursor,
/// restored on drop *and* on panic via a chained panic hook.
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<Self> {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal();
            previous(info);
        }));
        enable_raw_mode().map_err(|e| AppError::env(format!("raw mode failed: {e}")))?;
        execute!(io::stdout(), EnterAlternateScreen)
            .map_err(|e| AppError::env(format!("alt screen failed: {e}")))?;
        execute!(io::stdout(), crossterm::cursor::Hide)
            .map_err(|e| AppError::env(format!("cursor hide failed: {e}")))?;
        Ok(Self)
    }
}

fn restore_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_requires_tty_and_no_json() {
        assert!(can_launch(false, true, true));
        assert!(!can_launch(true, true, true)); // --json never launches
        assert!(!can_launch(false, false, true)); // piped stdin
        assert!(!can_launch(false, true, false)); // piped stdout
        assert!(!can_launch(false, false, false));
    }
}
