use super::*;
use crate::activity::Activity;
use crate::activity::results::{CaseResult, SubmitResultEntry, TestResultFile};

/// Path helper kept for tests: `results/<contest>/<task>.json`.
fn result_path(project: &WorkspaceRoot, contest: &str, task: &str) -> std::path::PathBuf {
    project.result_file(contest, task)
}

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
            provenance: None,
            all_pass: true,
            cases: vec![CaseResult {
                case: 1,
                verdict: "PASS".to_owned(),
                pass: true,
                elapsed_ms: 12,
                exit_code: Some(0),
                status: "ok".to_owned(),
                cmd: "cargo run --release".to_owned(),
                input_file: "sample_1.in".to_owned(),
                input: Some("private stdin sentinel".to_owned()),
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
            submission_id: None,
            updated_at_ms: now_ms(),
        },
    );
    let results = sample_results();
    crate::activity::results::record_test(&project, &[], &[]).ok();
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
    let a = &activities[0];
    assert_eq!(a["stage"], "building");
    assert_eq!(a["kind"], "test");
    assert_eq!(a["problem"], "abc350/abc350_a");
    assert_eq!(a["live"], true);
    // Free-text fields must not exist in the projection at all.
    for key in ["phase", "notice", "error", "route_text"] {
        assert!(a.get(key).is_none(), "{key} leaked into projection");
    }
    // `route` is an enum slot; a test activity has none.
    assert!(a["route"].is_null());

    let problems = state["results"].as_array().unwrap();
    assert_eq!(problems.len(), 1);
    let p = &problems[0];
    assert_eq!(p["problem"], "abc350/abc350_a");
    // Stdout / commands must never leave the process.
    let case = &p["test"]["cases"][0];
    assert!(case.get("input_file").is_none());
    assert!(case.get("input").is_none());
    assert!(!state.to_string().contains("private stdin sentinel"));
    assert!(case.get("actual").is_none());
    assert!(case.get("expected").is_none());
    assert!(case.get("cmd").is_none());
    assert!(case.get("stderr").is_none());
    assert_eq!(case["verdict"], "PASS");
    assert_eq!(p["submits"][0]["submission_id"], "12345678");
    assert_eq!(p["submits"][0]["route"], "extension_turnstile");
}

/// Credential/path sentinels planted in every free-text field must
/// never appear anywhere in the serialized projection.
#[test]
fn projection_excludes_credential_and_path_sentinels() {
    let (_dir, project) = temp_project();
    let sentinel = "SE7EN_T0K3N_abc123";
    let path_sentinel = project.root.join("secret-dir").display().to_string();
    write_activity(
        &project,
        9,
        0,
        &Activity {
            active: false,
            kind: "login".to_owned(),
            problem: None,
            phase: format!("waiting for sign-in {sentinel} {path_sentinel}"),
            started_at_ms: 1,
            pid: 9,
            seq: 0,
            source: "cli".to_owned(),
            route: Some(format!("route with {sentinel}")),
            notice: Some(format!("pairing https://x/#atc-pair={sentinel}")),
            error: Some(format!("failed: {sentinel} at {path_sentinel}")),
            submission_id: None,
            updated_at_ms: 1,
        },
    );
    // A results file carrying hostile strings too.
    let mut results = sample_results();
    results.submits[0].route = format!("evil {sentinel}");
    results.submits[0].language = format!("lang {sentinel}");
    results.submits[0].url = format!("https://evil.example/{sentinel}");
    results.submits[0].verdict = format!("AC{sentinel}");
    let path = result_path(&project, "abc350", "abc350_a");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, serde_json::to_vec(&results).unwrap()).unwrap();

    let state = project_state(&project);
    let body = serde_json::to_string(&state).unwrap();
    assert!(!body.contains(sentinel), "sentinel leaked: {body}");
    assert!(!body.contains("secret-dir"), "path leaked: {body}");
    // Hostile values degrade to safe constants.
    let a = &state["activities"][0];
    assert_eq!(a["stage"], "waiting_auth");
    assert_eq!(a["route"], "other");
    assert_eq!(a["failed"], true);
    let s = &state["results"][0]["submits"][0];
    assert_eq!(s["route"], "other");
    assert_eq!(s["verdict"], "UNKNOWN");
    assert!(s["url"].is_null());
    // Hostile language degrades to null, never a filtered copy.
    assert!(s["language"].is_null());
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
            submission_id: None,
            updated_at_ms: 1, // far past ACTIVITY_STALE_MS
        },
    );
    let state = project_state(&project);
    assert_eq!(state["activities"][0]["live"], false);
}

