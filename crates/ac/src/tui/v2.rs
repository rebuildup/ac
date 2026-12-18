//! TUI v2 event loop: terminal setup, event pump, effect execution and
//! redraw gating. All decisions live in [`crate::tui::interaction`];
//! this module only moves bytes and effects between the terminal, the
//! reducer and the daemon client.
//!
//! This is the only TUI path since T06; the legacy screen/draw code and
//! its `AC_TUI_V2` migration gate were removed.

use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event as CtEvent, KeyEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::client::{CommandError, RunResult};
use crate::tui::interaction::{self, BootTarget, Effect, Event, Link, Runtime, State};
use crate::tui::ui::shell;
use crate::tui::ui::theme::Theme;

type UiTerminal = Terminal<CrosstermBackend<io::Stdout>>;

/// Poll cadence when idle; keeps key-to-frame latency within one 60 Hz frame.
const TICK: Duration = Duration::from_millis(16);
/// Faster cadence while daemon calls are in flight.
const RESULT_TICK: Duration = Duration::from_millis(16);

/// `ac tui` entry point: takes over the terminal immediately, then
/// connects to (spawning if needed) the daemon in the background.
///
/// # Errors
///
/// Returns connect/terminal failures as [`CommandError`]; per-screen
/// problems surface as in-TUI notices.
pub fn run() -> RunResult {
    run_with_boot(None)
}

/// `ac` entry point with a cwd/file-resolved boot target
/// (problem-first §2): bare `ac` opens the problem/contest the
/// directory belongs to instead of Home. `None` keeps the Home start.
///
/// # Errors
///
/// Returns connect/terminal failures as [`CommandError`]; per-screen
/// problems surface as in-TUI notices.
pub fn run_with_boot(boot: Option<BootTarget>) -> RunResult {
    let timing = std::env::var_os("AC_TUI_TIMING").is_some();
    let started = Instant::now();
    if !io::stdout().is_terminal() {
        return Err(CommandError::failure(
            "ac tui requires an interactive terminal",
        ));
    }
    enable_raw_mode()
        .map_err(|err| CommandError::failure(format!("cannot enable raw mode: {err}")))?;
    let _restore = RestoreTerminal;
    execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste)
        .map_err(|err| CommandError::failure(format!("cannot enter alternate screen: {err}")))?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)
        .map_err(|err| CommandError::failure(format!("cannot init terminal: {err}")))?;
    trace_timing(timing, started, "terminal_ready");
    event_loop(&mut terminal, timing, started, boot)
}

/// Messages from the browser sign-in worker: staged progress events
/// plus the final result.
enum LoginMessage {
    Progress(crate::browser::auth::BridgeEvent),
    Done(Result<serde_json::Value, String>),
}

type LoginRx = std::sync::mpsc::Receiver<LoginMessage>;

struct RestoreTerminal;

impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableBracketedPaste, LeaveAlternateScreen);
        let _ = disable_raw_mode();
    }
}

