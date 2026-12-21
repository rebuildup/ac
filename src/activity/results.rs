//! Per-problem result persistence under `.ac/results/<contest>/<task>.json`.
//!
//! Written by the shared command cores (`ac test`, `ac submit`) and
//! read by the resident TUI panel; see `activity.rs` for the sibling
//! `activities/` live-operation records. Keys are the official
//! `(contest, task)` pair — collision-free across contests (design
//! doc §5.4).

use std::collections::BTreeMap;
use std::fs;

use serde::{Deserialize, Serialize};

use crate::activity::now_ms;
use crate::commands::submit::SubmitReport;
use crate::commands::test::engine::CaseReport;
use crate::error::{AppError, Result};
use crate::state::{WorkspaceRoot, atomic_write};
use crate::workspace::ProblemRef;

/// Submission history kept per problem.
const SUBMIT_CAP: usize = 10;

/// One evaluated case persisted for the TUI.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct CaseResult {
    /// 1-based case index.
    pub case: usize,
    /// Verdict label (`PASS`/`WA`/`RE`/`TLE`/`CE`).
    pub verdict: String,
    /// `true` on pass.
    pub pass: bool,
    /// Wall-clock milliseconds.
    pub elapsed_ms: u64,
    /// Process exit code.
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// Run status (`ok`/`error`/`timeout`).
    #[serde(default)]
    pub status: String,
    /// Reproduction command.
    #[serde(default)]
    pub cmd: String,
    /// Expected output.
    #[serde(default)]
    pub expected: String,
    /// Actual stdout.
    #[serde(default)]
    pub actual: String,
    /// Captured stderr.
    #[serde(default)]
    pub stderr: String,
}

/// Latest `ac test` outcome for one problem.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct TestResultFile {
    /// Every case passed.
    pub all_pass: bool,
    /// Per-case rows.
    pub cases: Vec<CaseResult>,
    /// Write time, unix ms.
    #[serde(default)]
    pub updated_at_ms: u64,
}

/// One `ac submit` record in the per-problem history.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SubmitResultEntry {
    /// `AtCoder` submission id.
    pub submission_id: String,
    /// Judge verdict (`AC`, `WJ`, …).
    pub verdict: String,
    /// Judge-reported execution time, ms.
    #[serde(default)]
    pub exec_ms: Option<u64>,
    /// Submission route description.
    #[serde(default)]
    pub route: String,
    /// Language used.
    #[serde(default)]
    pub language: String,
    /// Submission page URL.
    #[serde(default)]
    pub url: String,
    /// Total wall-clock ms.
    #[serde(default)]
    pub elapsed_ms: u64,
    /// Record time, unix ms.
    #[serde(default)]
    pub at_ms: u64,
}

/// `.ac/results/<contest>/<task>.json` content.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct ProblemResults {
    /// Canonical `contest/task` key (also implied by the path).
    #[serde(default)]
    pub problem: String,
    /// Latest test run.
    #[serde(default)]
    pub test: Option<TestResultFile>,
    /// Submission history, oldest first (capped).
    #[serde(default)]
    pub submits: Vec<SubmitResultEntry>,
    /// Last write time, unix ms.
    #[serde(default)]
    pub updated_at_ms: u64,
}

/// Reads `results/<contest>/<task>.json`; `None` when missing or
/// malformed.
#[must_use]
pub(crate) fn read_results(
    project: &WorkspaceRoot,
    contest: &str,
    task: &str,
) -> Option<ProblemResults> {
    let text = fs::read_to_string(project.result_file(contest, task)).ok()?;
    crate::json::from_str(&text).ok()
}

/// Persists the latest test cases, grouped per problem. Merges into
/// any existing results file so submit history is preserved.
///
/// The whole read-modify-write runs under the workspace lock:
/// `atomic_write` prevents torn files but not lost updates, and a
/// concurrent `ac submit`/`ac test` finishing at the same time would
/// otherwise overwrite this record with a stale copy.
///
/// # Errors
///
/// Lock acquisition, serialization, or write failures.
pub(crate) fn record_test(project: &WorkspaceRoot, cases: &[CaseReport]) -> Result<()> {
    let _lock = crate::state::lock_state(project)?;
    let mut by_key: BTreeMap<String, (&str, &str, Vec<&CaseReport>)> = BTreeMap::new();
    for case in cases {
        let entry = by_key
            .entry(case.problem.key())
            .or_insert_with(|| (case.problem.contest(), case.problem.task(), Vec::new()));
        entry.2.push(case);
    }
    for (key, (contest, task, group)) in by_key {
        let file = TestResultFile {
            all_pass: group.iter().all(|c| c.pass),
            cases: group
                .iter()
                .map(|c| CaseResult {
                    case: c.case,
                    verdict: c.verdict.label().to_owned(),
                    pass: c.pass,
                    elapsed_ms: c.elapsed_ms,
                    exit_code: c.exit_code,
                    status: c.status.to_owned(),
                    cmd: c.cmd.clone(),
                    expected: c.expected.clone(),
                    actual: c.actual.clone(),
                    stderr: c.stderr.clone(),
                })
                .collect(),
            updated_at_ms: now_ms(),
        };
        let mut results = read_results(project, contest, task).unwrap_or_else(|| ProblemResults {
            problem: key.clone(),
            ..ProblemResults::default()
        });
        results.test = Some(file);
        results.updated_at_ms = now_ms();
        write_results(project, contest, task, &results)?;
    }
    Ok(())
}

