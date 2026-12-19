//! Resident live-sync info panel launched by bare `ac` on a TTY.
//!
//! Replaces the old command-launcher TUI: the panel never accepts
//! management commands — editing happens in `nvim`, operations in
//! CLI panes, and this view follows `.ac/activity.json`,
//! `.ac/results/<slug>.json`, `.ac/state.json`,
//! `.ac/credentials/session.json`, and `src/bin/*.rs` mtimes. `t`/`s`
//! spawn the same tracked cores as auxiliary jobs whose progress
//! flows back through the same files.

mod keys;
mod render;
mod state;
mod worker;

use std::io::{self, IsTerminal};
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
use crate::tui::keys::{Action, Key};
use crate::tui::state::AppState;

/// Poll interval: file sync + input latency stay under ~150 ms.
const TICK: Duration = Duration::from_millis(150);

/// Whether bare `ac` may launch the panel: never under `--json`, and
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
    let project = require_project()?;
    let guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))
        .map_err(|e| AppError::env(format!("terminal init failed: {e}")))?;
    terminal
        .clear()
        .map_err(|e| AppError::env(format!("terminal clear failed: {e}")))?;

    let mut state = AppState::new(&project)?;
    state.sync(&project)?;

    loop {
        state.sync(&project)?;
        if let Some(slug) = state.selected_entry().map(|e| e.slug.clone()) {
            state.ensure_statement(&project, &slug);
        }

        if crossterm::event::poll(TICK)
            .map_err(|e| AppError::env(format!("terminal poll failed: {e}")))?
        {
            if let Event::Key(key) = crossterm::event::read()
                .map_err(|e| AppError::env(format!("terminal read failed: {e}")))?
            {
                if key.kind == KeyEventKind::Press {
                    execute_action(state.handle_key(normalize(key)), &state, &project);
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

/// Maps a crossterm key to the panel's normalized key set.
fn normalize(key: crossterm::event::KeyEvent) -> Key {
    match (key.code, key.modifiers) {
        (KeyCode::Up, _) => Key::Up,
        (KeyCode::Down, _) => Key::Down,
        (KeyCode::PageUp, _) => Key::PageUp,
        (KeyCode::PageDown, _) => Key::PageDown,
        (KeyCode::Char('c'), m) if m.contains(KeyModifiers::CONTROL) => Key::CtrlC,
        (KeyCode::Char('u'), m) if m.contains(KeyModifiers::CONTROL) => Key::HalfUp,
        (KeyCode::Char('d'), m) if m.contains(KeyModifiers::CONTROL) => Key::HalfDown,
        (KeyCode::Char(c), _) => Key::Char(c),
        _ => Key::Char('\0'),
    }
}

/// Performs the side effect an action asked for.
fn execute_action(action: Action, state: &AppState, project: &crate::state::Project) {
    let Some(slug) = state.selected_entry().map(|e| e.slug.clone()) else {
        return;
    };
    match action {
        Action::None => {}
        Action::RunTest => worker::spawn_test(project.clone(), slug),
        Action::RunSubmit => worker::spawn_submit(project.clone(), slug),
        Action::OpenProblem => {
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