fn event_loop(
    terminal: &mut UiTerminal,
    timing: bool,
    started: Instant,
    boot: Option<BootTarget>,
) -> RunResult {
    let area = terminal.size().unwrap_or_default();
    let mut state = State::new(crate::tui::ui::layout::Size::new(area.width, area.height));
    state.theme = load_theme();
    let mut runtime = Runtime::connecting();
    let mut dirty = true;
    let mut pending_editor: Option<PathBuf> = None;
    let mut login_rx: Option<LoginRx> = None;
    // Capture evidence: when AC_TUI_JOURNAL is set, every drawn frame is
    // journaled so run.sh can verify this exact session reached the
    // expected states (issue #457 — same-run state proof).
    let mut journal = crate::tui::journal::Journal::from_env();
    // Bare `ac` opens the cwd-resolved problem/contest directly
    // (problem-first §2); the boot navigation runs before the link
    // transition so its fetches are the ones that land. `None` keeps
    // the Home bootstrap driven by the Reconnecting event below.
    let mut boot_fx = Vec::new();
    if let Some(boot) = boot {
        interaction::open_boot_target(&mut state, boot, &mut boot_fx);
    }
    // Keep the resolved surface (or Home) visible while daemon
    // spawn/connect happens.
    let boot = interaction::reduce(&mut state, Event::Link(Link::Reconnecting));
    boot_fx.extend(boot);
    execute_effects(
        &mut state,
        &mut runtime,
        terminal,
        &mut pending_editor,
        &mut login_rx,
        boot_fx,
    );
    trace_timing(timing, started, "connect_dispatched");

    while !state.quit {
        // 0. Collect finished local worker results (browser sign-in).
        let (login_finished, login_effects) = collect_login_results(&mut state, &mut login_rx);
        if login_finished {
            dirty = true;
        }
        if !login_effects.is_empty() {
            execute_effects(
                &mut state,
                &mut runtime,
                terminal,
                &mut pending_editor,
                &mut login_rx,
                login_effects,
            );
        }
        // 1. Drain daemon results into the reducer; chained effects
        //    (follow-up fetches, status polls, notices) execute through
        //    the same daemon/local split as key-driven effects.
        let mut fx = Vec::new();
        dirty |= runtime.drain(&mut state, &mut fx);
        execute_effects(
            &mut state,
            &mut runtime,
            terminal,
            &mut pending_editor,
            &mut login_rx,
            fx,
        );
        // 3. Draw when dirty.
        if dirty {
            let drawing = Instant::now();
            draw_frame(terminal, &state, journal.as_mut())?;
            trace_duration(timing, started, "draw", drawing);
            dirty = false;
        }
        // 4. Wait for input or timeout.
        let poll = if runtime.has_pending_response() {
            RESULT_TICK
        } else {
            TICK
        };
        if !event::poll(poll)
            .map_err(|err| CommandError::failure(format!("terminal poll failed: {err}")))?
        {
            // Idle tick: drives progress polling and message expiry. It
            // never redraws unless the reducer produced work, so an
            // untouched screen stays at zero redraws.
            let effects = interaction::reduce(&mut state, Event::Tick);
            if !effects.is_empty() {
                dirty = true;
                execute_effects(
                    &mut state,
                    &mut runtime,
                    terminal,
                    &mut pending_editor,
                    &mut login_rx,
                    effects,
                );
            }
            continue;
        }
        let read_started = Instant::now();
        let ct = event::read()
            .map_err(|err| CommandError::failure(format!("terminal read failed: {err}")))?;
        trace_duration(timing, started, "event_read", read_started);
        let event = match ct {
            CtEvent::Key(key) if key.kind == KeyEventKind::Press => Event::Key(key),
            CtEvent::Paste(text) => Event::Paste(text),
            CtEvent::Resize(width, height) => Event::Resize { width, height },
            _ => continue,
        };
        let reduce_started = Instant::now();
        let effects = interaction::reduce(&mut state, event);
        trace_duration(timing, started, "reduce", reduce_started);
        dirty = true;
        execute_effects(
            &mut state,
            &mut runtime,
            terminal,
            &mut pending_editor,
            &mut login_rx,
            effects,
        );
    }
    Ok(())
}

/// Renders one frame and, when capture journaling is enabled, records
/// the post-draw buffer so run.sh can verify this exact session.
fn draw_frame(
    terminal: &mut UiTerminal,
    state: &State,
    journal: Option<&mut crate::tui::journal::Journal>,
) -> RunResult {
    let mut journal = journal;
    terminal
        .draw(|frame| {
            shell::draw(frame.buffer_mut(), state);
            if let Some(journal) = journal.as_mut() {
                journal.pending = Some(frame.buffer_mut().clone());
            }
        })
        .map_err(|err| CommandError::failure(format!("terminal draw failed: {err}")))?;
    if let Some(journal) = journal {
        if let Some(buffer) = journal.pending.take() {
            if buffer.area.width > 0 {
                journal.write_frame(state, &buffer);
            }
        }
    }
    Ok(())
}

/// Drains finished browser sign-in results into the reducer; returns
/// whether anything completed plus the chained effects.
fn collect_login_results(state: &mut State, login_rx: &mut Option<LoginRx>) -> (bool, Vec<Effect>) {
    let Some(rx) = login_rx else {
        return (false, Vec::new());
    };
    let mut fx = Vec::new();
    let mut done = false;
    while let Ok(message) = rx.try_recv() {
        match message {
            LoginMessage::Progress(event) => {
                fx.extend(interaction::reduce(
                    state,
                    Event::LoginSessionProgress(event),
                ));
            }
            LoginMessage::Done(result) => {
                done = true;
                fx.extend(interaction::reduce(state, Event::LoginSessionDone(result)));
            }
        }
    }
    if done {
        *login_rx = None;
    }
    (done || !fx.is_empty(), fx)
}

fn trace_timing(enabled: bool, started: Instant, stage: &str) {
    if enabled {
        eprintln!(
            "[ac-tui-timing] {stage} +{}ms",
            started.elapsed().as_millis()
        );
    }
}

fn trace_duration(enabled: bool, started: Instant, stage: &str, operation: Instant) {
    if enabled {
        eprintln!(
            "[ac-tui-timing] {stage} +{}ms ({}ms)",
            started.elapsed().as_millis(),
            operation.elapsed().as_millis()
        );
    }
}

