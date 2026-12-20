//! Profile-overlay key routing (`u` / account chip / palette).
//! Split from `input.rs` for the 500-line cap; helpers come from
//! the parent dispatcher module.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::tui::overlays::profile;
use crate::tui::overlays::profile_calc;
use crate::tui::state::{AppState, Overlay, ToastKind};
use crate::tui::worker::Job;

/// Profile overlay: `1`/`2`/`3`, `Tab`/`BackTab`, `[`/`]`, and
/// `←`/`→` switch tabs; ↑↓/j/k move the selection on the list tabs,
/// `r` reloads the active tab's cache, Enter/`o` opens the selected
/// submission (tab 1), and tab 2 edits the target-performance buffer
/// (digits, Backspace, ↑↓ ±50, `←`/`→` ±100 — arrows are perf
/// controls there, not tab switches).
pub(crate) fn handle(
    state: &mut AppState,
    key: KeyEvent,
    mut tab: usize,
    mut item: usize,
    mut input: String,
) {
    // Tab switches return early: the switching key must never fall
    // through into the calculator/list handlers (e.g. `3` would
    // otherwise be typed into the perf buffer).
    let mut switched = false;
    match key.code {
        KeyCode::Esc => {
            state.overlay = Overlay::None;
            return;
        }
        // Digit tab-jumps only off the calculator — there `1`/`2`/`3`
        // are perf digits.
        KeyCode::Char('1') if tab != profile::TAB_CALC => {
            tab = profile::TAB_OVERVIEW;
            item = 0;
            switched = true;
        }
        KeyCode::Char('2') if tab != profile::TAB_CALC => {
            tab = profile::TAB_SUBMISSIONS;
            item = 0;
            switched = true;
        }
        KeyCode::Char('3') if tab != profile::TAB_CALC => {
            tab = profile::TAB_CALC;
            item = 0;
            switched = true;
        }
        KeyCode::Tab | KeyCode::BackTab | KeyCode::Char('[' | ']') => {
            tab = step_tab(tab, matches!(key.code, KeyCode::Tab | KeyCode::Char(']')));
            item = 0;
            switched = true;
        }
        // `←`/`→` switch tabs on the list tabs; on the calculator
        // they are the ±100 perf adjust handled by `calc_key`.
        KeyCode::Right if tab != profile::TAB_CALC => {
            tab = step_tab(tab, true);
            item = 0;
            switched = true;
        }
        KeyCode::Left if tab != profile::TAB_CALC => {
            tab = step_tab(tab, false);
            item = 0;
            switched = true;
        }
        KeyCode::Up | KeyCode::Char('k') if tab != profile::TAB_CALC => {
            item = item.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') if tab != profile::TAB_CALC => {
            item = item.saturating_add(1);
        }
        _ => {}
    }
    if !switched {
        match tab {
            profile::TAB_CALC => calc_key(state, key, &mut input),
            _ => list_key(state, key, tab, &mut item),
        }
    }
    // Clamp the cursor to the active tab's row count.
    let len = profile::row_count(state, tab);
    item = item.min(len.saturating_sub(1));
    state.overlay = Overlay::Profile { tab, item, input };
}

/// Wraparound tab step shared by `Tab`/`[`/`]`/`←`/`→`.
fn step_tab(tab: usize, forward: bool) -> usize {
    if forward {
        (tab + 1) % profile::TAB_COUNT
    } else {
        (tab + profile::TAB_COUNT - 1) % profile::TAB_COUNT
    }
}

/// List-tab keys shared by overview/submissions: `r` reload, Enter
/// opens the selected submission.
fn list_key(state: &mut AppState, key: KeyEvent, tab: usize, item: &mut usize) {
    match key.code {
        KeyCode::Char('r') => reload(state, tab),
        KeyCode::Enter | KeyCode::Char('o') if tab == profile::TAB_SUBMISSIONS => {
            open_selected_submission(state, *item);
        }
        _ => {}
    }
}

/// Calculator-tab keys: digits edit `input`, Backspace pops, arrows
/// adjust by ±50/±100, `r` reloads history (the calculator seed).
fn calc_key(state: &mut AppState, key: KeyEvent, input: &mut String) {
    match key.code {
        KeyCode::Char('r') => reload(state, profile::TAB_CALC),
        KeyCode::Backspace => {
            input.pop();
        }
        KeyCode::Up => *input = profile_calc::adjust(input, 50),
        KeyCode::Down => *input = profile_calc::adjust(input, -50),
        KeyCode::Right => *input = profile_calc::adjust(input, 100),
        KeyCode::Left => *input = profile_calc::adjust(input, -100),
        KeyCode::Char(c)
            if input.len() < 7
                && (c.is_ascii_digit()
                    || (c == '-'
                        && input.is_empty()
                        && !key.modifiers.contains(KeyModifiers::CONTROL))) =>
        {
            input.push(c);
        }
        _ => {}
    }
}

/// `r`: force a fresh background reload of the active tab's cache.
fn reload(state: &mut AppState, tab: usize) {
    let Some(handle) = state.account.clone() else {
        state.push_toast(ToastKind::Warn, "sign in to refresh profile data");
        return;
    };
    let job = match tab {
        profile::TAB_SUBMISSIONS => Job::FetchSubmissions { handle },
        _ => Job::FetchHistory { handle },
    };
    state.push_toast(ToastKind::Info, format!("{}…", job.label()));
    state.pending_jobs.push(job);
}

/// Enter/`o` on the submissions tab: open the selected run on
/// `AtCoder`.
fn open_selected_submission(state: &mut AppState, item: usize) {
    let Some(sub) = state.submissions.get(item) else {
        return;
    };
    let url = AppState::submission_url(sub);
    if let Err(err) = crate::browser::open_url(&url) {
        state.push_toast(ToastKind::Warn, format!("open failed: {err}"));
    }
}
