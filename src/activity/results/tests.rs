use super::*;
use crate::activity::sweep::sweep_tmp_orphans;
use crate::activity::{
    ACTIVITY_STALE_MS, Activity, ActivityWriter, activity_live, now_ms, read_activities,
    sweep_activities,
};
use crate::commands::submit::SubmitReport;
use crate::commands::test::engine::{CaseReport, Verdict};
use crate::state::WorkspaceRoot;
use crate::workspace::ProblemInfo;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

fn temp_project() -> (tempfile::TempDir, WorkspaceRoot) {
    let dir = tempfile::tempdir().expect("tempdir");
    let atc_dir = dir.path().join(".atc");
    fs::create_dir_all(&atc_dir).expect("mkdir .atc");
    let root = dir.path().to_path_buf();
    (dir, WorkspaceRoot { root, atc_dir })
}

fn problem(contest: &str, task: &str, label: &str) -> ProblemRef {
    ProblemRef {
        package: PathBuf::from(format!("/x/{contest}")),
        label: label.to_owned(),
        info: ProblemInfo {
            contest: contest.to_owned(),
            task: task.to_owned(),
            url: String::new(),
            time_limit: None,
            memory_limit: None,
            score: None,
            samples: 0,
        },
    }
}

#[test]
fn activity_writer_roundtrip() {
    let (_dir, project) = temp_project();
    let pid = std::process::id();
    {
        let writer = ActivityWriter::begin(&project, "test", Some("abc351/abc351_a"));
        writer.phase("building a");
        let records = read_activities(&project);
        assert_eq!(records.len(), 1);
        let live = &records[0].activity;
        assert!(live.active);
        assert_eq!(live.kind, "test");
        assert_eq!(live.problem.as_deref(), Some("abc351/abc351_a"));
        assert_eq!(live.phase, "building a");
        assert_eq!(live.pid, pid);
        assert!(activity_live(live, now_ms()));
        writer.finish();
    }
    let done = read_activities(&project);
    assert_eq!(done.len(), 1);
    assert!(!done[0].activity.active);
    assert!(done[0].activity.notice.is_none());
    // No tmp file left behind by atomic writes.
    assert!(!project.activity_file(pid, 0).with_extension("tmp").exists());
}

#[test]
fn parallel_activity_files_are_all_read() {
    let (_dir, project) = temp_project();
    // Simulate two concurrent CLI processes writing their own pid files.
    for (pid, kind, problem) in [
        (101u32, "test", "abc351/abc351_a"),
        (202u32, "submit", "abc350/abc350_b"),
    ] {
        let activity = Activity {
            seq: 0,
            source: "cli".to_owned(),
            route: None,
            active: true,
            kind: kind.to_owned(),
            problem: Some(problem.to_owned()),
            phase: "running".to_owned(),
            started_at_ms: now_ms(),
            pid,
            notice: None,
            error: None,
            updated_at_ms: now_ms(),
            submission_id: None,
        };
        let bytes = serde_json::to_vec(&activity).expect("json");
        atomic_write(&project.activity_file(pid, 0), &bytes, false).expect("write");
    }
    let records = read_activities(&project);
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|r| r.activity.active));
    assert!(records.iter().any(|r| r.activity.kind == "test"));
    assert!(records.iter().any(|r| r.activity.kind == "submit"));
}

#[test]
fn stale_activity_is_not_live() {
    let stale = Activity {
        active: true,
        updated_at_ms: now_ms().saturating_sub(ACTIVITY_STALE_MS + 1),
        ..Activity::default()
    };
    assert!(!activity_live(&stale, now_ms()));
    let fresh = Activity {
        active: true,
        updated_at_ms: now_ms(),
        ..Activity::default()
    };
    assert!(activity_live(&fresh, now_ms()));
    let inactive = Activity {
        active: false,
        updated_at_ms: now_ms(),
        ..Activity::default()
    };
    assert!(!activity_live(&inactive, now_ms()));
}

