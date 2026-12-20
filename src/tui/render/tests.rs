//! Render tests (split from `render.rs` for the 500-line cap).

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::*;
use crate::cache::{ContestInfo, Submission};
use crate::rating::RatedContest;
use crate::tui::layout::FooterAction;
use crate::tui::state::fixture_state;

/// Draws `state` on a `w`×`h` test backend and returns the
/// visible text plus the frame geometry.
fn draw(state: &AppState, w: u16, h: u16) -> (String, Rects) {
    let backend = TestBackend::new(w, h);
    let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
    terminal
        .draw(|frame| {
            let rects = render(frame, state);
            // Stash geometry through a side channel: render returns
            // it, but `draw` closure can't — recompute cheaply.
            let _ = rects;
        })
        .expect("draw");
    let buffer = terminal.backend().buffer().clone();
    (
        screen_text(&buffer),
        layout::compute(
            Rect::new(0, 0, w, h),
            layout::breakpoint(w, h, Density::parse(&state.config.density)),
            0,
        ),
    )
}

/// Draws `state` and returns text *plus the real recorded rects*
/// (chip/hit geometry only exists on the render pass).
fn draw_full(state: &AppState, w: u16, h: u16) -> (String, Rects) {
    let backend = TestBackend::new(w, h);
    let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
    let mut rects = Rects::empty();
    terminal
        .draw(|frame| {
            rects = render(frame, state);
        })
        .expect("draw");
    let buffer = terminal.backend().buffer().clone();
    (screen_text(&buffer), rects)
}

/// Left-click helper at `(x, y)`.
fn click(state: &mut AppState, rects: &Rects, x: u16, y: u16) {
    crate::tui::input::handle_mouse(
        state,
        rects,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        },
    );
}

/// Signed-in state with one rated contest and one submission.
fn profile_state() -> AppState {
    let now = crate::activity::now_ms();
    let mut state = fixture_state(&["a"]);
    state.account = Some("tourist".to_owned());
    state.profile_handle = Some("tourist".to_owned());
    state.history = vec![RatedContest {
        contest: "abc351".to_owned(),
        name: "AtCoder Beginner Contest 351".to_owned(),
        end_ms: now - 3_600_000,
        place: 1,
        old_rating: 1500,
        new_rating: 1600,
        performance: 1900,
    }];
    state.submissions = vec![Submission {
        id: 42,
        contest: "abc351".to_owned(),
        problem: "abc351_a".to_owned(),
        epoch_second: i64::try_from(now / 1000).unwrap_or(i64::MAX),
        result: "AC".to_owned(),
        language: "Rust".to_owned(),
        exec_ms: Some(12),
    }];
    state
}

