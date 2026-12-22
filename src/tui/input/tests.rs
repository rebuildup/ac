//! Input-dispatcher tests (split from `state/tests.rs` for the
//! 500-line limit): overlay keys routed through `handle_key`.

use super::*;
use crate::activity::now_ms;
use crate::tui::state::{fixture_state, temp_project};

/// Enter on an unjoined *upcoming* remote contest arms the
/// watch-join countdown instead of switching to an empty workspace.
#[test]
fn contests_enter_upcoming_arms_watch() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a"]);
    let now = now_ms();
    s.contests = vec![crate::cache::ContestInfo {
        id: "abc999".to_owned(),
        title: "t".to_owned(),
        start_ms: now + 3_600_000,
        end_ms: now + 7_200_000,
    }];
    s.overlay = Overlay::Contests {
        section: crate::tui::overlays::contests::SECTION_REMOTE,
        item: 0,
        input: String::new(),
    };
    handle_key(
        &mut s,
        &project,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &Rects::empty(),
    );
    assert_eq!(s.watch.as_ref().map(|w| w.contest.as_str()), Some("abc999"));
    assert!(!s.pending_jobs.iter().any(|j| matches!(j, Job::Join { .. })));
    assert!(matches!(s.overlay, Overlay::None));
}

/// Enter on an unjoined *live* remote contest queues a join.
#[test]
fn contests_enter_live_queues_join() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a"]);
    let now = now_ms();
    s.contests = vec![crate::cache::ContestInfo {
        id: "abc_live".to_owned(),
        title: "t".to_owned(),
        start_ms: now - 600_000,
        end_ms: now + 600_000,
    }];
    s.overlay = Overlay::Contests {
        section: crate::tui::overlays::contests::SECTION_REMOTE,
        item: 0,
        input: String::new(),
    };
    handle_key(
        &mut s,
        &project,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &Rects::empty(),
    );
    assert!(s.watch.is_none());
    assert!(
        s.pending_jobs
            .iter()
            .any(|j| matches!(j, Job::Join { target } if target == "abc_live"))
    );
}

/// Enter on an already-joined remote contest still switches the
/// active contest (no watch, no join job).
#[test]
fn contests_enter_joined_switches_active() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a"]);
    let now = now_ms();
    s.contests = vec![crate::cache::ContestInfo {
        id: "abc351".to_owned(),
        title: "t".to_owned(),
        start_ms: now - 600_000,
        end_ms: now + 600_000,
    }];
    s.overlay = Overlay::Contests {
        section: crate::tui::overlays::contests::SECTION_REMOTE,
        item: 0,
        input: String::new(),
    };
    handle_key(
        &mut s,
        &project,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &Rects::empty(),
    );
    assert_eq!(s.active_contest.as_deref(), Some("abc351"));
    assert!(s.watch.is_none());
    assert!(!s.pending_jobs.iter().any(|j| matches!(j, Job::Join { .. })));
}

/// Sends one key through the real dispatcher.
fn press(state: &mut AppState, project: &WorkspaceRoot, code: KeyCode) {
    handle_key(
        state,
        project,
        KeyEvent::new(code, KeyModifiers::NONE),
        &Rects::empty(),
    );
}

/// Calculator tab: digits type into the perf buffer instead of
/// switching tabs (audit: `1`/`2`/`3` were swallowed by the tab
/// jumper and `3` leaked into `input` from other tabs).
#[test]
fn profile_calc_accepts_digit_keys() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a"]);
    s.overlay = Overlay::Profile {
        tab: crate::tui::overlays::profile::TAB_CALC,
        item: 0,
        input: String::new(),
    };
    for c in ['1', '2', '3', '0'] {
        press(&mut s, &project, KeyCode::Char(c));
    }
    assert!(
        matches!(&s.overlay, Overlay::Profile { tab, input, .. }
            if *tab == crate::tui::overlays::profile::TAB_CALC && input.as_str() == "1230"),
        "overlay: {:?}",
        s.overlay
    );
}

/// Calculator tab: `←`/`→` adjust perf by ±100 (audit: they were
/// dead code — arrows always switched tabs first).
#[test]
fn profile_calc_arrows_adjust_perf() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a"]);
    s.overlay = Overlay::Profile {
        tab: crate::tui::overlays::profile::TAB_CALC,
        item: 0,
        input: "1000".to_owned(),
    };
    press(&mut s, &project, KeyCode::Right);
    press(&mut s, &project, KeyCode::Left);
    press(&mut s, &project, KeyCode::Down);
    press(&mut s, &project, KeyCode::Up);
    assert!(
        matches!(&s.overlay, Overlay::Profile { tab, input, .. }
            if *tab == crate::tui::overlays::profile::TAB_CALC && input.as_str() == "1000"),
        "overlay: {:?}",
        s.overlay
    );
    // Spot-check the ±100/±50 deltas actually landed.
    s.overlay = Overlay::Profile {
        tab: crate::tui::overlays::profile::TAB_CALC,
        item: 0,
        input: "1000".to_owned(),
    };
    press(&mut s, &project, KeyCode::Right);
    assert!(matches!(&s.overlay, Overlay::Profile { input, .. } if input.as_str() == "1100"));
}

