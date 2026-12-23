//! Workspace-scan and detail-panel state tests (split from
//! `mod.rs` for the 500-line limit).

use std::fs;

use super::seed_problem;
use crate::tui::state::{AppState, Follow, WatchContest, fixture_state, temp_project};
use crate::workspace::ProblemInfo;

#[test]
fn detail_loads_info_and_case_io() {
    let (_dir, project) = temp_project();
    let dir = seed_problem(&project, "abc351", "a");
    let info = ProblemInfo {
        contest: "abc351".to_owned(),
        task: "abc351_a".to_owned(),
        url: "https://atcoder.jp/contests/abc351/tasks/abc351_a".to_owned(),
        time_limit: Some("2000 ms".to_owned()),
        memory_limit: Some("1024 MB".to_owned()),
        score: Some(100),
        samples: 2,
    };
    fs::write(
        dir.join("problem.json"),
        serde_json::to_string(&info).expect("json"),
    )
    .expect("problem.json");
    let cases = dir.clone();
    fs::write(cases.join("sample_1.in"), "5\n").expect("in1");
    fs::write(cases.join("sample_1.out"), "25\n").expect("out1");
    fs::write(cases.join("sample_2.in"), "7\n").expect("in2");
    fs::write(cases.join("sample_2.out"), "49\n").expect("out2");
    let mut s = fixture_state(&[]);
    s.sync(&project);
    let info = &s.selected_entry().expect("problem").info;
    assert_eq!(info.time_limit.as_deref(), Some("2000 ms"));
    assert_eq!(info.samples, 2);
    let detail = s.detail.as_ref().expect("detail");
    assert_eq!(detail.cases.len(), 2);
    assert_eq!(detail.cases[0].case, 1);
    assert_eq!(detail.cases[0].input.trim(), "5");
    assert_eq!(detail.cases[1].expected.trim(), "49");
}

#[test]
fn detail_signature_counts_uppercase_case_files() {
    let (_dir, project) = temp_project();
    let dir = seed_problem(&project, "abc351", "a");
    let mut s = fixture_state(&[]);
    s.sync(&project);
    assert!(s.detail.as_ref().expect("detail").cases.is_empty());
    std::thread::sleep(std::time::Duration::from_millis(10));
    // Uppercase `.IN` is a valid case input (the collector is
    // case-insensitive); it must also invalidate the detail signature.
    fs::write(dir.join("EXTRA.IN"), "1\n").expect("in");
    s.sync(&project);
    let detail = s.detail.as_ref().expect("detail");
    assert_eq!(detail.cases.len(), 1);
    assert_eq!(detail.cases[0].input.trim(), "1");
}

/// After a watch-join completes, a workspace rescan (the joined
/// problem appearing on disk) must move the selection onto a problem
/// of the newly joined contest instead of keeping the pre-join
/// problem (which the filter hides).
#[test]
fn workspace_rescan_restores_visible_selection() {
    let (_dir, project) = temp_project();
    seed_problem(&project, "abc351", "a");
    let mut s = fixture_state(&[]);
    s.sync(&project);
    // Watch fires: filter switches to abc490 before it has problems.
    s.watch = Some(WatchContest {
        contest: "abc490".to_owned(),
        start_at_ms: 1,
    });
    s.sync(&project);
    assert_eq!(s.active_contest.as_deref(), Some("abc490"));
    // Join completes: the abc490 problem package appears on disk.
    seed_problem(&project, "abc490", "b");
    s.sync(&project);
    assert_eq!(s.selected, s.index_of("abc490/abc490_b").expect("b index"));
    assert!(s.visible_indices().contains(&s.selected));
}