fn case(problem: &ProblemRef, verdict: Verdict, pass: bool) -> CaseReport {
    CaseReport {
        problem: problem.clone(),
        case: 1,
        verdict,
        pass,
        status: "ok",
        exit_code: Some(0),
        elapsed_ms: 12,
        timing_us: None,
        input_file: "sample_1.in".to_owned(),
        input_digest: Some(ring::digest::digest(&ring::digest::SHA256, b"1\n")),
        input: Some("1\n".to_owned()),
        expected: "1\n".to_owned(),
        actual: "1\n".to_owned(),
        stderr: String::new(),
        cmd: "a < in".to_owned(),
    }
}

fn test_inputs(project: &WorkspaceRoot, contest: &str, task: &str, count: usize) -> ProblemRef {
    let mut problem = problem(contest, task, "a");
    problem.package = project.root.join(contest);
    let source = problem.source_path();
    fs::create_dir_all(source.parent().unwrap()).expect("src dir");
    fs::write(&source, "fn main() {}").expect("source");
    let cases = problem.cases_dir();
    fs::create_dir_all(&cases).expect("cases dir");
    for index in 1..=count {
        fs::write(cases.join(format!("sample_{index}.in")), b"1\n").expect("input");
        fs::write(cases.join(format!("sample_{index}.out")), b"1\n").expect("expected");
    }
    problem
}

#[test]
fn transient_changes_to_executed_bytes_invalidate_pass() {
    let (_dir, project) = temp_project();
    let a = test_inputs(&project, "abc351", "abc351_a", 1);
    let mut row = case(&a, Verdict::Pass, true);
    row.expected = "temporary".into();
    record_test(&project, &[row], &[TestAttempt::begin(&a, None)]).unwrap();
    assert_eq!(
        submission_test_status(&project, &a, "fn main() {}"),
        TestStatus::Stale
    );
}

#[test]
fn a_changed_pair_cannot_be_recorded_as_a_full_pass() {
    let (_dir, project) = temp_project();
    let a = test_inputs(&project, "abc351", "abc351_a", 1);
    let old = a.cases_dir().join("old.out");
    fs::write(&old, "old").unwrap();
    let attempt = TestAttempt::begin_cases(&a, None, &[(a.cases_dir().join("sample_1.in"), old)]);
    record_test(&project, &[case(&a, Verdict::Pass, true)], &[attempt]).unwrap();
    assert_eq!(
        submission_test_status(&project, &a, "fn main() {}"),
        TestStatus::Stale
    );
}

#[test]
fn provenance_distinguishes_failures_partial_checks_fresh_passes_and_edits() {
    let (_dir, project) = temp_project();
    let a = test_inputs(&project, "abc351", "abc351_a", 2);
    let b = test_inputs(&project, "abc350", "abc350_a", 2);
    let source = "fn main() {}";
    let first = case(&a, Verdict::Pass, true);
    let mut second = case(&a, Verdict::Pass, true);
    second.case = 2;
    let mut wrong = case(&a, Verdict::Wa, false);
    wrong.case = 2;
    let status = || submission_test_status(&project, &a, source);
    let run = |only, rows: &[CaseReport]| {
        record_test(&project, rows, &[TestAttempt::begin(&a, only)]).expect("record result");
    };

    run(None, &[case(&a, Verdict::Pass, true), wrong]);
    assert_eq!(status(), TestStatus::Failed("WA".to_owned()));
    run(Some(1), std::slice::from_ref(&first));
    assert_eq!(status(), TestStatus::Partial);

    let mut full_second = case(&a, Verdict::Pass, true);
    full_second.case = 2;
    run(None, &[case(&a, Verdict::Pass, true), full_second]);
    assert_eq!(status(), TestStatus::Full);
    assert_eq!(
        submission_test_status(&project, &b, source),
        TestStatus::Unverified
    );
    run(Some(1), std::slice::from_ref(&first));
    assert_eq!(status(), TestStatus::FullWithPartialRerun);
    let saved = read_results(&project, a.contest(), a.task())
        .unwrap()
        .test
        .unwrap();
    assert_eq!(saved.cases.len(), 1, "latest partial rows remain available");
    assert!(!saved.all_pass, "the latest run did not cover all cases");

    fs::write(a.cases_dir().join("sample_2.out"), b"changed\n").expect("case edit");
    assert_eq!(status(), TestStatus::Stale);
    run(None, &[]);
    assert_eq!(
        status(),
        TestStatus::Failed("run did not complete".to_owned())
    );

    let during = TestAttempt::begin(&a, None);
    let edited = "fn main() { println!(\"edited\"); }";
    fs::write(a.source_path(), edited).expect("edit during test");
    record_test(&project, &[first, second], &[during]).expect("record interrupted inputs");
    let after_edit = submission_test_status(&project, &a, edited);
    assert_eq!(after_edit, TestStatus::Stale);
}

