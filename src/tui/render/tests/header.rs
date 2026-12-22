//! Header-chip render tests.

use super::*;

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
