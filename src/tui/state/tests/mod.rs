//! State tests (split from `mod.rs` for the 500-line limit).

mod sync;
mod workspace;

use super::*;
use crate::activity::Activity;
use crate::workspace::ProblemInfo;
use std::fs;

/// Writes an activity record for the `contest/task` problem `key`.
fn write_activity(project: &WorkspaceRoot, pid: u32, seq: u64, key: &str, started_ms: u64) {
    let activity = Activity {
        active: true,
        kind: "test".to_owned(),
        problem: Some(key.to_owned()),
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

/// Materializes `<root>/<contest>/` as a real contest package with
/// one problem: contest `Cargo.toml` (once), `cases/<label>/`
/// (`problem.json`), and `src/<label>.rs`. Returns the problem's
/// case directory. Overwrite `problem.json` afterwards to customize
/// `ProblemInfo` before the first `sync` discovers it.
fn seed_problem(project: &WorkspaceRoot, contest: &str, label: &str) -> PathBuf {
    let contest_dir = project.root.join(contest);
    fs::create_dir_all(&contest_dir).expect("mkdir contest");
    let manifest = contest_dir.join("Cargo.toml");
    if !manifest.exists() {
        fs::write(
            &manifest,
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
        )
        .expect("write manifest");
    }
    let dir = contest_dir.join("cases").join(label);
    fs::create_dir_all(&dir).expect("mkdir problem");
    let task = format!("{contest}_{label}");
    let info = ProblemInfo {
        contest: contest.to_owned(),
        task: task.clone(),
        url: format!("https://atcoder.jp/contests/{contest}/tasks/{task}"),
        time_limit: None,
        memory_limit: None,
        score: None,
        samples: 0,
    };
    fs::write(
        dir.join("problem.json"),
        serde_json::to_string(&info).expect("json"),
    )
    .expect("write problem.json");
    let src_dir = contest_dir.join("src");
    fs::create_dir_all(&src_dir).expect("mkdir src");
    fs::write(src_dir.join(format!("{label}.rs")), "fn main() {}\n").expect("write src");
    dir
}

#[test]
fn auto_follow_tracks_bin_saves() {
    let (_dir, project) = temp_project();
    seed_problem(&project, "abc351", "a");
    seed_problem(&project, "abc351", "b");
    // Auto-follow selects the newest `src/<label>.rs` on the first
    // sync too: make `a` unambiguously newest so the baseline
    // selection is 0.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let a = project.root.join("abc351/src/a.rs");
    fs::write(&a, "fn main() { first(); }\n").expect("rewrite a");
    let mut s = fixture_state(&[]);
    s.sync(&project);
    assert_eq!(s.problems.len(), 2);
    assert_eq!(s.selected, 0);
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(
        project.root.join("abc351/src/b.rs"),
        "fn main() { v2(); }\n",
    )
    .expect("rewrite b");
    s.sync(&project);
    assert_eq!(s.selected, 1);
    assert_eq!(s.follow, Follow::Auto);
}

#[test]
fn auto_follow_tracks_cli_activity_key() {
    let (_dir, project) = temp_project();
    // No real problems on disk beyond the fixture: a CLI `atc test b`
    // must still pull focus via its `contest/task` activity key.
    let mut s = fixture_state(&["a", "b"]);
    s.sync(&project);
    assert_eq!(s.selected, 0);
    write_activity(&project, 777, 0, "abc351/abc351_b", now_ms());
    s.sync(&project);
    assert_eq!(s.selected, 1);
    // A newer activity on `a` moves focus again.
    std::thread::sleep(std::time::Duration::from_millis(5));
    write_activity(&project, 778, 0, "abc351/abc351_a", now_ms() + 10);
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
    write_activity(&project, 900, 0, "abc351/abc351_a", now_ms() + 50);
    s.sync(&project);
    assert_eq!(s.selected, 1); // stayed pinned
    s.toggle_follow();
    assert_eq!(s.follow, Follow::Auto);
    assert_eq!(s.selected, 0); // snapped to newest activity key
}

#[test]
fn parallel_pid_seq_activities_all_read() {
    let (_dir, project) = temp_project();
    // Two pids, plus two seqs under one pid (TUI spawns concurrent
    // jobs): every live record must surface in `activities`.
    write_activity(&project, 101, 0, "abc351/abc351_a", now_ms());
    write_activity(&project, 101, 1, "abc351/abc351_b", now_ms());
    write_activity(&project, 202, 0, "abc351/abc351_a", now_ms());
    let mut s = fixture_state(&["a", "b"]);
    s.sync(&project);
    assert_eq!(s.activities.len(), 3);
    assert_eq!(s.running_count(), 3);
    assert_eq!(s.live_for("abc351/abc351_a").count(), 2);
    assert_eq!(s.live_for("abc351/abc351_b").count(), 1);
}

#[test]
fn stale_activity_swept_on_sync() {
    let (_dir, project) = temp_project();
    // Dead heartbeat: updated_at_ms far in the past.
    let activity = Activity {
        active: true,
        kind: "test".to_owned(),
        problem: Some("abc351/abc351_a".to_owned()),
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
    seed_problem(&project, "abc351", "a");
    let mut s = fixture_state(&[]);
    s.config.auto_test_on_save = true;
    s.save_jobs.toggle();
    s.sync(&project); // baseline: no save detected
    // Silent cache-fetch jobs may be queued; only Test matters here.
    assert!(!s.pending_jobs.iter().any(|j| matches!(j, Job::Test { .. })));
    // Save again → debounce armed; fires only after the window. The
    // job selector is the `contest/task` problem key.
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(
        project.root.join("abc351/src/a.rs"),
        "fn main() { changed(); }\n",
    )
    .expect("rewrite a");
    s.sync(&project);
    assert!(!s.pending_jobs.iter().any(|j| matches!(j, Job::Test { .. }))); // still inside debounce
    std::thread::sleep(std::time::Duration::from_millis(450));
    s.sync(&project);
    s.queue_saved_source();
    assert!(
        s.pending_jobs
            .iter()
            .any(|j| matches!(j, Job::Test { problem: Some(p) } if p == "abc351/abc351_a"))
    );
    // A second sync does not double-enqueue (due entry consumed).
    s.pending_jobs.clear();
    s.sync(&project);
    s.queue_saved_source();
    assert!(s.pending_jobs.is_empty());
}

#[test]
fn project_setting_alone_cannot_start_automatic_cargo_work() {
    let (_dir, project) = temp_project();
    seed_problem(&project, "abc351", "a");
    let mut s = fixture_state(&[]);
    s.config.auto_test_on_save = true;
    s.sync(&project);
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(
        project.root.join("abc351/src/a.rs"),
        "fn main() { v2(); }\n",
    )
    .expect("rewrite a");
    s.sync(&project);
    std::thread::sleep(std::time::Duration::from_millis(450));
    s.queue_saved_source();
    assert!(!s.pending_jobs.iter().any(Job::builds));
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
    s.problems[1].info.contest = "abc490".to_owned();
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
    s.problems[1].info.contest = "abc490".to_owned();
    s.active_contest = Some("abc351".to_owned());
    s.sync(&project);
    write_activity(&project, 901, 0, "abc490/abc351_b", now_ms());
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
    seed_problem(&project, "abc351", "a");
    seed_problem(&project, "abc490", "b");
    // Make b's src/b.rs unambiguously the newest save.
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(
        project.root.join("abc490/src/b.rs"),
        "fn main() { fresh(); }\n",
    )
    .expect("rewrite b");
    let mut s = fixture_state(&[]);
    s.config.auto_follow = false;
    s.sync(&project);
    assert_eq!(s.active_contest.as_deref(), Some("abc490"));
    assert_eq!(s.selected, s.index_of("abc490/abc490_b").expect("b"));
    assert!(s.visible_indices().contains(&s.selected));
}

/// An explicit palette/mouse-style `select` of a filtered-out
/// problem reveals it by switching the contest filter.
#[test]
fn select_reveals_problem_by_switching_contest() {
    let (_dir, project) = temp_project();
    let mut s = fixture_state(&["a", "b"]);
    s.problems[1].info.contest = "abc490".to_owned();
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
    s.problems[2].info.contest = "abc490".to_owned();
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
    let labels: Vec<String> = (0..10).map(|i| format!("p{i}")).collect();
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let mut s = fixture_state(&refs);
    s.select(9);
    assert!(s.rail_anchor_pending);
    s.rail_anchor_pending = false;
    s.ensure_rail_visible(3);
    assert_eq!(s.rail_scroll, 7);
}
