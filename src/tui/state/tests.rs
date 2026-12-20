//! State tests (split from `mod.rs` for the 500-line limit).

use super::*;
use crate::activity::Activity;
use crate::state::ProblemEntry;
use std::fs;

fn temp_project() -> (tempfile::TempDir, Project) {
    let dir = tempfile::tempdir().expect("tempdir");
    let ac_dir = dir.path().join(".ac");
    fs::create_dir_all(&ac_dir).expect("mkdir .ac");
    let root = dir.path().to_path_buf();
    (dir, Project { root, ac_dir })
}

fn state_with(problems: &[&str]) -> AppState {
    AppState {
        root: "ws".to_owned(),
        session: false,
        problems: problems
            .iter()
            .map(|slug| ProblemEntry {
                contest: "abc351".to_owned(),
                task: format!("abc351_{slug}"),
                url: String::new(),
                slug: (*slug).to_owned(),
            })
            .collect(),
        selected: 0,
        follow: Follow::Auto,
        activities: Vec::new(),
        results: BTreeMap::new(),
        bin_mtimes: BTreeMap::new(),
        detail: None,
        scroll: 0,
        quit: false,
        tick: 0,
        state_mtime: None,
        results_mtimes: BTreeMap::new(),
        follow_seen: None,
        detail_sig: None,
    }
}

fn write_activity(project: &Project, pid: u32, slug: &str, started_ms: u64) {
    let activity = Activity {
        active: true,
        kind: "test".to_owned(),
        slug: Some(slug.to_owned()),
        started_at_ms: started_ms,
        updated_at_ms: now_ms(),
        pid,
        ..Activity::default()
    };
    let bytes = serde_json::to_vec(&activity).expect("json");
    crate::state::atomic_write(&project.activity_file(pid), &bytes, false).expect("write activity");
}

#[test]
fn auto_follow_tracks_bin_saves() {
    let (_dir, project) = temp_project();
    let bin = project.src_bin_dir();
    fs::create_dir_all(&bin).expect("mkdir src/bin");
    fs::write(bin.join("a.rs"), "fn main() {}").expect("write a");
    let mut s = state_with(&["a", "b"]);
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
    let mut s = state_with(&["a", "b"]);
    s.sync(&project).expect("sync");
    assert_eq!(s.selected, 0);
    write_activity(&project, 777, "b", now_ms());
    s.sync(&project).expect("sync");
    assert_eq!(s.selected, 1);
    // A newer activity on `a` moves focus again.
    std::thread::sleep(std::time::Duration::from_millis(5));
    write_activity(&project, 778, "a", now_ms() + 10);
    s.sync(&project).expect("sync");
    assert_eq!(s.selected, 0);
}

#[test]
fn pin_blocks_follow_until_released() {
    let (_dir, project) = temp_project();
    let mut s = state_with(&["a", "b"]);
    s.sync(&project).expect("sync");
    s.move_by(1);
    assert_eq!(s.follow, Follow::Pin);
    write_activity(&project, 900, "a", now_ms() + 50);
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
    let mut s = state_with(&["a"]);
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