/// Flattens a buffer into visible text rows for assertions.
fn screen_text(buffer: &Buffer) -> String {
    let area = buffer.area;
    let mut out = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            out.push_str(buffer[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn state_with_density(density: &str) -> AppState {
    let mut state = fixture_state(&["a", "b"]);
    state.config.density = density.to_owned();
    state
}

#[test]
fn wide_breakpoint_shows_rail_left_of_inspector() {
    let state = state_with_density("auto");
    let (text, rects) = draw(&state, 120, 30);
    assert_eq!(rects.bp, layout::Breakpoint::Wide);
    assert!(rects.rail.width > 0 && rects.inspector.width > 0);
    // Inspector shows the selected task id on the right side.
    let task_pos = text.find("abc351_a").expect("task id rendered");
    // Rail slug row exists left of the inspector.
    assert!(text.contains(" a "), "rail row missing:\n{text}");
    let _ = task_pos;
    // Footer hints always visible.
    assert!(text.contains("palette") || text.contains("quit"));
}

#[test]
fn medium_breakpoint_keeps_two_columns() {
    let state = state_with_density("auto");
    let (text, rects) = draw(&state, 90, 30);
    assert_eq!(rects.bp, layout::Breakpoint::Medium);
    assert!(rects.rail.width > 0 && rects.inspector.width > 0);
    assert!(text.contains("abc351_a"));
}

#[test]
fn narrow_breakpoint_stacks_rail_over_inspector() {
    let state = state_with_density("auto");
    let (text, rects) = draw(&state, 50, 30);
    assert_eq!(rects.bp, layout::Breakpoint::Narrow);
    assert!(rects.rail.height > 0 && rects.inspector.height > 0);
    assert!(rects.rail.y < rects.inspector.y);
    assert!(text.contains("abc351_a"));
}

#[test]
fn ultracompact_collapses_to_single_column() {
    let state = state_with_density("auto");
    let (_text, rects) = draw(&state, 30, 10);
    assert_eq!(rects.bp, layout::Breakpoint::UltraCompact);
    assert_eq!(rects.rail, Rect::default());
    assert!(rects.inspector.height > 0);
}

#[test]
fn density_override_forces_stacking_on_wide_terminal() {
    let state = state_with_density("compact");
    let (_text, rects) = draw(&state, 120, 30);
    // compact forces the stacked layout even at 120 cols.
    assert_eq!(rects.bp, layout::Breakpoint::Narrow);
    assert!(rects.rail.y < rects.inspector.y);
}

#[test]
fn overlays_render_above_dashboard() {
    let mut state = fixture_state(&["a"]);
    state.overlay = Overlay::Help;
    let (text, _) = draw(&state, 100, 30);
    assert!(text.contains("keybindings") || text.contains("keys"));
}

/// `rail_row_at` must agree with the Y coordinates the rail
/// actually renders, at every stacked/side-by-side breakpoint.
#[test]
fn rail_hit_test_matches_rendered_rows() {
    for (w, h, bp) in [
        (120u16, 30u16, layout::Breakpoint::Wide),
        (90, 30, layout::Breakpoint::Medium),
        (50, 30, layout::Breakpoint::Narrow),
    ] {
        let state = fixture_state(&["alpha", "beta", "gamma"]);
        let backend = TestBackend::new(w, h);
        let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
        let mut rects = Rects::empty();
        terminal
            .draw(|frame| {
                rects = render(frame, &state);
            })
            .expect("draw");
        assert_eq!(rects.bp, bp, "breakpoint at {w}x{h}");
        let buffer = terminal.backend().buffer().clone();
        // Locate each slug's rendered row inside the rail and
        // confirm the hit-test maps it to the same data index.
        for (index, slug) in ["alpha", "beta", "gamma"].iter().enumerate() {
            let mut found = None;
            'scan: for y in rects.rail.y..rects.rail.y + rects.rail.height {
                let mut row = String::new();
                for x in rects.rail.x..rects.rail.x + rects.rail.width {
                    row.push_str(buffer[(x, y)].symbol());
                }
                if row.contains(slug) {
                    found = Some(y);
                    break 'scan;
                }
            }
            let y = found.unwrap_or_else(|| panic!("slug {slug} not rendered at {w}x{h}"));
            let x = rects.rail.x + 1;
            assert_eq!(
                rects.rail_row_at(x, y),
                Some(index),
                "hit-test mismatch for {slug} at {w}x{h} (x={x}, y={y})"
            );
        }
        // Border rows never hit-test; clicks left of the rail
        // (inspector side) at the same Y must not hit either.
        let x = rects.rail.x + 1;
        assert_eq!(rects.rail_row_at(x, rects.rail.y), None, "top border");
        assert_eq!(
            rects.rail_row_at(x, rects.rail.y + rects.rail.height - 1),
            None,
            "bottom border"
        );
        // Side-by-side breakpoints: an inspector-column x at a
        // rail-row y must not hit (Narrow stacks full-width, so
        // every x inside the rail rect legitimately hits there).
        if bp != layout::Breakpoint::Narrow {
            assert_eq!(
                rects.rail_row_at(rects.inspector.x + 1, rects.rail.y + 2),
                None,
                "inspector x must not hit the rail"
            );
        }
    }
}

/// With `rail_scroll > 0` the hit-test still returns the *visual*
/// row index; `input.rs` adds the scroll offset itself.
#[test]
fn rail_hit_test_respects_scroll_offset_boundary() {
    let mut state = fixture_state(&["a", "b", "c", "d", "e"]);
    state.rail_scroll = 1;
    let (_text, rects) = draw(&state, 120, 30);
    // First visible data row under scroll=1 is problem index 1;
    // hit-test returns visual index 0 for it.
    let header_rows = layout::rail_header_rows(rects.bp);
    let first_data_y = rects.rail.y + 1 + u16::try_from(header_rows).unwrap_or(0);
    let x = rects.rail.x + 1;
    assert_eq!(rects.rail_row_at(x, first_data_y), Some(0));
    assert_eq!(rects.rail_row_at(x, first_data_y - 1), None);
}

/// FR-101/102: every footer hint chip records a rect whose click
/// dispatches the same action as its key.
#[test]
fn footer_chip_click_dispatches_action() {
    let mut state = fixture_state(&["a"]);
    let (_text, rects) = draw_full(&state, 120, 30);
    assert!(!rects.footer_chips.is_empty(), "no footer chips recorded");
    // Palette chip click opens the palette overlay.
    let (rect, _) = *rects
        .footer_chips
        .iter()
        .find(|(_, a)| *a == FooterAction::Palette)
        .expect("palette chip");
    click(&mut state, &rects, rect.x + rect.width / 2, rect.y);
    assert!(matches!(state.overlay, Overlay::Palette { .. }));
    // Quit chip click sets the quit flag.
    let mut state = fixture_state(&["a"]);
    let (_text, rects) = draw_full(&state, 120, 30);
    let (rect, _) = *rects
        .footer_chips
        .iter()
        .find(|(_, a)| *a == FooterAction::Quit)
        .expect("quit chip");
    click(&mut state, &rects, rect.x + rect.width / 2, rect.y);
    assert!(state.quit);
    // Clicking the footer row *between* chips hits nothing.
    let mut state = fixture_state(&["a"]);
    let (_text, rects) = draw_full(&state, 120, 30);
    let gap_x = (rects.footer.x..rects.footer.x + rects.footer.width)
        .find(|&x| rects.footer_chip_at(x, rects.footer.y).is_none())
        .expect("footer gap");
    click(&mut state, &rects, gap_x, rects.footer.y);
    assert!(!state.quit);
    assert!(matches!(state.overlay, Overlay::None));
}

/// FR-103: the `[<contest> ▾]` header chip opens the Contests
/// overlay when clicked.
#[test]
fn contest_chip_click_opens_contests_overlay() {
    let mut state = fixture_state(&["a"]);
    let (_text, rects) = draw_full(&state, 120, 30);
    assert!(!rects.contest_chip.is_empty(), "contest chip not recorded");
    let chip = rects.contest_chip;
    click(&mut state, &rects, chip.x + chip.width / 2, chip.y);
    assert!(matches!(state.overlay, Overlay::Contests { .. }));
}

/// FR-104: the Contests overlay renders all three sections and
/// records clickable row hits at every side-by-side breakpoint.
#[test]
fn contests_overlay_renders_sections_and_hits() {
    let now = crate::activity::now_ms();
    for (w, h) in [(120u16, 30u16), (90, 30), (50, 30)] {
        let mut state = fixture_state(&["a", "b"]);
        state.contests = vec![
            ContestInfo {
                id: "abc_live".to_owned(),
                title: "Live Contest".to_owned(),
                start_ms: now - 600_000,
                end_ms: now + 600_000,
            },
            ContestInfo {
                id: "abc_next".to_owned(),
                title: "Next Contest".to_owned(),
                start_ms: now + 3_600_000,
                end_ms: now + 7_200_000,
            },
        ];
        state.overlay = Overlay::Contests {
            section: crate::tui::overlays::contests::SECTION_WORKSPACE,
            item: 0,
            input: String::new(),
        };
        let (text, rects) = draw_full(&state, w, h);
        for needle in ["workspace", "active & upcoming", "join", "all problems"] {
            assert!(text.contains(needle), "missing {needle} at {w}x{h}");
        }
        assert!(
            rects.overlay_hits.len() >= 2,
            "workspace rows not clickable at {w}x{h}"
        );
        // Remote section lists live + upcoming with countdowns.
        state.overlay = Overlay::Contests {
            section: crate::tui::overlays::contests::SECTION_REMOTE,
            item: 0,
            input: String::new(),
        };
        let (text, rects) = draw_full(&state, w, h);
        assert!(text.contains("abc_live"), "live row missing at {w}x{h}");
        assert!(text.contains("abc_next"), "upcoming row missing at {w}x{h}");
        assert!(
            rects
                .overlay_hits
                .iter()
                .any(|(_, hit)| matches!(hit, crate::tui::layout::OverlayHit::Remote(_))),
            "remote hits missing at {w}x{h}"
        );
        // Join section renders the input prompt.
        state.overlay = Overlay::Contests {
            section: crate::tui::overlays::contests::SECTION_JOIN,
            item: 0,
            input: "abc".to_owned(),
        };
        let (text, _) = draw_full(&state, w, h);
        assert!(text.contains("abc"), "join input missing at {w}x{h}");
    }
}

/// Overlay row clicks select the row (Enter activates).
#[test]
fn contests_overlay_click_selects_row() {
    let mut state = fixture_state(&["a", "b"]);
    state.problems[1].contest = "abc490".to_owned();
    state.overlay = Overlay::Contests {
        section: crate::tui::overlays::contests::SECTION_WORKSPACE,
        item: 0,
        input: String::new(),
    };
    let (_text, rects) = draw_full(&state, 120, 30);
    // Joined contests sort alphabetically: items are
    // 0="all", 1="abc351", 2="abc490".
    let hit = rects
        .overlay_hits
        .iter()
        .find(|(_, hit)| matches!(hit, crate::tui::layout::OverlayHit::Workspace(2)))
        .map(|(rect, _)| *rect)
        .expect("workspace hit for abc490");
    click(&mut state, &rects, hit.x + 2, hit.y);
    assert!(matches!(
        state.overlay,
        Overlay::Contests {
            section: 0,
            item: 2,
            ..
        }
    ));
}

/// FR-107/108: the Diff badge renders the compressed difficulty
/// when the active contest is not live.
#[test]
fn diff_badge_renders_from_cache() {
    let mut state = fixture_state(&["a"]);
    state.diffs.insert("abc351_a".to_owned(), 1200);
    let (text, _) = draw(&state, 120, 30);
    assert!(text.contains("1200"), "diff badge missing:\n{text}");
}

/// FR-202..205: the Profile overlay renders its three tabs at
/// side-by-side and stacked breakpoints.
#[test]
fn profile_overlay_renders_all_tabs() {
    for (w, h) in [(120u16, 30u16), (50, 30)] {
        let mut state = profile_state();
        for (tab, needles) in [
            (
                0usize,
                vec!["overview", "submissions", "calculator", "1600"],
            ),
            (1, vec!["abc351_a", "Rust", "AC"]),
            (2, vec!["target perf", "quick targets", "stay ≥ current"]),
        ] {
            state.overlay = Overlay::Profile {
                tab,
                item: 0,
                input: String::new(),
            };
            let (text, rects) = draw_full(&state, w, h);
            for needle in needles {
                assert!(
                    text.contains(needle),
                    "missing {needle} tab {tab} at {w}x{h}:\n{text}"
                );
            }
            assert!(
                rects
                    .overlay_hits
                    .iter()
                    .any(|(_, hit)| matches!(hit, crate::tui::layout::OverlayHit::ProfileTab(_))),
                "tab hit rects missing at {w}x{h}"
            );
        }
    }
}

/// Clicking a Profile tab-strip rect switches the active tab.
#[test]
fn profile_tab_click_switches_tab() {
    let mut state = profile_state();
    state.overlay = Overlay::Profile {
        tab: crate::tui::overlays::profile::TAB_OVERVIEW,
        item: 0,
        input: String::new(),
    };
    let (_text, rects) = draw_full(&state, 120, 30);
    let hit = rects
        .overlay_hits
        .iter()
        .find(|(_, hit)| matches!(hit, crate::tui::layout::OverlayHit::ProfileTab(2)))
        .map(|(rect, _)| *rect)
        .expect("calculator tab hit");
    click(&mut state, &rects, hit.x + 1, hit.y);
    assert!(matches!(state.overlay, Overlay::Profile { tab: 2, .. }));
}

/// The header account chip shows `● <handle> <rating>` once
/// history is cached.
#[test]
fn account_chip_shows_cached_rating() {
    let state = profile_state();
    let (text, _) = draw(&state, 120, 30);
    assert!(text.contains("tourist 1600"), "chip missing:\n{text}");
}

/// A session credential whose handle is not yet resolved must not
/// render as "guest" — the account is signed in, just unnamed.
#[test]
fn account_chip_shows_signed_in_without_handle() {
    let mut state = fixture_state(&["a"]);
    state.session = true;
    let (text, _) = draw(&state, 120, 30);
    assert!(text.contains("signed in"), "chip missing:\n{text}");
    assert!(!text.contains("guest"), "guest label wrong:\n{text}");
}

/// FR-105/106: header shows the watch countdown and live contest
/// timer chips.
#[test]
fn header_shows_watch_and_live_timer_chips() {
    let now = crate::activity::now_ms();
    let mut state = fixture_state(&["a"]);
    state.contests = vec![ContestInfo {
        id: "abc351".to_owned(),
        title: "t".to_owned(),
        start_ms: now - 600_000,
        end_ms: now + 3_600_000,
    }];
    state.active_contest = Some("abc351".to_owned());
    state.watch = Some(crate::tui::state::WatchContest {
        contest: "abc490".to_owned(),
        start_at_ms: now + 600_000,
    });
    let (text, _) = draw(&state, 120, 30);
    assert!(text.contains("⏱"), "live timer chip missing:\n{text}");
    assert!(text.contains("⏳"), "watch chip missing:\n{text}");
    assert!(text.contains("[abc351 ▾]"), "contest chip missing:\n{text}");
}

/// The submit-confirm dialog must show the real first-failure
/// verdict (TLE here), not a blanket "WA".
#[test]
fn submit_confirm_shows_real_failing_verdict() {
    use crate::activity::results::TestResultFile;
    use crate::activity::{CaseResult, SlugResults};

    let mut state = fixture_state(&["a"]);
    state.results.insert(
        "a".to_owned(),
        SlugResults {
            slug: "a".to_owned(),
            test: Some(TestResultFile {
                all_pass: false,
                cases: vec![
                    CaseResult {
                        case: 1,
                        verdict: "PASS".to_owned(),
                        pass: true,
                        elapsed_ms: 5,
                        exit_code: Some(0),
                        status: "ok".to_owned(),
                        cmd: String::new(),
                        expected: String::new(),
                        actual: String::new(),
                        stderr: String::new(),
                    },
                    CaseResult {
                        case: 2,
                        verdict: "TLE".to_owned(),
                        pass: false,
                        elapsed_ms: 30_000,
                        exit_code: None,
                        status: "timeout".to_owned(),
                        cmd: String::new(),
                        expected: String::new(),
                        actual: String::new(),
                        stderr: String::new(),
                    },
                ],
                updated_at_ms: crate::activity::now_ms(),
            }),
            submits: Vec::new(),
            updated_at_ms: crate::activity::now_ms(),
        },
    );
    state.overlay = Overlay::SubmitConfirm;
    let (text, _) = draw(&state, 100, 30);
    assert!(text.contains("1/2 TLE"), "verdict missing:\n{text}");
    assert!(!text.contains("1/2 WA"), "wrong verdict shown:\n{text}");
}