/// Routes reducer effects: daemon calls go to the runtime, local
/// effects to their adapters.
fn execute_effects(
    state: &mut State,
    runtime: &mut Runtime,
    terminal: &mut UiTerminal,
    pending_editor: &mut Option<PathBuf>,
    login_rx: &mut Option<LoginRx>,
    effects: Vec<Effect>,
) {
    let rest = runtime.dispatch_daemon(effects);
    for effect in rest {
        handle_local(state, effect, terminal, pending_editor, login_rx);
    }
}

fn handle_local(
    state: &mut State,
    effect: Effect,
    terminal: &mut UiTerminal,
    pending_editor: &mut Option<PathBuf>,
    login_rx: &mut Option<LoginRx>,
) {
    match effect {
        Effect::Editor { path } => {
            *pending_editor = Some(path);
            run_pending_editor(state, terminal, pending_editor);
        }
        Effect::Clipboard { text } => match crate::clipboard::copy(&text) {
            Ok(()) => state.notice = Some("copied to clipboard".to_owned()),
            Err(err) => state.notice = Some(format!("clipboard failed: {err}")),
        },
        Effect::Browser { url } => {
            match crate::browser::auth::open_url(&url).map_err(|err| err.to_string()) {
                Ok(()) => state.notice = Some(format!("opened {url}")),
                Err(err) => state.notice = Some(format!("browser failed: {err}")),
            }
        }
        Effect::LoginSession => {
            // Prepare the project-local extension export and browser
            // guide on the UI thread (fast, one-time); the bridge wait
            // itself runs on a worker. One wait at a time: the reducer
            // guards re-entry, and a stale receiver is replaced.
            let setup = match crate::browser::auth::prepare_login() {
                Ok(setup) => setup,
                Err(err) => {
                    state.auth_login_running = false;
                    state.notice = Some(format!("browser sign-in setup failed: {err}"));
                    return;
                }
            };
            state.auth_setup = Some(setup.clone());
            let (tx, rx) = std::sync::mpsc::channel();
            *login_rx = Some(rx);
            thread::spawn(move || {
                let mut on_event = |event: crate::browser::auth::BridgeEvent| {
                    let _ = tx.send(LoginMessage::Progress(event));
                };
                let result = crate::browser::auth::login_session(
                    &setup,
                    None,
                    crate::auth::import_cookie_candidate,
                    false,
                    &mut on_event,
                )
                .map(|report| serde_json::to_value(report).unwrap_or(serde_json::Value::Null))
                .map_err(|err| err.to_string());
                let _ = tx.send(LoginMessage::Done(result));
            });
        }
        Effect::Notice { text } => state.notice = Some(text),
        Effect::SaveTheme { theme } => {
            if let Err(err) = save_theme(theme) {
                state.notice = Some(format!("theme save failed: {err}"));
            }
        }
        Effect::Quit => state.quit = true,
        Effect::Call { .. } | Effect::CallReport { .. } => {}
    }
}

/// Suspends the TUI, runs `$EDITOR`, drains stale input and restores —
/// same contract as the legacy `run_pending_editor` (#239).
fn run_pending_editor(
    state: &mut State,
    terminal: &mut UiTerminal,
    pending_editor: &mut Option<PathBuf>,
) {
    let Some(file) = pending_editor.take() else {
        return;
    };
    let _ = disable_raw_mode();
    let _ = execute!(
        terminal.backend_mut(),
        DisableBracketedPaste,
        LeaveAlternateScreen
    );
    let outcome = crate::cli::open_in_editor(&file);
    let _ = enable_raw_mode();
    let _ = execute!(
        terminal.backend_mut(),
        EnterAlternateScreen,
        EnableBracketedPaste
    );
    let _ = terminal.clear();
    while event::poll(Duration::ZERO).unwrap_or(false) {
        let _ = event::read();
    }
    state.notice = Some(match outcome {
        Ok(editor) => format!("edited {} in {editor}", file.display()),
        Err(err) => format!("editor failed: {err}"),
    });
}

/// Client-local theme persistence: `<project>/.ac/tui-theme`.
/// Presentation state only — never touches the daemon.
fn theme_path() -> Option<PathBuf> {
    ac_services::paths::ProjectPaths::resolve_current()
        .ok()
        .map(|project| project.data.dir.join("tui-theme"))
}

fn load_theme() -> Theme {
    theme_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|text| match text.trim() {
            "light" => Theme::Light,
            "terminal" => Theme::Terminal,
            _ => Theme::Dark,
        })
        .unwrap_or_default()
}

fn save_theme(theme: Theme) -> std::io::Result<()> {
    let Some(path) = theme_path() else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, theme.label())
}
