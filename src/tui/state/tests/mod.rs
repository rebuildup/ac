//! State tests (split from `mod.rs` for the 500-line limit).

mod sync;

use super::*;
use crate::activity::Activity;
use crate::state::{WorkspaceState, save_state};
use std::fs;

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
    s.sync(&project);
    assert_eq!(s.selected, 0);
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(bin.join("b.rs"), "fn main() {}").expect("write b");
    s.sync(&project);
    assert_eq!(s.selected, 1);
    assert_eq!(s.follow, Follow::Auto);
}

#[test]
fn auto_follow_tracks_cli_activity_slug() {
    let (_dir, project) = temp_project();
    // No bin files at all: a CLI `ac test b` must still pull focus.
    let mut s = fixture_state(&["a", "b"]);
    s.sync(&project);
    assert_eq!(s.selected, 0);
    write_activity(&project, 777, 0, "b", now_ms());
    s.sync(&project);
    assert_eq!(s.selected, 1);
    // A newer activity on `a` moves focus again.
    std::thread::sleep(std::time::Duration::from_millis(5));
    write_activity(&project, 778, 0, "a", now_ms() + 10);
    s.sync(&project);
    assert_eq!(s.selected, 0);
}

#[test]
fn pin_blocks_follow_until_released() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a", "b"]);
    s.sync(&project);
    s.move_by(1);
    assert_eq!(s.follow, Follow::Pin);
    write_activity(&project, 900, 0, "a", now_ms() + 50);
    s.sync(&project);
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
    s.sync(&project);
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
fn detail_signature_counts_uppercase_case_files() {
    let (_dir, project) = temp_project();
    let case_dir = project.cases_dir().join("a");
    fs::create_dir_all(&case_dir).expect("mkdir cases/a");
    fs::write(case_dir.join("meta.json"), "{}").expect("meta");
    let mut s = fixture_state(&["a"]);
    s.sync(&project);
    assert!(s.detail.as_ref().expect("detail").cases.is_empty());
    std::thread::sleep(std::time::Duration::from_millis(10));
    // Uppercase `.IN` is a valid case input (the collector is
    // case-insensitive); it must also invalidate the detail signature.
    fs::write(case_dir.join("EXTRA.IN"), "1\n").expect("in");
    s.sync(&project);
    let detail = s.detail.as_ref().expect("detail");
    assert_eq!(detail.cases.len(), 1);
    assert_eq!(detail.cases[0].input.trim(), "1");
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
    s.sync(&project);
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
    s.sync(&project);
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
    s.sync(&project); // baseline: no save detected
    // Silent cache-fetch jobs may be queued; only Test matters here.
    assert!(!s.pending_jobs.iter().any(|j| matches!(j, Job::Test { .. })));
    // Save again → debounce armed; fires only after the window.
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(bin.join("a.rs"), "fn main() { changed(); }").expect("rewrite a");
    s.sync(&project);
    assert!(!s.pending_jobs.iter().any(|j| matches!(j, Job::Test { .. }))); // still inside debounce
    std::thread::sleep(std::time::Duration::from_millis(AUTO_TEST_DEBOUNCE_MS + 50));
    s.sync(&project);
    assert!(
        s.pending_jobs
            .iter()
            .any(|j| matches!(j, Job::Test { slug: Some(slug) } if slug == "a"))
    );
    // A second sync does not double-enqueue (due entry consumed).
    s.pending_jobs.clear();
    s.sync(&project);
    assert!(s.pending_jobs.is_empty());
}

#[test]
fn auto_test_disabled_arms_nothing() {
    let (_dir, project) = temp_project();
    let bin = project.src_bin_dir();
    fs::create_dir_all(&bin).expect("mkdir src/bin");
    let mut s = fixture_state(&["a"]);
    fs::write(bin.join("a.rs"), "fn main() {}").expect("write a");
    s.sync(&project);
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(bin.join("a.rs"), "fn main() { v2(); }").expect("rewrite a");
    s.sync(&project);
    assert!(s.auto_test_due.is_empty());
}

