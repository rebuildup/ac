//! Pure input dispatcher: crossterm key/mouse events → `AppState`
//! mutations and `pending_jobs` pushes. No terminal or thread
//! access here, so every binding is unit-testable.
//!
//! Routing order: an open [`Overlay`] consumes the event first
//! (palette typing, modal confirms, settings cycling); otherwise the
//! dashboard bindings apply. `Esc` closes any overlay; `q`/`Ctrl+C`
//! quit only from the dashboard.

mod contests;
mod mouse;
mod profile;
mod rust_update;

use std::sync::atomic::{AtomicU64, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::config;
use crate::state::WorkspaceRoot;
use crate::tui::layout::{self, Rects};
use crate::tui::overlays::{palette, settings};
use crate::tui::state::{AppState, Overlay, ToastKind};
use crate::tui::worker::Job;
use crate::workspace::ProblemRef;

pub(crate) use mouse::handle_mouse;

/// Handles one key event. Only `Press`/`Repeat` reach here.
pub(crate) fn handle_key(
    state: &mut AppState,
    project: &WorkspaceRoot,
    key: KeyEvent,
    rects: &Rects,
) {
    if key.kind == KeyEventKind::Release {
        return;
    }
    if !matches!(state.overlay, Overlay::None) {
        handle_overlay_key(state, project, key);
        return;
    }
    handle_dashboard_key(state, project, key, rects);
}

/// Dashboard bindings (no overlay open).
fn handle_dashboard_key(
    state: &mut AppState,
    _project: &WorkspaceRoot,
    key: KeyEvent,
    rects: &Rects,
) {
    match (key.code, key.modifiers) {
        (KeyCode::Char('c'), m) if m.contains(KeyModifiers::CONTROL) => state.quit = true,
        (KeyCode::Char('p'), m) if m.contains(KeyModifiers::CONTROL) => open_palette(state),
        (KeyCode::Char(':'), _) => open_palette(state),
        (KeyCode::Char('q'), _) => state.quit = true,
        (KeyCode::Up | KeyCode::Char('k'), _) => {
            state.move_by(-1);
            state.ensure_rail_visible(layout::rail_visible_rows(rects));
        }
        (KeyCode::Down | KeyCode::Char('j'), _) => {
            state.move_by(1);
            state.ensure_rail_visible(layout::rail_visible_rows(rects));
        }
        (KeyCode::PageUp, _) => {
            state.move_by(-10);
            state.ensure_rail_visible(layout::rail_visible_rows(rects));
        }
        (KeyCode::PageDown, _) => {
            state.move_by(10);
            state.ensure_rail_visible(layout::rail_visible_rows(rects));
        }
        (KeyCode::Home, _) => {
            state.move_by(-isize::try_from(state.visible_len()).unwrap_or(isize::MAX));
        }
        (KeyCode::End, _) => {
            state.move_by(isize::try_from(state.visible_len()).unwrap_or(isize::MAX));
        }
        (KeyCode::Char('u'), m) if m.contains(KeyModifiers::CONTROL) => state.scroll_by(-10),
        (KeyCode::Char('d'), m) if m.contains(KeyModifiers::CONTROL) => state.scroll_by(10),
        (KeyCode::Char('a'), _) => state.toggle_follow(),
        (KeyCode::Enter | KeyCode::Char(' '), _) => state.toggle_all_cases(),
        (KeyCode::Char('t'), _) => spawn_selected(state, JobKind::Test),
        (KeyCode::Char('s'), _) => open_submit(state),
        (KeyCode::Char('r'), _) => spawn_selected(state, JobKind::Get),
        (KeyCode::Char('o'), _) => open_selected(state),
        (KeyCode::Char('O'), _) => open_standings(state),
        (KeyCode::Char('u'), _) => open_profile(state),
        (KeyCode::Char('J'), _) => {
            state.overlay = Overlay::Join {
                input: String::new(),
            }
        }
        (KeyCode::Char('c'), _) => open_contests(state),
        (KeyCode::Char('l'), _) => push(state, Job::Login),
        (KeyCode::Char('L'), _) => push(state, Job::Logout),
        (KeyCode::Char('d'), _) => open_doctor(state),
        (KeyCode::Char(','), _) => {
            state.overlay = Overlay::Settings {
                section: 0,
                item: 0,
            };
        }
        (KeyCode::Char('?'), _) => state.overlay = Overlay::Help,
        _ => {}
    }
}

/// Job kinds spawned for the selected problem.
enum JobKind {
    /// `test`.
    Test,
    /// `test --prepare`.
    Prepare,
    /// `get`.
    Get,
}

/// Pushes a problem-scoped job for the selected problem, or warns.
/// The selector is the compound `contest/task` identity — explicit
/// official ids, never a bare label that could collide across
/// contests, and resolvable from the collection scope the worker
/// uses.
fn spawn_selected(state: &mut AppState, kind: JobKind) {
    let Some(selector) = state.selected_entry().map(ProblemRef::key) else {
        state.push_toast(ToastKind::Warn, "no problem selected");
        return;
    };
    let job = match kind {
        JobKind::Test => Job::Test {
            problem: Some(selector),
        },
        JobKind::Prepare => Job::Prepare {
            problem: Some(selector),
            dependencies_only: false,
            quiet: false,
        },
        JobKind::Get => Job::Get {
            problem: Some(selector),
        },
    };
    push(state, job);
}

/// Opens the selected problem's page in the browser.
fn open_selected(state: &mut AppState) {
    let Some(entry) = state.selected_entry() else {
        state.push_toast(ToastKind::Warn, "no problem selected");
        return;
    };
    let url = if entry.url().is_empty() {
        format!(
            "https://atcoder.jp/contests/{}/tasks/{}",
            entry.contest(),
            entry.task()
        )
    } else {
        entry.url().to_owned()
    };
    open_url_or_warn(state, &url);
}

/// Opens `url` in the browser, toasting on failure.
fn open_url_or_warn(state: &mut AppState, url: &str) {
    if let Err(err) = crate::browser::open_url(url) {
        state.push_toast(ToastKind::Warn, format!("open failed: {err}"));
    }
}

/// `O` / palette: standings of the active (or selected) contest.
fn open_standings(state: &mut AppState) {
    let Some(contest) = state.browser_contest() else {
        state.push_toast(ToastKind::Warn, "no contest selected");
        return;
    };
    open_url_or_warn(state, &AppState::standings_url(&contest));
}

/// Palette: editorial of the selected problem.
fn open_editorial(state: &mut AppState) {
    let Some(entry) = state.selected_entry() else {
        state.push_toast(ToastKind::Warn, "no problem selected");
        return;
    };
    open_url_or_warn(
        state,
        &AppState::editorial_url(entry.contest(), entry.task()),
    );
}

/// Palette: the account's submissions page for the active contest.
fn open_my_submissions(state: &mut AppState) {
    let Some(contest) = state.browser_contest() else {
        state.push_toast(ToastKind::Warn, "no contest selected");
        return;
    };
    open_url_or_warn(state, &AppState::my_submissions_url(&contest));
}

/// `u` / account chip / palette: Profile overlay.
fn open_profile(state: &mut AppState) {
    state.overlay = Overlay::Profile {
        tab: crate::tui::overlays::profile::TAB_OVERVIEW,
        item: 0,
        input: String::new(),
    };
}

fn open_palette(state: &mut AppState) {
    state.overlay = Overlay::Palette {
        query: String::new(),
        index: 0,
    };
}

/// Opens the contests switcher on the workspace section.
pub(crate) fn open_contests(state: &mut AppState) {
    state.overlay = Overlay::Contests {
        section: crate::tui::overlays::contests::SECTION_WORKSPACE,
        item: 0,
        input: String::new(),
    };
}

fn open_doctor(state: &mut AppState) {
    state.doctor_checks = None;
    state.overlay = Overlay::Doctor;
    push(state, Job::Doctor);
}

/// Queues `job` and confirms with an info toast.
fn push(state: &mut AppState, job: Job) {
    state.push_toast(ToastKind::Info, format!("{}…", job.label()));
    state.pending_jobs.push(job);
}

/// Overlay-scoped key routing. The overlay is cloned out first so
/// field mutations never conflict with `state` borrows.
fn handle_overlay_key(state: &mut AppState, project: &WorkspaceRoot, key: KeyEvent) {
    match state.overlay.clone() {
        Overlay::Palette { query, index } => palette_key(state, key, query, index),
        Overlay::Settings { section, item } => settings_key(state, project, key, section, item),
        Overlay::Join { input } => join_key(state, key, input),
        Overlay::Contests {
            section,
            item,
            input,
        } => contests::handle(state, key, section, item, input),
        Overlay::Profile { tab, item, input } => profile::handle(state, key, tab, item, input),
        Overlay::SubmitPreparing { .. } => {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('n')) {
                state.overlay = Overlay::None;
            }
        }
        Overlay::SubmitConfirm(plan) => match key.code {
            KeyCode::Esc | KeyCode::Char('n') => state.overlay = Overlay::None,
            KeyCode::Enter | KeyCode::Char('y') => {
                state.overlay = Overlay::None;
                push(state, Job::Submit(plan));
            }
            _ => {}
        },
        Overlay::SubmitFeedback { browser_url, .. } => match key.code {
            KeyCode::Esc => state.overlay = Overlay::None,
            KeyCode::Char('o') => {
                if let Some(url) = browser_url {
                    if let Err(err) = crate::browser::open_url(&url) {
                        state.push_toast(ToastKind::Error, err.to_string());
                    }
                }
            }
            _ => {}
        },
        Overlay::Doctor | Overlay::Help => {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
                state.overlay = Overlay::None;
            }
        }
        Overlay::RustUpdate { .. } => rust_update::handle(state, key),
        Overlay::None => {}
    }
}

