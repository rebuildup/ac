use crossterm::event::{KeyCode, KeyEvent};

use crate::tui::state::{AppState, Overlay};
use crate::tui::worker::Job;

fn next_request() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn open(state: &mut AppState) {
    if let Some(contest) = state.browser_contest() {
        let request = next_request();
        state.overlay = Overlay::RustUpdate {
            request,
            contest: contest.clone(),
            result: None,
            scroll: 0,
        };
        super::push(
            state,
            Job::RustUpdate {
                request,
                contest,
                plan: None,
            },
        );
    }
}

pub(super) fn handle(state: &mut AppState, key: KeyEvent) {
    let Overlay::RustUpdate {
        request,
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
                *request = next_request();
                let request = *request;
                super::push(
                    state,
                    Job::RustUpdate {
                        request,
                        contest,
                        plan: Some(plan),
                    },
                );
            }
        }
        _ => (),
    }
}
