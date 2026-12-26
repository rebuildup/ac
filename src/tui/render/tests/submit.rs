//! Submit confirmation and recovery render contracts.

use super::*;
use crate::activity::results::TestStatus;
use crate::commands::submit::plan_for_fixture;

#[test]
fn confirmation_shows_the_pinned_target_official_language_and_test_failure() {
    let mut state = fixture_state(&["a", "b"]);
    let plan = plan_for_fixture(
        state.problems[0].clone(),
        TestStatus::Failed("TLE".to_owned()),
    );
    state.overlay = Overlay::SubmitConfirm(std::sync::Arc::new(plan));
    state.selected = 1;
    let (text, _) = draw(&state, 100, 30);
    assert!(text.contains("abc351/abc351_a"), "{text}");
    assert!(text.contains("a.rs"), "{text}");
    assert!(text.contains("Rust (1.89.0) (ID 6900)"), "{text}");
    assert!(text.contains("latest test failed (TLE)"), "{text}");
}

#[test]
fn feedback_shows_the_explicit_official_page_action() {
    let mut state = fixture_state(&["a"]);
    let url = "https://atcoder.jp/contests/abc351/tasks/abc351_a";
    state.overlay = Overlay::SubmitFeedback {
        message: format!("not sent: official authentication required\n{url}"),
        browser_url: Some(url.to_owned()),
    };
    let (text, _) = draw(&state, 100, 30);
    assert!(text.contains("not sent"), "{text}");
    assert!(text.contains(url), "{text}");
    assert!(text.contains("open official page"), "{text}");
    assert!(!text.contains("#atc-"), "{text}");
}

#[test]
fn confirmation_dispatches_the_pinned_plan_after_selection_changes() {
    use crate::tui::state::temp_project;
    use crate::tui::worker::Job;
    use crossterm::event::{KeyCode, KeyEvent};

    let mut state = fixture_state(&["a", "b"]);
    let (_dir, project) = temp_project();
    let plan = plan_for_fixture(state.problems[0].clone(), TestStatus::Partial);
    let pinned = std::sync::Arc::new(plan);
    state.overlay = Overlay::SubmitConfirm(pinned.clone());
    state.selected = 1;
    crate::tui::input::handle_key(
        &mut state,
        &project,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &Rects::empty(),
    );
    assert!(matches!(
        state.pending_jobs.as_slice(),
        [Job::Submit(queued)] if std::sync::Arc::ptr_eq(queued, &pinned)
    ));
}