#[test]
fn legacy_all_pass_is_unverified_for_submit() {
    let (_dir, project) = temp_project();
    let a = test_inputs(&project, "abc350", "abc350_a", 1);
    let results = ProblemResults {
        problem: a.key(),
        test: Some(TestResultFile {
            all_pass: true,
            cases: Vec::new(),
            updated_at_ms: now_ms(),
            provenance: None,
        }),
        ..ProblemResults::default()
    };
    write_results(&project, a.contest(), a.task(), &results).expect("old result");
    assert_eq!(
        submission_test_status(&project, &a, "fn main() {}"),
        TestStatus::Unverified
    );
}

#[test]
fn test_and_submit_results_persist_per_contest_task() {
    let (_dir, project) = temp_project();
    let a = test_inputs(&project, "abc350", "abc350_a", 1);
    let b = test_inputs(&project, "abc351", "abc351_a", 1); // same label, other contest
    let cases = vec![case(&a, Verdict::Pass, true), case(&b, Verdict::Wa, false)];
    record_test(
        &project,
        &cases,
        &[TestAttempt::begin(&a, None), TestAttempt::begin(&b, None)],
    )
    .expect("record test");
    let ra = read_results(&project, "abc350", "abc350_a").expect("a results");
    assert!(ra.test.as_ref().expect("test").all_pass);
    assert_eq!(ra.problem, "abc350/abc350_a");
    let rb = read_results(&project, "abc351", "abc351_a").expect("b results");
    assert!(!rb.test.as_ref().expect("test").all_pass);
    // No cross-contest collision: `a`'s results are untouched.
    assert!(read_results(&project, "abc351", "abc351_a").is_some());
    assert!(read_results(&project, "abc350", "abc351_a").is_none());

    let report = SubmitReport {
        problem: a.clone(),
        submission_id: "42".to_owned(),
        language: "rust".to_owned(),
        route: "atc CLI direct POST".to_owned(),
        verdict: "AC".to_owned(),
        exec_ms: Some(15),
        url: "https://atcoder.jp/contests/abc350/submissions/42".to_owned(),
        elapsed: Duration::from_secs(3),
    };
    record_submit(&project, &a, &report).expect("record submit");
    let ra = read_results(&project, "abc350", "abc350_a").expect("a results");
    // Submit append preserved the earlier test record.
    assert!(ra.test.is_some());
    assert_eq!(ra.submits.len(), 1);
    assert_eq!(ra.submits[0].verdict, "AC");
    assert_eq!(ra.submits[0].exec_ms, Some(15));
    // File is valid JSON on disk too.
    let text = fs::read_to_string(project.result_file("abc350", "abc350_a")).expect("read");
    assert!(serde_json::from_str::<serde_json::Value>(&text).is_ok());
}