/// Beyond `MAX_ACTIVITIES` the projection keeps live/newest records
/// and reports the drop count — never silently truncates.
#[test]
fn activity_cap_keeps_live_and_reports_truncation() {
    let (_dir, project) = temp_project();
    let total = MAX_ACTIVITIES + 3;
    for i in 0..total {
        write_activity(
            &project,
            100,
            i as u64,
            &Activity {
                active: i == 0, // only the first is live-ish
                kind: "test".to_owned(),
                problem: None,
                phase: "running cases 1/2".to_owned(),
                started_at_ms: i as u64,
                pid: 100,
                seq: i as u64,
                source: "cli".to_owned(),
                route: None,
                notice: None,
                error: None,
                submission_id: None,
                // newest heartbeat on the live one only
                updated_at_ms: if i == 0 { now_ms() } else { 1 },
            },
        );
    }
    let state = project_state(&project);
    let activities = state["activities"].as_array().unwrap();
    assert_eq!(activities.len(), MAX_ACTIVITIES);
    assert_eq!(state["truncated"]["activities"], 3);
    // The live record (seq 0, fresh heartbeat) must survive.
    assert!(
        activities
            .iter()
            .any(|a| a["seq"] == 0 && a["live"] == true),
        "live record was truncated away"
    );
}

/// A results file past the per-file read bound cannot be projected,
/// but the drop must be *counted* in `truncated.problems` — a valid
/// large history must not vanish silently from `/state`.
#[test]
fn oversized_results_file_is_counted_as_truncated() {
    let (_dir, project) = temp_project();
    let path = result_path(&project, "abc350", "abc350_a");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Oversized but structurally plausible content; the size guard
    // fires before parsing.
    let size = usize::try_from(MAX_STATE_FILE_BYTES + 1).expect("fits usize");
    let mut bytes = vec![b' '; size];
    bytes[..1].copy_from_slice(b"{");
    std::fs::write(&path, bytes).unwrap();
    // A normal sibling problem still projects.
    crate::activity::results::record_test(&project, &[], &[]).ok();

    let state = project_state(&project);
    assert_eq!(state["truncated"]["problems"], 1);
}

/// An oversized results file is refused by the per-file cap *before*
/// the cumulative budget is charged, so it cannot starve a later
/// valid file regardless of directory iteration order.
#[test]
fn oversized_file_does_not_consume_read_budget() {
    let (_dir, project) = temp_project();
    let oversized = result_path(&project, "abc350", "abc350_big");
    fs::create_dir_all(oversized.parent().unwrap()).unwrap();
    let size = usize::try_from(MAX_STATE_FILE_BYTES + 1).expect("fits usize");
    fs::write(&oversized, vec![b' '; size]).unwrap();
    let valid = result_path(&project, "abc350", "abc350_a");
    fs::write(&valid, serde_json::to_vec(&sample_results()).unwrap()).unwrap();

    let mut budget = MAX_STATE_TOTAL_BYTES;
    let mut skipped = 0usize;
    assert!(
        project_result_file(
            "abc350",
            "abc350_big",
            &oversized,
            &mut budget,
            &mut skipped
        )
        .is_none()
    );
    assert_eq!(skipped, 1);
    assert_eq!(
        budget, MAX_STATE_TOTAL_BYTES,
        "rejected oversized file must not consume read budget"
    );
    let (updated, projected) =
        project_result_file("abc350", "abc350_a", &valid, &mut budget, &mut skipped)
            .expect("valid file must still project");
    assert_eq!(updated, sample_results().updated_at_ms);
    assert_eq!(projected["problem"], "abc350/abc350_a");
    assert!(budget < MAX_STATE_TOTAL_BYTES);
}