/// Palette: type to filter, ↑↓ move, Enter run, Esc close.
fn palette_key(state: &mut AppState, key: KeyEvent, mut query: String, mut index: usize) {
    match key.code {
        KeyCode::Esc => state.overlay = Overlay::None,
        KeyCode::Enter => {
            // `filtered` reads the *stored* overlay — identical to the
            // cloned `query` since Enter mutates nothing.
            let items = palette::items(state);
            let visible = palette::filtered(state);
            let action = visible
                .get(index)
                .and_then(|item_idx| items.get(*item_idx))
                .map(|item| item.action.clone());
            state.overlay = Overlay::None;
            if let Some(action) = action {
                run_palette_action(state, action);
            }
        }
        KeyCode::Up => {
            index = index.saturating_sub(1);
            state.overlay = Overlay::Palette { query, index };
        }
        KeyCode::Down => {
            // Clamp against the visible list while the stored query
            // still matches the cloned one.
            let len = palette::filtered(state).len();
            index = (index + 1).min(len.saturating_sub(1));
            state.overlay = Overlay::Palette { query, index };
        }
        KeyCode::Backspace => {
            query.pop();
            state.overlay = Overlay::Palette { query, index: 0 };
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            query.push(c);
            state.overlay = Overlay::Palette { query, index: 0 };
        }
        _ => {
            state.overlay = Overlay::Palette { query, index };
        }
    }
}