/// `apply_scope` makes the dashboard's initial selection match the
/// scope the CLI would resolve from the same directory: problem
/// scope pins the exact problem, contest scope filters and pins its
/// first problem, collection scope leaves auto-follow alone. The
/// mtime-based contest default never overrides the cwd decision.
#[test]
fn apply_scope_selects_what_cwd_resolves_to() {
    let (_dir, project) = temp_project();
    seed_problem(&project, "abc351", "a");
    seed_problem(&project, "abc351", "b");
    seed_problem(&project, "abc350", "a");

    // Problem scope: `abc351/b`.
    let mut s = AppState::new(&project);
    let scope =
        crate::workspace::scope::resolve_scope(&project, &project.root.join("abc351/cases/b"))
            .expect("problem scope");
    s.apply_scope(&scope);
    assert_eq!(s.selected, s.index_of("abc351/abc351_b").expect("b index"));
    assert_eq!(s.active_contest.as_deref(), Some("abc351"));
    assert_eq!(s.follow, Follow::Pin);
    assert!(s.contest_defaulted);

    // Contest scope: `abc351/` filters to that contest's problems.
    let mut s = AppState::new(&project);
    let scope = crate::workspace::scope::resolve_scope(&project, &project.root.join("abc351"))
        .expect("contest scope");
    s.apply_scope(&scope);
    assert_eq!(s.active_contest.as_deref(), Some("abc351"));
    assert_eq!(s.selected, s.index_of("abc351/abc351_a").expect("a index"));
    assert_eq!(s.follow, Follow::Pin);

    // Collection scope: nothing pinned, auto-follow preserved.
    let mut s = AppState::new(&project);
    let scope =
        crate::workspace::scope::resolve_scope(&project, &project.root).expect("collection scope");
    s.apply_scope(&scope);
    assert_eq!(s.active_contest, None);
    assert_eq!(s.follow, Follow::Auto);
    assert!(s.contest_defaulted);
}

/// A malformed `problem.json` is skipped by the workspace scan — the
/// problem disappears until the file is fixed, then it is rediscovered
/// on the next signature change.
#[test]
fn corrupt_problem_json_drops_and_recovers() {
    let (_dir, project) = temp_project();
    let dir = seed_problem(&project, "abc351", "a");
    let mut s = fixture_state(&[]);
    s.sync(&project);
    assert_eq!(s.problems.len(), 1);

    // Windows file timestamps have coarser granularity; without a gap
    // the corrupt write can land in the same mtime tick as the seed
    // and the workspace signature would not change.
    std::thread::sleep(std::time::Duration::from_millis(50));
    fs::write(dir.join("problem.json"), "{ not json").expect("corrupt");
    s.sync(&project);
    assert_eq!(s.problems.len(), 0);

    std::thread::sleep(std::time::Duration::from_millis(50));
    let info = ProblemInfo {
        contest: "abc351".to_owned(),
        task: "abc351_a".to_owned(),
        url: "https://atcoder.jp/contests/abc351/tasks/abc351_a".to_owned(),
        time_limit: None,
        memory_limit: None,
        score: None,
        samples: 0,
    };
    fs::write(
        dir.join("problem.json"),
        serde_json::to_string(&info).expect("json"),
    )
    .expect("repair");
    s.sync(&project);
    assert_eq!(s.problems.len(), 1);
    assert_eq!(s.problems[0].key(), "abc351/abc351_a");
}

/// A `src/` save bumps the workspace signature and triggers a
/// rescan, but the selection — and its expanded case cards — must
/// survive: expansion is per-problem UI state, cleared only when
/// the selection actually moves.
#[test]
fn workspace_rescan_preserves_expanded_cases() {
    let (_dir, project) = temp_project();
    seed_problem(&project, "abc351", "a");
    let mut s = fixture_state(&[]);
    s.sync(&project);
    assert_eq!(s.problems.len(), 1);
    s.expanded_cases.insert(1);
    s.expanded_cases.insert(2);

    std::thread::sleep(std::time::Duration::from_millis(50));
    fs::write(
        project.root.join("abc351/src/a.rs"),
        "fn main() { /* saved */ }\n",
    )
    .expect("save");
    s.sync(&project);
    assert_eq!(s.selected_entry().expect("p").key(), "abc351/abc351_a");
    assert!(s.expanded_cases.contains(&1));
    assert!(s.expanded_cases.contains(&2));

    // Removing the problem moves the selection — expansion resets.
    std::thread::sleep(std::time::Duration::from_millis(50));
    fs::remove_dir_all(project.root.join("abc351/cases/a")).expect("remove problem");
    s.sync(&project);
    assert!(s.expanded_cases.is_empty());
}
