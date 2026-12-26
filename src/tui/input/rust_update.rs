use crossterm::event::{KeyCode, KeyEvent};

use crate::tui::state::{AppState, Overlay};
use crate::tui::worker::Job;

pub(super) fn open(state: &mut AppState) {
    if let Some(contest) = state.browser_contest() {
        state.overlay = Overlay::RustUpdate {
            contest: contest.clone(),
            result: None,
            scroll: 0,
        };
        super::push(
            state,
            Job::RustUpdate {
                contest,
                plan: None,
            },
        );
    }
}

pub(super) fn handle(state: &mut AppState, key: KeyEvent) {
    let Overlay::RustUpdate {
        contest,
        result,
        scroll,
    } = &mut state.overlay
    else {
        return;
    };
    match key.code {
        KeyCode::Esc => state.overlay = Overlay::None,
        KeyCode::Up => *scroll = scroll.saturating_sub(1),
        KeyCode::Down => *scroll = scroll.saturating_add(1),
        KeyCode::Char('a') => {
            if let Some(Ok(report)) = result
                && let Some(plan) = report.plan.clone()
            {
                let contest = contest.clone();
                *result = None;
                super::push(
                    state,
                    Job::RustUpdate {
                        contest,
                        plan: Some(plan),
                    },
                );
            }
        }
        _ => (),
    }
}