/// Executes a palette action after the overlay closed.
fn run_palette_action(state: &mut AppState, action: palette::Action) {
    match action {
        palette::Action::Goto(i) => state.select(i),
        palette::Action::Test => spawn_selected(state, JobKind::Test),
        palette::Action::Prepare => spawn_selected(state, JobKind::Prepare),
        palette::Action::PrepareDependencies => push(
            state,
            Job::Prepare {
                problem: state.selected_entry().map(ProblemRef::key),
                dependencies_only: true,
                quiet: false,
            },
        ),
        palette::Action::ToggleSaveBuilds => {
            state.save_jobs.toggle();
            let message = if state.save_jobs.allowed() {
                "automatic builds and tests allowed in this workspace for this session"
            } else {
                "automatic builds and tests disabled"
            };
            state.push_toast(ToastKind::Info, message.to_owned());
        }
        palette::Action::Submit => open_submit(state),
        palette::Action::Get => spawn_selected(state, JobKind::Get),
        palette::Action::Open => open_selected(state),
        palette::Action::Join => {
            state.overlay = Overlay::Join {
                input: String::new(),
            }
        }
        palette::Action::Contests => open_contests(state),
        palette::Action::Profile => open_profile(state),
        palette::Action::OpenStandings => open_standings(state),
        palette::Action::OpenEditorial => open_editorial(state),
        palette::Action::OpenMySubmissions => open_my_submissions(state),
        palette::Action::Login => push(state, Job::Login),
        palette::Action::Logout => push(state, Job::Logout),
        palette::Action::Doctor => open_doctor(state),
        palette::Action::SyncRust => push(state, Job::SyncRust),
        palette::Action::InspectRust => rust_update::open(state),
        palette::Action::Settings => {
            state.overlay = Overlay::Settings {
                section: 0,
                item: 0,
            }
        }
        palette::Action::Help => state.overlay = Overlay::Help,
        palette::Action::ToggleFollow => state.toggle_follow(),
    }
}