#[test]
fn watch_join_fires_job_at_start() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a"]);
    s.sync(&project);
    // Arm a watch whose start is already past: next sync fires join.
    s.watch = Some(WatchContest {
        contest: "abc490".to_owned(),
        start_at_ms: 1,
    });
    s.sync(&project);
    assert!(s.watch.is_none());
    assert_eq!(s.active_contest.as_deref(), Some("abc490"));
    assert!(
        s.pending_jobs
            .iter()
            .any(|j| matches!(j, Job::Join { target } if target == "abc490"))
    );
}

#[test]
fn session_without_handle_queues_resolve_job() {
    let (_dir, project) = temp_project();
    let generation = crate::state::save_new_session(
        &project,
        "cookie",
        &crate::state::CredentialBase {
            had_session: false,
            generation: None,
        },
    )
    .expect("session")
    .expect("commit");
    let mut s = fixture_state(&["a"]);
    s.sync(&project);
    assert!(s.session);
    assert!(s.account.is_none());
    assert!(
        s.pending_jobs
            .iter()
            .any(|j| matches!(j, Job::ResolveHandle))
    );
    // Once the handle is recorded the resolve job is no longer queued.
    s.pending_jobs.clear();
    crate::state::save_session_handle_for_generation(
        &project,
        "tourist",
        Some(generation.as_str()),
    )
    .expect("handle");
    s.sync(&project);
    assert_eq!(s.account.as_deref(), Some("tourist"));
    assert!(
        !s.pending_jobs
            .iter()
            .any(|j| matches!(j, Job::ResolveHandle))
    );
}

#[test]
fn watch_armed_waits_for_start() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a"]);
    s.sync(&project);
    s.watch = Some(WatchContest {
        contest: "abc490".to_owned(),
        start_at_ms: now_ms() + 60_000,
    });
    s.sync(&project);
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
    s.sync(&project);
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

/// Auto-follow tracks the newest save/activity even across contests:
/// the rail filter switches to the followed problem's contest so the
/// selection stays visible (AUTO = follow current work).
#[test]
fn auto_follow_reveals_problem_in_other_contest() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a", "b"]);
    s.problems[1].contest = "abc490".to_owned();
    s.active_contest = Some("abc351".to_owned());
    s.sync(&project);
    write_activity(&project, 901, 0, "b", now_ms());
    s.sync(&project);
    assert_eq!(s.selected, 1);
    assert_eq!(s.active_contest.as_deref(), Some("abc490"));
    assert!(s.visible_indices().contains(&s.selected));
}

/// The startup contest default must not leave the selection on a
/// problem outside the chosen filter.
#[test]
fn contest_default_selects_visible_problem() {
    let (_dir, project) = temp_project();
    let bin = project.src_bin_dir();
    fs::create_dir_all(&bin).expect("mkdir src/bin");
    fs::write(bin.join("b.rs"), "fn main() {}").expect("write b");
    let mut s = fixture_state(&["a", "b"]);
    s.problems[1].contest = "abc490".to_owned();
    s.config.auto_follow = false;
    s.sync(&project);
    assert_eq!(s.active_contest.as_deref(), Some("abc490"));
    assert_eq!(s.selected, 1);
    assert!(s.visible_indices().contains(&s.selected));
}

/// After a watch-join completes, `state.json` reload must move the
/// selection onto a problem of the newly joined contest instead of
/// keeping the pre-join problem (which the filter hides).
#[test]
fn workspace_reload_restores_visible_selection() {
    let (_dir, project) = temp_project();
    let mut state = WorkspaceState::default();
    state.problems.insert(
        "a".to_owned(),
        ProblemEntry {
            contest: "abc351".to_owned(),
            task: "abc351_a".to_owned(),
            url: String::new(),
            slug: "a".to_owned(),
        },
    );
    save_state(&project, &state).expect("save state");
    let mut s = fixture_state(&["a"]);
    s.sync(&project);
    // Watch fires: filter switches to abc490 before it has problems.
    s.watch = Some(WatchContest {
        contest: "abc490".to_owned(),
        start_at_ms: 1,
    });
    s.sync(&project);
    assert_eq!(s.active_contest.as_deref(), Some("abc490"));
    // Join completes: state.json gains the abc490 problem.
    state.problems.insert(
        "b".to_owned(),
        ProblemEntry {
            contest: "abc490".to_owned(),
            task: "abc490_b".to_owned(),
            url: String::new(),
            slug: "b".to_owned(),
        },
    );
    std::thread::sleep(std::time::Duration::from_millis(20));
    save_state(&project, &state).expect("save state");
    s.sync(&project);
    assert_eq!(s.selected, s.index_of("b").expect("b index"));
    assert!(s.visible_indices().contains(&s.selected));
}

