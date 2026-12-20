//! State tests (split from `mod.rs` for the 500-line limit).

use super::*;
use crate::activity::Activity;
use crate::tui::layout::Rects;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::fs;

fn temp_project() -> (tempfile::TempDir, Project) {
    let dir = tempfile::tempdir().expect("tempdir");
    let ac_dir = dir.path().join(".ac");
    fs::create_dir_all(&ac_dir).expect("mkdir .ac");
    let root = dir.path().to_path_buf();
    (dir, Project { root, ac_dir })
}

fn write_activity(project: &Project, pid: u32, seq: u64, slug: &str, started_ms: u64) {
    let activity = Activity {
        active: true,
        kind: "test".to_owned(),
        slug: Some(slug.to_owned()),
        started_at_ms: started_ms,
        updated_at_ms: now_ms(),
        pid,
        seq,
        ..Activity::default()
    };
    let bytes = serde_json::to_vec(&activity).expect("json");
    crate::state::atomic_write(&project.activity_file(pid, seq), &bytes, false)
        .expect("write activity");
}

#[test]
fn auto_follow_tracks_bin_saves() {
    let (_dir, project) = temp_project();
    let bin = project.src_bin_dir();
    fs::create_dir_all(&bin).expect("mkdir src/bin");
    fs::write(bin.join("a.rs"), "fn main() {}").expect("write a");
    let mut s = fixture_state(&["a", "b"]);
    s.sync(&project).expect("sync");
    assert_eq!(s.selected, 0);
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(bin.join("b.rs"), "fn main() {}").expect("write b");
    s.sync(&project).expect("sync");
    assert_eq!(s.selected, 1);
    assert_eq!(s.follow, Follow::Auto);
}

#[test]
fn auto_follow_tracks_cli_activity_slug() {
    let (_dir, project) = temp_project();
    // No bin files at all: a CLI `ac test b` must still pull focus.
    let mut s = fixture_state(&["a", "b"]);
    s.sync(&project).expect("sync");
    assert_eq!(s.selected, 0);
    write_activity(&project, 777, 0, "b", now_ms());
    s.sync(&project).expect("sync");
    assert_eq!(s.selected, 1);
    // A newer activity on `a` moves focus again.
    std::thread::sleep(std::time::Duration::from_millis(5));
    write_activity(&project, 778, 0, "a", now_ms() + 10);
    s.sync(&project).expect("sync");
    assert_eq!(s.selected, 0);
}

#[test]
fn pin_blocks_follow_until_released() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a", "b"]);
    s.sync(&project).expect("sync");
    s.move_by(1);
    assert_eq!(s.follow, Follow::Pin);
    write_activity(&project, 900, 0, "a", now_ms() + 50);
    s.sync(&project).expect("sync");
    assert_eq!(s.selected, 1); // stayed pinned
    s.toggle_follow();
    assert_eq!(s.follow, Follow::Auto);
    assert_eq!(s.selected, 0); // snapped to newest activity slug
}

#[test]
fn detail_loads_meta_and_case_io() {
    let (_dir, project) = temp_project();
    let case_dir = project.cases_dir().join("a");
    fs::create_dir_all(&case_dir).expect("mkdir cases/a");
    fs::write(
        case_dir.join("meta.json"),
        r#"{"time_limit":"2000 ms","memory_limit":"1024 MB","samples":2}"#,
    )
    .expect("meta");
    fs::write(case_dir.join("sample_1.in"), "5\n").expect("in1");
    fs::write(case_dir.join("sample_1.out"), "25\n").expect("out1");
    fs::write(case_dir.join("sample_2.in"), "7\n").expect("in2");
    fs::write(case_dir.join("sample_2.out"), "49\n").expect("out2");
    let mut s = fixture_state(&["a"]);
    s.sync(&project).expect("sync");
    let detail = s.detail.as_ref().expect("detail");
    let meta = detail.meta.as_ref().expect("meta");
    assert_eq!(meta.time_limit.as_deref(), Some("2000 ms"));
    assert_eq!(meta.samples, 2);
    assert_eq!(detail.cases.len(), 2);
    assert_eq!(detail.cases[0].case, 1);
    assert_eq!(detail.cases[0].input.trim(), "5");
    assert_eq!(detail.cases[1].expected.trim(), "49");
}

#[test]
fn parallel_pid_seq_activities_all_read() {
    let (_dir, project) = temp_project();
    // Two pids, plus two seqs under one pid (TUI spawns concurrent
    // jobs): every live record must surface in `activities`.
    write_activity(&project, 101, 0, "a", now_ms());
    write_activity(&project, 101, 1, "b", now_ms());
    write_activity(&project, 202, 0, "a", now_ms());
    let mut s = fixture_state(&["a", "b"]);
    s.sync(&project).expect("sync");
    assert_eq!(s.activities.len(), 3);
    assert_eq!(s.running_count(), 3);
    assert_eq!(s.live_for("a").count(), 2);
    assert_eq!(s.live_for("b").count(), 1);
}

#[test]
fn stale_activity_swept_on_sync() {
    let (_dir, project) = temp_project();
    // Dead heartbeat: updated_at_ms far in the past.
    let activity = Activity {
        active: true,
        kind: "test".to_owned(),
        slug: Some("a".to_owned()),
        started_at_ms: 1,
        updated_at_ms: 1,
        pid: 55,
        seq: 0,
        ..Activity::default()
    };
    let bytes = serde_json::to_vec(&activity).expect("json");
    crate::state::atomic_write(&project.activity_file(55, 0), &bytes, false).expect("write");
    let mut s = fixture_state(&["a"]);
    s.sync(&project).expect("sync");
    assert!(s.activities.is_empty());
    assert!(!project.activity_file(55, 0).exists());
}