#[test]
fn sweep_removes_stale_and_old_records() {
    let (_dir, project) = temp_project();
    let now = now_ms();
    // Dead process: active but heartbeat long stale.
    let dead = Activity {
        active: true,
        kind: "test".to_owned(),
        updated_at_ms: now - ACTIVITY_STALE_MS - 1,
        ..Activity::default()
    };
    // Fresh live record must survive.
    let live = Activity {
        active: true,
        kind: "submit".to_owned(),
        updated_at_ms: now,
        ..Activity::default()
    };
    // Finished long ago must be swept.
    let old_done = Activity {
        active: false,
        updated_at_ms: now - 2 * 60 * 60 * 1000,
        ..Activity::default()
    };
    // Recently finished stays for post-mortem display.
    let recent_done = Activity {
        active: false,
        updated_at_ms: now - 1_000,
        ..Activity::default()
    };
    for (pid, activity) in [(1u32, dead), (2, live), (3, old_done), (4, recent_done)] {
        let bytes = serde_json::to_vec(&activity).expect("json");
        atomic_write(&project.activity_file(pid, 0), &bytes, false).expect("write");
    }
    sweep_activities(&project);
    let mut remaining: Vec<u32> = read_activities(&project)
        .into_iter()
        .map(|r| r.pid)
        .collect();
    remaining.sort_unstable();
    assert_eq!(remaining, vec![2, 4]);
}

#[test]
fn sweep_removes_stale_tmp_orphans_recursively() {
    let (_dir, project) = temp_project();
    let activities = project.activities_dir();
    let results = project.results_dir();
    fs::create_dir_all(&activities).expect("mkdir activities");
    fs::create_dir_all(&results).expect("mkdir results");
    let orphan_a = activities.join("1-0.json.1-0.tmp");
    let orphan_b = results.join("abc350").join("abc350_a.json.9-3.tmp");
    fs::create_dir_all(orphan_b.parent().expect("parent")).expect("mkdir results contest");
    let fresh = activities.join("2-0.json.2-0.tmp");
    for path in [&orphan_a, &orphan_b, &fresh] {
        fs::write(path, b"partial").expect("write tmp");
    }
    // Sweep matches any `*.tmp`, not just the atomic-write naming.
    let other = activities.join("note.tmp");
    fs::write(&other, b"tmp").expect("write tmp");

    // max_age 0 sweeps every tmp; `now` is bumped so files created
    // in the same millisecond still count as aged.
    sweep_tmp_orphans(&project.atc_dir, now_ms() + 1_000, 0);
    assert!(!orphan_a.exists());
    assert!(!orphan_b.exists());
    assert!(!fresh.exists());
    assert!(!other.exists());

    // A huge max_age preserves in-flight temp files.
    fs::write(&orphan_a, b"partial").expect("rewrite tmp");
    sweep_tmp_orphans(&project.atc_dir, now_ms(), u64::MAX);
    assert!(orphan_a.exists());
}

#[cfg(unix)]
#[test]
fn record_test_refuses_linked_results_dir() {
    let (dir, project) = temp_project();
    let outside = dir.path().join("outside-results");
    fs::create_dir_all(&outside).expect("mkdir outside");
    std::os::unix::fs::symlink(&outside, project.results_dir()).expect("symlink results");
    let a = problem("abc350", "abc350_a", "a");

    let err = record_test(
        &project,
        &[case(&a, Verdict::Pass, true)],
        &[TestAttempt::begin(&a, None)],
    )
    .expect_err("linked results dir must be refused");
    assert!(err.to_string().contains("symlink"), "{err}");
    // Nothing was written through the link.
    assert!(fs::read_dir(&outside).expect("outside").next().is_none());
}

#[cfg(windows)]
#[test]
fn record_test_refuses_junctioned_results_dir() {
    let (dir, project) = temp_project();
    let outside = dir.path().join("outside-results");
    fs::create_dir_all(&outside).expect("mkdir outside");
    crate::workspace::boundary::junction_for_test(&project.results_dir(), &outside);
    let a = problem("abc350", "abc350_a", "a");

    let err = record_test(
        &project,
        &[case(&a, Verdict::Pass, true)],
        &[TestAttempt::begin(&a, None)],
    )
    .expect_err("junctioned results dir must be refused");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
    assert!(fs::read_dir(&outside).expect("outside").next().is_none());
}
