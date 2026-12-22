//! Contests-overlay key routing (`c` / header chip / palette).
//! Split from `input.rs` for the 500-line cap; helpers come from the
//! parent dispatcher module.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::push;
use crate::tui::overlays::contests;
use crate::tui::state::{AppState, Overlay, ToastKind};
use crate::tui::worker::Job;

/// Contests overlay: ↑↓/j/k move, Tab/←→ switch section, Enter
/// selects, `w` toggles watch (remote), `J` joins (remote) or jumps
/// to the join input, `r` refetches the contests cache, and the join
/// section edits `input` as free text.
pub(crate) fn handle(
    state: &mut AppState,
    key: KeyEvent,
    mut section: usize,
    mut item: usize,
    mut input: String,
) {
    match key.code {
        KeyCode::Esc => {
            state.overlay = Overlay::None;
            return;
        }
        KeyCode::Up | KeyCode::Char('k') => {
            item = item.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            item = item.saturating_add(1);
        }
        KeyCode::Tab | KeyCode::Right => {
            section = (section + 1) % contests::SECTION_COUNT;
            item = 0;
        }
        KeyCode::BackTab | KeyCode::Left => {
            section = (section + contests::SECTION_COUNT - 1) % contests::SECTION_COUNT;
            item = 0;
        }
        KeyCode::Enter => {
            enter(state, section, item, &input);
            return;
        }
        _ => {}
    }
    // Join section is a text field: printable chars edit `input`.
    if section == contests::SECTION_JOIN {
        match key.code {
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                input.push(c);
            }
            _ => {}
        }
    } else {
        match key.code {
            KeyCode::Char('w') if section == contests::SECTION_REMOTE => {
                watch(state, item);
            }
            KeyCode::Char('J') => {
                if section == contests::SECTION_REMOTE {
                    join_remote(state, item);
                } else {
                    store(state, contests::SECTION_JOIN, 0, input);
                    return;
                }
            }
            KeyCode::Char('r') => {
                state
                    .cache_fetch_at
                    .insert("contests".to_owned(), crate::activity::now_ms());
                state.push_toast(ToastKind::Info, "refreshing contests…");
                state.pending_jobs.push(Job::FetchContests);
            }
            _ => {}
        }
    }
    // Clamp the cursor to the active section's row count.
    let len = contests::section_len(state, section);
    item = item.min(len.saturating_sub(1));
    store(state, section, item, input);
}

/// Stores the (possibly mutated) overlay context back into state.
fn store(state: &mut AppState, section: usize, item: usize, input: String) {
    state.overlay = Overlay::Contests {
        section,
        item,
        input,
    };
}

/// Enter inside the contests overlay: workspace/remote rows switch
/// `active_contest` and close; the join row submits `input`.
fn enter(state: &mut AppState, section: usize, item: usize, input: &str) {
    match section {
        contests::SECTION_WORKSPACE => {
            let joined = state.joined_contests();
            let contest = if item == 0 {
                None
            } else {
                joined.get(item - 1).cloned()
            };
            state.set_active_contest(contest);
            state.overlay = Overlay::None;
        }
        contests::SECTION_REMOTE => {
            let now = crate::activity::now_ms();
            let Some(contest) = state.remote_contests(now).get(item).copied() else {
                state.overlay = Overlay::None;
                return;
            };
            let id = contest.id.clone();
            if state.contest_joined(&id) {
                // Already joined: switching is safe.
                state.set_active_contest(Some(id));
            } else {
                match contest.status(now) {
                    // Upcoming: arm the watch-join countdown rather
                    // than switching to an empty workspace.
                    crate::cache::ContestStatus::Upcoming => {
                        let armed = state.toggle_watch(&id, contest.start_ms);
                        if armed {
                            state.push_toast(
                                ToastKind::Info,
                                format!("watching {id} — joins at start"),
                            );
                        }
                    }
                    // Live (or ended, should it appear): join directly.
                    _ => push(state, Job::Join { target: id }),
                }
            }
            state.overlay = Overlay::None;
        }
        _ => {
            let target = input.trim().to_owned();
            state.overlay = Overlay::None;
            if !target.is_empty() {
                push(state, Job::Join { target });
            }
        }
    }
}

/// `w` in the remote section: arm/disarm the watch-join countdown.
fn watch(state: &mut AppState, item: usize) {
    let now = crate::activity::now_ms();
    let Some((id, start_ms)) = state
        .remote_contests(now)
        .get(item)
        .map(|c| (c.id.clone(), c.start_ms))
    else {
        return;
    };
    let armed = state.toggle_watch(&id, start_ms);
    if armed {
        state.push_toast(ToastKind::Info, format!("watching {id} — joins at start"));
    } else {
        state.push_toast(ToastKind::Info, format!("watch cancelled: {id}"));
    }
}

/// `J` in the remote section: join the selected contest directly.
fn join_remote(state: &mut AppState, item: usize) {
    let now = crate::activity::now_ms();
    let Some(target) = state.remote_contests(now).get(item).map(|c| c.id.clone()) else {
        return;
    };
    state.overlay = Overlay::None;
    push(state, Job::Join { target });
}