#[test]
fn auto_test_on_save_debounces_into_pending_job() {
    let (_dir, project) = temp_project();
    let bin = project.src_bin_dir();
    fs::create_dir_all(&bin).expect("mkdir src/bin");
    let mut s = fixture_state(&["a"]);
    s.config.auto_test_on_save = true;
    fs::write(bin.join("a.rs"), "fn main() {}").expect("write a");
    s.sync(&project).expect("sync"); // baseline: no save detected
    // Silent cache-fetch jobs may be queued; only Test matters here.
    assert!(!s.pending_jobs.iter().any(|j| matches!(j, Job::Test { .. })));
    // Save again → debounce armed; fires only after the window.
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(bin.join("a.rs"), "fn main() { changed(); }").expect("rewrite a");
    s.sync(&project).expect("sync");
    assert!(!s.pending_jobs.iter().any(|j| matches!(j, Job::Test { .. }))); // still inside debounce
    std::thread::sleep(std::time::Duration::from_millis(AUTO_TEST_DEBOUNCE_MS + 50));
    s.sync(&project).expect("sync");
    assert!(
        s.pending_jobs
            .iter()
            .any(|j| matches!(j, Job::Test { slug: Some(slug) } if slug == "a"))
    );
    // A second sync does not double-enqueue (due entry consumed).
    s.pending_jobs.clear();
    s.sync(&project).expect("sync");
    assert!(s.pending_jobs.is_empty());
}

#[test]
fn auto_test_disabled_arms_nothing() {
    let (_dir, project) = temp_project();
    let bin = project.src_bin_dir();
    fs::create_dir_all(&bin).expect("mkdir src/bin");
    let mut s = fixture_state(&["a"]);
    fs::write(bin.join("a.rs"), "fn main() {}").expect("write a");
    s.sync(&project).expect("sync");
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(bin.join("a.rs"), "fn main() { v2(); }").expect("rewrite a");
    s.sync(&project).expect("sync");
    assert!(s.auto_test_due.is_empty());
}

#[test]
fn watch_join_fires_job_at_start() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a"]);
    s.sync(&project).expect("sync");
    // Arm a watch whose start is already past: next sync fires join.
    s.watch = Some(WatchContest {
        contest: "abc490".to_owned(),
        start_at_ms: 1,
    });
    s.sync(&project).expect("sync");
    assert!(s.watch.is_none());
    assert_eq!(s.active_contest.as_deref(), Some("abc490"));
    assert!(
        s.pending_jobs
            .iter()
            .any(|j| matches!(j, Job::Join { target } if target == "abc490"))
    );
}

#[test]
fn watch_armed_waits_for_start() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a"]);
    s.sync(&project).expect("sync");
    s.watch = Some(WatchContest {
        contest: "abc490".to_owned(),
        start_at_ms: now_ms() + 60_000,
    });
    s.sync(&project).expect("sync");
    assert!(s.watch.is_some());
    assert!(!s.pending_jobs.iter().any(|j| matches!(j, Job::Join { .. })));
}

#[test]
fn toggle_watch_arms_and_disarms() {
    let mut s = fixture_state(&["a"]);
    let contest = crate::cache::ContestInfo {
        id: "abc490".to_owned(),
        title: "t".to_owned(),
        start_ms: now_ms() + 60_000,
        end_ms: now_ms() + 120_000,
    };
    assert!(s.toggle_watch(&contest.id, contest.start_ms));
    assert_eq!(s.watch.as_ref().map(|w| w.contest.as_str()), Some("abc490"));
    assert!(!s.toggle_watch(&contest.id, contest.start_ms));
    assert!(s.watch.is_none());
}

#[test]
fn active_contest_filters_visible_and_move() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a", "b"]);
    s.problems[1].contest = "abc490".to_owned();
    s.sync(&project).expect("sync");
    s.set_active_contest(Some("abc490".to_owned()));
    assert_eq!(s.visible_indices(), vec![1]);
    assert_eq!(s.visible_len(), 1);
    assert_eq!(s.rail_index(0), Some(1));
    // move_by stays inside the filtered list.
    s.move_by(1);
    assert_eq!(s.selected, 1);
    s.set_active_contest(None);
    assert_eq!(s.visible_len(), 2);
}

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
    crate::tui::input::handle_key(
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
    crate::tui::input::handle_key(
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
    crate::tui::input::handle_key(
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
fn press(state: &mut AppState, project: &Project, code: KeyCode) {
    crate::tui::input::handle_key(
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

#[test]
fn toast_expiry_by_kind() {
    let mut s = fixture_state(&[]);
    s.push_toast(ToastKind::Info, "hello");
    s.push_toast(ToastKind::Error, "boom");
    assert_eq!(s.toasts.len(), 2);
    // Simulate expiry by backdating.
    for t in &mut s.toasts {
        t.at_ms = 1;
    }
    s.tick = 0;
    // Call the private expire path via sync on an empty project.
    let (_dir, project) = temp_project();
    s.sync(&project).expect("sync");
    assert!(s.toasts.is_empty());
}