/// Appends a finished submission to the problem's results file, under
/// the same workspace lock as [`record_test`] for the same
/// lost-update reason.
///
/// # Errors
///
/// Lock acquisition, serialization, or write failures.
pub(crate) fn record_submit(
    project: &WorkspaceRoot,
    problem: &ProblemRef,
    report: &SubmitReport,
) -> Result<()> {
    let _lock = crate::state::lock_state(project)?;
    let mut results =
        read_results(project, problem.contest(), problem.task()).unwrap_or_else(|| {
            ProblemResults {
                problem: problem.key(),
                ..ProblemResults::default()
            }
        });
    results.submits.push(SubmitResultEntry {
        submission_id: report.submission_id.clone(),
        verdict: report.verdict.clone(),
        exec_ms: report.exec_ms,
        route: report.route.clone(),
        language: report.language.clone(),
        url: report.url.clone(),
        elapsed_ms: u64::try_from(report.elapsed.as_millis()).unwrap_or(u64::MAX),
        at_ms: now_ms(),
    });
    if results.submits.len() > SUBMIT_CAP {
        let excess = results.submits.len() - SUBMIT_CAP;
        results.submits.drain(..excess);
    }
    results.updated_at_ms = now_ms();
    write_results(project, problem.contest(), problem.task(), &results)
}

/// Serializes and atomically writes the results file; failures
/// propagate so callers can warn instead of silently losing the
/// record (the lock only protects the read-modify-write, not the
/// write itself).
fn write_results(
    project: &WorkspaceRoot,
    contest: &str,
    task: &str,
    results: &ProblemResults,
) -> Result<()> {
    let path = project.result_file(contest, task);
    project.check_state_path(&path)?;
    let bytes = serde_json::to_vec_pretty(results)
        .map_err(|e| AppError::env(format!("cannot serialize {}: {e}", path.display())))?;
    atomic_write(&path, &bytes, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::{
        ACTIVITY_STALE_MS, Activity, ActivityWriter, activity_live, now_ms, read_activities,
        sweep_activities, sweep_tmp_orphans,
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
        let ac_dir = dir.path().join(".ac");
        fs::create_dir_all(&ac_dir).expect("mkdir .ac");
        let root = dir.path().to_path_buf();
        (dir, WorkspaceRoot { root, ac_dir })
    }

    fn problem(contest: &str, task: &str, label: &str) -> ProblemRef {
        ProblemRef {
            dir: PathBuf::from(format!("/x/{contest}/{label}")),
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
            expected: "1\n".to_owned(),
            actual: "1\n".to_owned(),
            stderr: String::new(),
            cmd: "a < in".to_owned(),
        }
    }

    #[test]
    fn test_and_submit_results_persist_per_contest_task() {
        let (_dir, project) = temp_project();
        let a = problem("abc350", "abc350_a", "a");
        let b = problem("abc351", "abc351_a", "a"); // same label, other contest
        let cases = vec![case(&a, Verdict::Pass, true), case(&b, Verdict::Wa, false)];
        record_test(&project, &cases).expect("record test");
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
            route: "ac CLI direct POST".to_owned(),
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
        sweep_tmp_orphans(&project.ac_dir, now_ms() + 1_000, 0);
        assert!(!orphan_a.exists());
        assert!(!orphan_b.exists());
        assert!(!fresh.exists());
        assert!(!other.exists());

        // A huge max_age preserves in-flight temp files.
        fs::write(&orphan_a, b"partial").expect("rewrite tmp");
        sweep_tmp_orphans(&project.ac_dir, now_ms(), u64::MAX);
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

        let err = record_test(&project, &[case(&a, Verdict::Pass, true)])
            .expect_err("linked results dir must be refused");
        assert!(err.to_string().contains("symlink"), "{err}");
        // Nothing was written through the link.
        assert!(fs::read_dir(&outside).expect("outside").next().is_none());
    }
}
