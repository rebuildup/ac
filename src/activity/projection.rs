//! Read-only state projection served by the loopback bridge.
//!
//! `.atc/activities/` and `.atc/results/` stay the single source of
//! truth; this module is a *whitelist* view for the MV3 extension —
//! it never writes state and never forwards fields that could carry
//! credentials, local absolute paths, source, or raw stdout
//! (`CaseResult::{cmd,expected,actual,stderr}` are dropped). The
//! projection is bounded (activity/problem/case caps) so the
//! response stays small and the read is cheap enough to run per
//! request.
//!
//! Identity contract (design doc §state-sync): `project.id` is an
//! opaque FNV-1a hash of the canonical workspace root — stable across
//! runs, useless for locating the directory. Consumers must match
//! `problem` (`contest/task`) and contest/task ids against the page
//! they are on; anything that cannot be matched confidently is
//! `unknown`, never guessed.

use std::fs;

use serde_json::{Value, json};

use crate::activity::results::ProblemResults;
use crate::activity::{activity_live, now_ms, read_activities};
use crate::state::WorkspaceRoot;

/// Newest activity records included in one response.
const MAX_ACTIVITIES: usize = 32;
/// Problems included, newest `updated_at_ms` first.
const MAX_PROBLEMS: usize = 64;
/// Cases per problem included (a test file is already small; this is
/// a hard bound against pathological case dirs).
const MAX_CASES: usize = 100;

/// Builds the `/state` response body for `project`.
#[must_use]
pub(crate) fn project_state(project: &WorkspaceRoot) -> Value {
    let now = now_ms();
    let mut activities: Vec<Value> = read_activities(project)
        .iter()
        .map(|record| {
            let a = &record.activity;
            json!({
                "pid": record.pid,
                "seq": record.seq,
                "kind": a.kind,
                "problem": a.problem,
                "phase": redact(&a.phase, project),
                "active": a.active,
                "live": activity_live(a, now),
                "started_at_ms": a.started_at_ms,
                "updated_at_ms": a.updated_at_ms,
                "source": a.source,
                "route": a.route.as_deref().map(|s| redact(s, project)),
                "notice": a.notice.as_deref().map(|s| redact(s, project)),
                "error": a.error.as_deref().map(|s| redact(s, project)),
            })
        })
        .collect();
    activities.truncate(MAX_ACTIVITIES);

    json!({
        "version": 1,
        "project": { "id": project_id(project) },
        "generated_at_ms": now,
        "activities": activities,
        "results": project_results(project),
    })
}