/// `3` pressed on the overview tab switches to the calculator
/// *without* leaking `'3'` into the perf buffer.
#[test]
fn profile_digit_three_from_overview_leaves_input_empty() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a"]);
    s.overlay = Overlay::Profile {
        tab: crate::tui::overlays::profile::TAB_OVERVIEW,
        item: 0,
        input: String::new(),
    };
    press(&mut s, &project, KeyCode::Char('3'));
    assert!(
        matches!(&s.overlay, Overlay::Profile { tab, input, .. }
            if *tab == crate::tui::overlays::profile::TAB_CALC && input.is_empty()),
        "overlay: {:?}",
        s.overlay
    );
}

/// `Tab`/`BackTab` and `[`/`]` cycle all three tabs — including
/// from the calculator, where `←`/`→` are perf controls.
#[test]
fn profile_bracket_and_tab_keys_cycle_tabs() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a"]);
    s.overlay = Overlay::Profile {
        tab: crate::tui::overlays::profile::TAB_OVERVIEW,
        item: 0,
        input: String::new(),
    };
    press(&mut s, &project, KeyCode::Char(']'));
    assert!(matches!(&s.overlay, Overlay::Profile { tab, .. } if *tab == 1));
    press(&mut s, &project, KeyCode::Char('['));
    assert!(matches!(&s.overlay, Overlay::Profile { tab, .. } if *tab == 0));
    press(&mut s, &project, KeyCode::Tab);
    assert!(matches!(&s.overlay, Overlay::Profile { tab, .. } if *tab == 1));
    press(&mut s, &project, KeyCode::BackTab);
    assert!(matches!(&s.overlay, Overlay::Profile { tab, .. } if *tab == 0));
    // `[`/`]`/`Tab` work from the calculator too (wraps to 0).
    s.overlay = Overlay::Profile {
        tab: crate::tui::overlays::profile::TAB_CALC,
        item: 0,
        input: String::new(),
    };
    press(&mut s, &project, KeyCode::Char(']'));
    assert!(matches!(&s.overlay, Overlay::Profile { tab, .. } if *tab == 0));
    press(&mut s, &project, KeyCode::Char('2'));
    assert!(matches!(&s.overlay, Overlay::Profile { tab, .. } if *tab == 1));
}

/// While any overlay is open it owns the mouse: rail clicks, header
/// chips, and wheel scrolls must not reach the dashboard behind it.
#[test]
fn overlay_swallows_rail_clicks_header_chips_and_wheel() {
    let mut s = fixture_state(&["a", "b"]);
    s.overlay = Overlay::Help;
    let mut rects = Rects::empty();
    rects.rail = ratatui::layout::Rect::new(0, 0, 20, 12);
    rects.inspector = ratatui::layout::Rect::new(20, 0, 40, 12);
    rects.contest_chip = ratatui::layout::Rect::new(60, 0, 10, 1);

    // Rail row 1 would select problem `b` on the dashboard.
    click(&mut s, &rects, 5, 2);
    assert_eq!(s.selected, 0, "rail click must not reach dashboard");
    assert_eq!(s.follow, crate::tui::state::Follow::Auto);
    // Header chip must not swap the open overlay.
    click(&mut s, &rects, 62, 0);
    assert!(matches!(s.overlay, Overlay::Help));
    // Wheel over the inspector must not scroll it.
    wheel(&mut s, &rects, 25, 5, true);
    assert_eq!(s.scroll, 0, "wheel must not scroll behind overlay");
}

/// Footer chips stay live under overlays: `CloseOverlay` is the
/// mouse path for dismissing a modal.
#[test]
fn footer_close_chip_still_works_under_overlay() {
    let mut s = fixture_state(&["a"]);
    s.overlay = Overlay::Help;
    let mut rects = Rects::empty();
    rects.footer_chips = vec![(
        ratatui::layout::Rect::new(0, 0, 10, 1),
        crate::tui::layout::FooterAction::CloseOverlay,
    )];
    click(&mut s, &rects, 2, 0);
    assert!(matches!(s.overlay, Overlay::None));
}

fn click(state: &mut AppState, rects: &Rects, x: u16, y: u16) {
    handle_mouse(
        state,
        rects,
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        },
    );
}

fn wheel(state: &mut AppState, rects: &Rects, x: u16, y: u16, down: bool) {
    handle_mouse(
        state,
        rects,
        crossterm::event::MouseEvent {
            kind: if down {
                crossterm::event::MouseEventKind::ScrollDown
            } else {
                crossterm::event::MouseEventKind::ScrollUp
            },
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        },
    );
}