/// A corrupt `state.json` must not kill the dashboard: the last good
/// workspace stays loaded, an error toast explains why, and fixing
/// the file recovers on the next mtime change.
#[test]
fn corrupt_state_json_keeps_workspace_and_recovers() {
    let (_dir, project) = temp_project();
    let mut state = WorkspaceState::default();
    state.problems.insert(
        "a".to_owned(),
        ProblemEntry {
            contest: "abc351".to_owned(),
            task: "abc351_a".to_owned(),
            url: String::new(),
            slug: "a".to_owned(),
        },
    );
    save_state(&project, &state).expect("save state");
    let mut s = fixture_state(&["a"]);
    s.sync(&project);
    assert_eq!(s.problems.len(), 1);

    std::fs::write(project.state_file(), "{ not json").expect("corrupt");
    s.sync(&project);
    assert_eq!(s.problems.len(), 1);
    assert!(
        s.toasts.iter().any(|t| t.text.contains("state.json")),
        "expected state.json error toast: {:?}",
        s.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );
    // Repeated syncs with the same bad file do not spam toasts.
    let toast_count = s.toasts.len();
    s.sync(&project);
    assert_eq!(s.toasts.len(), toast_count);

    std::thread::sleep(std::time::Duration::from_millis(20));
    save_state(&project, &state).expect("repair");
    s.sync(&project);
    assert!(s.state_load_error.is_none());
    assert_eq!(s.problems.len(), 1);
}

/// An explicit palette/mouse-style `select` of a filtered-out
/// problem reveals it by switching the contest filter.
#[test]
fn select_reveals_problem_by_switching_contest() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a", "b"]);
    s.problems[1].contest = "abc490".to_owned();
    s.sync(&project);
    s.set_active_contest(Some("abc351".to_owned()));
    s.select(1);
    assert_eq!(s.selected, 1);
    assert_eq!(s.active_contest.as_deref(), Some("abc490"));
    assert!(s.visible_indices().contains(&s.selected));
}

/// Defensive: if `selected` ever points outside the visible list,
/// `move_by` restarts from the first visible row instead of skipping
/// one (hidden selection previously made `↓` land on row 2).
#[test]
fn move_by_from_hidden_selection_uses_first_visible() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a", "b", "c"]);
    s.problems[2].contest = "abc490".to_owned();
    s.sync(&project);
    s.active_contest = Some("abc351".to_owned());
    s.selected = 2;
    s.move_by(1);
    assert_eq!(s.selected, 0);
    assert!(s.visible_indices().contains(&s.selected));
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
    s.sync(&project);
    assert!(s.toasts.is_empty());
}

/// Selection jumps outside the arrow keys must mark the rail for
/// re-anchoring so the event loop can scroll the selected row into
/// view (contest switch, palette goto, auto-follow, watch-join).
#[test]
fn selection_changes_mark_rail_for_reanchor() {
    let mut s = fixture_state(&["a", "b", "c"]);
    s.move_by(1);
    assert!(s.rail_anchor_pending);
    s.rail_anchor_pending = false;
    s.set_active_contest(Some("abc351".to_owned()));
    assert!(s.rail_anchor_pending);
}

/// A selection below the rail's visible window is scrolled into view
/// once `ensure_rail_visible` runs with the real row count.
#[test]
fn rail_reanchors_selection_below_visible_window() {
    let slugs: Vec<String> = (0..10).map(|i| format!("p{i}")).collect();
    let refs: Vec<&str> = slugs.iter().map(String::as_str).collect();
    let mut s = fixture_state(&refs);
    s.select(9);
    assert!(s.rail_anchor_pending);
    s.rail_anchor_pending = false;
    s.ensure_rail_visible(3);
    assert_eq!(s.rail_scroll, 7);
}