/// Settings: ↑↓ move, Enter/Space/←→ cycle, `,`/`]`/`[`/Tab switch
/// section, `l`/`L`/`d` quick actions, Esc close.
fn settings_key(
    state: &mut AppState,
    project: &WorkspaceRoot,
    key: KeyEvent,
    mut section: usize,
    mut item: usize,
) {
    match key.code {
        KeyCode::Esc => {
            state.overlay = Overlay::None;
            return;
        }
        KeyCode::Up => item = item.saturating_sub(1),
        KeyCode::Down => {
            item = (item + 1).min(settings::item_count(section).saturating_sub(1));
        }
        KeyCode::Char(',' | ']') | KeyCode::Tab => {
            section = (section + 1) % settings::section_count();
        }
        KeyCode::Char('[') => {
            section = (section + settings::section_count() - 1) % settings::section_count();
        }
        KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Right => {
            if settings::cycle(state, section, item, 1) {
                persist_config(state, project);
            }
        }
        KeyCode::Left => {
            if settings::cycle(state, section, item, -1) {
                persist_config(state, project);
            }
        }
        KeyCode::Char('l') => {
            state.overlay = Overlay::None;
            push(state, Job::Login);
            return;
        }
        KeyCode::Char('L') => {
            state.overlay = Overlay::None;
            push(state, Job::Logout);
            return;
        }
        KeyCode::Char('d') => {
            state.overlay = Overlay::None;
            open_doctor(state);
            return;
        }
        _ => {}
    }
    item = item.min(settings::item_count(section).saturating_sub(1));
    state.overlay = Overlay::Settings { section, item };
}

/// Persists `state.config`; surfaces failures as a toast.
fn persist_config(state: &mut AppState, project: &WorkspaceRoot) {
    if let Err(err) = config::save_config(project, &state.config) {
        state.push_toast(ToastKind::Warn, format!("config save failed: {err}"));
    }
}

/// Join modal: free-text contest/problem id.
fn join_key(state: &mut AppState, key: KeyEvent, mut input: String) {
    match key.code {
        KeyCode::Esc => state.overlay = Overlay::None,
        KeyCode::Enter => {
            let target = input.trim().to_owned();
            state.overlay = Overlay::None;
            if !target.is_empty() {
                push(state, Job::Join { target });
            }
        }
        KeyCode::Backspace => {
            input.pop();
            state.overlay = Overlay::Join { input };
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            input.push(c);
            state.overlay = Overlay::Join { input };
        }
        _ => state.overlay = Overlay::Join { input },
    }
}

/// Pin the selection before asking the worker to fetch the official form.
fn open_submit(state: &mut AppState) {
    static NEXT_REQUEST: AtomicU64 = AtomicU64::new(0);
    let Some(problem) = state.selected_entry().cloned() else {
        return;
    };
    let request = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
    state.overlay = Overlay::SubmitPreparing {
        request,
        target: problem.key(),
    };
    state.pending_jobs.push(Job::PrepareSubmit {
        problem: Box::new(problem),
        language: state.config.language.clone(),
        request,
    });
}

#[cfg(test)]
mod tests;