/// Opaque, stable per-workspace id: FNV-1a/64 over the canonical root
/// path. Two projects never share an id unless they are the same
/// directory; the id reveals nothing about where that is.
fn project_id(project: &WorkspaceRoot) -> String {
    let path = project
        .root
        .canonicalize()
        .unwrap_or_else(|_| project.root.clone());
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Replaces the workspace root and the user home directory inside
/// free-text fields with `~` so the projection never carries local
/// absolute paths to the browser.
fn redact(text: &str, project: &WorkspaceRoot) -> String {
    let mut out = text.to_owned();
    let root = project.root.to_string_lossy().into_owned();
    if !root.is_empty() {
        out = out.replace(&root, "~");
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default();
    if !home.is_empty() && home != root {
        out = out.replace(&home, "~");
    }
    out
}

/// Reads every `results/<contest>/<task>.json`, projects each into
/// the whitelist schema, and returns the newest `MAX_PROBLEMS`.
fn project_results(project: &WorkspaceRoot) -> Vec<Value> {
    let Ok(contests) = fs::read_dir(project.results_dir()) else {
        return Vec::new();
    };
    let mut out: Vec<(u64, Value)> = Vec::new();
    for contest in contests.flatten() {
        let contest_dir = contest.path();
        if !contest_dir.is_dir() {
            continue;
        }
        let Some(contest_id) = contest.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(tasks) = fs::read_dir(&contest_dir) else {
            continue;
        };
        for task in tasks.flatten() {
            let path = task.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(task_id) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else {
                continue;
            };
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(results) = crate::json::from_str::<ProblemResults>(&text) else {
                continue;
            };
            out.push((
                results.updated_at_ms,
                project_problem(&contest_id, &task_id, &results, project),
            ));
        }
    }
    out.sort_by_key(|(updated, _)| std::cmp::Reverse(*updated));
    out.truncate(MAX_PROBLEMS);
    out.into_iter().map(|(_, v)| v).collect()
}

/// Whitelist projection of one `ProblemResults` file. Stdout,
/// expected/actual data, and reproduction commands stay server-side.
fn project_problem(
    contest: &str,
    task: &str,
    results: &ProblemResults,
    project: &WorkspaceRoot,
) -> Value {
    let test = results.test.as_ref().map(|t| {
        json!({
            "all_pass": t.all_pass,
            "updated_at_ms": t.updated_at_ms,
            "cases": t.cases.iter().take(MAX_CASES).map(|c| json!({
                "case": c.case,
                "verdict": c.verdict,
                "pass": c.pass,
                "elapsed_ms": c.elapsed_ms,
            })).collect::<Vec<_>>(),
        })
    });
    let submits: Vec<Value> = results
        .submits
        .iter()
        .map(|s| {
            json!({
                "submission_id": s.submission_id,
                "verdict": s.verdict,
                "exec_ms": s.exec_ms,
                "route": redact(&s.route, project),
                "language": s.language,
                "url": s.url,
                "elapsed_ms": s.elapsed_ms,
                "at_ms": s.at_ms,
            })
        })
        .collect();
    json!({
        "problem": format!("{contest}/{task}"),
        "contest": contest,
        "task": task,
        "updated_at_ms": results.updated_at_ms,
        "test": test,
        "submits": submits,
    })
}

/// Path helper kept for tests: `results/<contest>/<task>.json`.
#[cfg(test)]
fn result_path(project: &WorkspaceRoot, contest: &str, task: &str) -> std::path::PathBuf {
    project.result_file(contest, task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::Activity;
    use crate::activity::results::{CaseResult, SubmitResultEntry, TestResultFile};

    fn temp_project() -> (tempfile::TempDir, WorkspaceRoot) {
        let dir = tempfile::tempdir().expect("tempdir");
        let atc_dir = dir.path().join(".atc");
        fs::create_dir_all(&atc_dir).expect("mkdir .atc");
        let root = dir.path().to_path_buf();
        (dir, WorkspaceRoot { root, atc_dir })
    }

    fn write_activity(project: &WorkspaceRoot, pid: u32, seq: u64, activity: &Activity) {
        let path = project.activity_file(pid, seq);
        fs::create_dir_all(project.activities_dir()).unwrap();
        fs::write(&path, serde_json::to_vec(activity).unwrap()).unwrap();
    }

    fn sample_results() -> ProblemResults {
        ProblemResults {
            problem: "abc350/abc350_a".to_owned(),
            test: Some(TestResultFile {
                all_pass: true,
                cases: vec![CaseResult {
                    case: 1,
                    verdict: "PASS".to_owned(),
                    pass: true,
                    elapsed_ms: 12,
                    exit_code: Some(0),
                    status: "ok".to_owned(),
                    cmd: "cargo run --release".to_owned(),
                    expected: "1\n".to_owned(),
                    actual: "1\n".to_owned(),
                    stderr: String::new(),
                }],
                updated_at_ms: 1_700_000_000_000,
            }),
            submits: vec![SubmitResultEntry {
                submission_id: "12345678".to_owned(),
                verdict: "AC".to_owned(),
                exec_ms: Some(42),
                route: "Chrome extension (Turnstile) → https://atcoder.jp/contests/abc350/submit"
                    .to_owned(),
                language: "Rust".to_owned(),
                url: "https://atcoder.jp/contests/abc350/submissions/12345678".to_owned(),
                elapsed_ms: 900,
                at_ms: 1_700_000_001_000,
            }],
            updated_at_ms: 1_700_000_001_000,
        }
    }

    #[test]
    fn projection_whitelists_and_redacts() {
        let (_dir, project) = temp_project();
        write_activity(
            &project,
            42,
            0,
            &Activity {
                active: true,
                kind: "test".to_owned(),
                problem: Some("abc350/abc350_a".to_owned()),
                phase: format!("building in {}", project.root.display()),
                started_at_ms: 1_700_000_000_000,
                pid: 42,
                seq: 0,
                source: "cli".to_owned(),
                route: None,
                notice: Some(format!("see {}", project.root.display())),
                error: None,
                updated_at_ms: now_ms(),
            },
        );
        let results = sample_results();
        crate::activity::results::record_test(&project, &[]).ok();
        // Write the results file directly to control content.
        let path = result_path(&project, "abc350", "abc350_a");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_vec(&results).unwrap()).unwrap();

        let state = project_state(&project);
        assert_eq!(state["version"], 1);
        let id = state["project"]["id"].as_str().unwrap();
        assert_eq!(id.len(), 16);
        assert!(!id.contains(&project.root.to_string_lossy().to_string()));

        let activities = state["activities"].as_array().unwrap();
        assert_eq!(activities.len(), 1);
        let phase = activities[0]["phase"].as_str().unwrap();
        assert!(!phase.contains(&project.root.to_string_lossy().to_string()));
        assert!(phase.contains('~'));
        assert_eq!(activities[0]["live"], true);

        let problems = state["results"].as_array().unwrap();
        assert_eq!(problems.len(), 1);
        let p = &problems[0];
        assert_eq!(p["problem"], "abc350/abc350_a");
        // Stdout / commands must never leave the process.
        let case = &p["test"]["cases"][0];
        assert!(case.get("actual").is_none());
        assert!(case.get("expected").is_none());
        assert!(case.get("cmd").is_none());
        assert!(case.get("stderr").is_none());
        assert_eq!(case["verdict"], "PASS");
        assert_eq!(p["submits"][0]["submission_id"], "12345678");
    }

    #[test]
    fn projection_empty_project_is_valid() {
        let (_dir, project) = temp_project();
        let state = project_state(&project);
        assert_eq!(state["activities"].as_array().unwrap().len(), 0);
        assert_eq!(state["results"].as_array().unwrap().len(), 0);
        assert!(state["generated_at_ms"].as_u64().unwrap() > 0);
    }

    #[test]
    fn project_id_is_stable_and_distinct() {
        let (_d1, p1) = temp_project();
        let (_d2, p2) = temp_project();
        assert_eq!(project_id(&p1), project_id(&p1));
        assert_ne!(project_id(&p1), project_id(&p2));
    }

    #[test]
    fn stale_activity_is_not_live() {
        let (_dir, project) = temp_project();
        write_activity(
            &project,
            7,
            0,
            &Activity {
                active: true,
                kind: "submit".to_owned(),
                problem: None,
                phase: "old".to_owned(),
                started_at_ms: 1,
                pid: 7,
                seq: 0,
                source: "cli".to_owned(),
                route: None,
                notice: None,
                error: None,
                updated_at_ms: 1, // far past ACTIVITY_STALE_MS
            },
        );
        let state = project_state(&project);
        assert_eq!(state["activities"][0]["live"], false);
    }
}
