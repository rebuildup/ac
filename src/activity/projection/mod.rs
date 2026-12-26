//! Read-only state projection served by the loopback bridge.
//!
//! `.atc/activities/` and `.atc/results/` stay the single source of
//! truth; this module is a *whitelist* view for the MV3 extension —
//! it never writes state and never forwards fields that could carry
//! credentials, local absolute paths, source, or raw stdout
//! (`CaseResult::{cmd,expected,actual,stderr}` are dropped).
//!
//! Free-text fields (`phase`/`notice`/`error`/`route`) are *not*
//! projected at all: activity notices legitimately carry the login
//! pairing URL (service token) and error strings can embed arbitrary
//! command output. Consumers receive typed, length-bounded values
//! only — a coarse `stage` classifier, structured `progress`,
//! `route_kind`/`kind`/`source` enums validated against known tokens,
//! and `failed`/`live` booleans. String fields that remain (`language`,
//! `url`, ids) are charset- or prefix-validated and length-capped.
//!
//! The projection is bounded (activity/problem/case/submit caps,
//! directory-scan and file-size caps, symlink/boundary checks) so the
//! response stays small, the read is cheap enough to run per request,
//! and a hostile or corrupt `.atc/` cannot amplify into an unbounded
//! response.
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
/// Submit history entries per problem (oldest-first file, newest kept).
const MAX_SUBMITS: usize = 20;
/// Directory entries scanned per `.atc` subtree — a hard bound on
/// enumeration work regardless of directory size.
const MAX_DIR_SCANNED: usize = 4096;
/// Largest single state file read into the projection. Sized so a
/// legitimate large `atc test` result (hundreds of KiB of captured
/// output per case) still projects; only truly pathological files
/// are skipped — and counted, never silently.
const MAX_STATE_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Cumulative bytes the projection will read across all result
/// files — bounds `/state` latency/memory independent of per-file
/// size. Files past the budget are counted as dropped.
const MAX_STATE_TOTAL_BYTES: u64 = 16 * 1024 * 1024;

/// Builds the `/state` response body for `project`.
#[must_use]
pub(crate) fn project_state(project: &WorkspaceRoot) -> Value {
    let now = now_ms();
    let mut records = read_activities(project);
    // Live records first, then newest — `read_activities` sorts
    // ascending by start time, so truncating it directly would keep
    // the *oldest* jobs and drop the ones a user is watching.
    records.sort_by(|a, b| {
        let la = activity_live(&a.activity, now);
        let lb = activity_live(&b.activity, now);
        lb.cmp(&la)
            .then(b.activity.updated_at_ms.cmp(&a.activity.updated_at_ms))
    });
    let activities_dropped = records.len().saturating_sub(MAX_ACTIVITIES);
    let activities: Vec<Value> = records
        .iter()
        .take(MAX_ACTIVITIES)
        .map(|record| project_activity(record, now))
        .collect();

    let (results, problems_dropped) = project_results(project);
    json!({
        "version": 1,
        "project": {
            "id": project_id(project),
            "account": account_handle(project),
        },
        "generated_at_ms": now,
        "truncated": {
            "activities": activities_dropped,
            "problems": problems_dropped,
        },
        "activities": activities,
        "results": results,
    })
}

/// One activity record → whitelisted typed fields only. Raw
/// `phase`/`notice`/`error`/`route` text never leaves the process.
fn project_activity(record: &crate::activity::ActivityRecord, now: u64) -> Value {
    let a = &record.activity;
    json!({
        "pid": record.pid,
        "seq": record.seq,
        "kind": kind_token(&a.kind),
        "problem": problem_key_opt(a.problem.as_deref()),
        "stage": stage_of(&a.phase),
        "progress": progress_of(&a.phase),
        "active": a.active,
        "live": activity_live(a, now),
        "started_at_ms": a.started_at_ms,
        "updated_at_ms": a.updated_at_ms,
        "source": source_token(&a.source),
        "route": route_kind(a.route.as_deref()),
        "submission_id": submission_id_opt(a.submission_id.as_deref()),
        "failed": !a.active && a.error.is_some(),
    })
}

/// Opaque, stable per-workspace id: FNV-1a/64 over the canonical root
/// path. Two projects never share an id unless they are the same
/// directory; the id reveals nothing about where that is.
pub(crate) fn project_id(project: &WorkspaceRoot) -> String {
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

/// The authenticated account handle, when one is stored — lets the
/// extension show *which* account a project's state belongs to
/// without exposing credentials.
fn account_handle(project: &WorkspaceRoot) -> Value {
    crate::state::load_session_handle(project)
        .map_or(Value::Null, |h| Value::String(bounded_text(&h, 64)))
}

/// Reads every `results/<contest>/<task>.json`, projects each into
/// the whitelist schema, and returns the newest `MAX_PROBLEMS` plus
/// the number dropped by the cap.
fn project_results(project: &WorkspaceRoot) -> (Vec<Value>, usize) {
    let Ok(contests) = fs::read_dir(project.results_dir()) else {
        return (Vec::new(), 0);
    };
    let mut out: Vec<(u64, Value)> = Vec::new();
    let mut scanned = 0usize;
    // Files that exist but cannot be served (oversized, past the
    // total budget, or unparseable) are counted as dropped so the
    // `truncated` block stays honest instead of silently omitting a
    // problem's whole history.
    let mut skipped = 0usize;
    let mut budget = MAX_STATE_TOTAL_BYTES;
    'outer: for contest in contests.flatten() {
        scanned += 1;
        if scanned > MAX_DIR_SCANNED {
            break;
        }
        let contest_dir = contest.path();
        if contest_dir.is_symlink() || !contest_dir.is_dir() {
            continue;
        }
        if project.check_state_path(&contest_dir).is_err() {
            continue;
        }
        let Some(contest_id) = contest.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !id_token(&contest_id) {
            continue;
        }
        let Ok(tasks) = fs::read_dir(&contest_dir) else {
            continue;
        };
        for task in tasks.flatten() {
            scanned += 1;
            if scanned > MAX_DIR_SCANNED {
                break 'outer;
            }
            let path = task.path();
            if task.file_type().is_ok_and(|t| t.is_symlink()) {
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if project.check_state_path(&path).is_err() {
                continue;
            }
            let Some(task_id) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else {
                continue;
            };
            if !id_token(&task_id) {
                continue;
            }
            if let Some(entry) =
                project_result_file(&contest_id, &task_id, &path, &mut budget, &mut skipped)
            {
                out.push(entry);
            }
        }
    }
    out.sort_by_key(|(updated, _)| std::cmp::Reverse(*updated));
    let dropped = out.len().saturating_sub(MAX_PROBLEMS) + skipped;
    out.truncate(MAX_PROBLEMS);
    (out.into_iter().map(|(_, v)| v).collect(), dropped)
}

/// Projects one `results/<contest>/<task>.json` against the
/// cumulative read `budget`. The per-file cap is checked *before*
/// charging so a file `read_state_file` would refuse cannot consume
/// budget and starve later valid results; a file that is admitted
/// but fails to decode still consumed I/O and stays charged.
fn project_result_file(
    contest_id: &str,
    task_id: &str,
    path: &std::path::Path,
    budget: &mut u64,
    skipped: &mut usize,
) -> Option<(u64, Value)> {
    let file_len = fs::metadata(path).map_or(u64::MAX, |m| m.len());
    if file_len > MAX_STATE_FILE_BYTES || file_len > *budget {
        *skipped += 1;
        return None;
    }
    *budget = budget.saturating_sub(file_len);
    let Some(text) = read_state_file(path) else {
        *skipped += 1;
        return None;
    };
    let Ok(results) = crate::json::from_str::<ProblemResults>(&text) else {
        *skipped += 1;
        return None;
    };
    Some((
        results.updated_at_ms,
        project_problem(contest_id, task_id, &results),
    ))
}

/// Bounded read of one `.atc` state file: regular file, inside the
/// state boundary, size-capped.
fn read_state_file(path: &std::path::Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_STATE_FILE_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

/// Whitelist projection of one `ProblemResults` file. Stdout,
/// expected/actual data, reproduction commands, and raw route text
/// stay server-side.
fn project_problem(contest: &str, task: &str, results: &ProblemResults) -> Value {
    let test = results.test.as_ref().map(|t| {
        json!({
            "all_pass": t.all_pass,
            "updated_at_ms": t.updated_at_ms,
            "cases": t.cases.iter().take(MAX_CASES).map(|c| json!({
                "case": c.case,
                "verdict": verdict_token(&c.verdict),
                "pass": c.pass,
                "elapsed_ms": c.elapsed_ms,
            })).collect::<Vec<_>>(),
        })
    });
    // `submits` is oldest-first; keep the newest MAX_SUBMITS so the
    // response stays bounded and shows current history.
    let submits: Vec<Value> = results
        .submits
        .iter()
        .rev()
        .take(MAX_SUBMITS)
        .filter_map(|s| {
            let id = submission_id_opt(Some(&s.submission_id))?;
            Some(json!({
                "submission_id": id,
                "verdict": verdict_token(&s.verdict),
                "exec_ms": s.exec_ms,
                "route": route_kind(Some(&s.route)),
                "language": language_token(&s.language),
                "url": atcoder_url(&s.url),
                "elapsed_ms": s.elapsed_ms,
                "at_ms": s.at_ms,
            }))
        })
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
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

// --- validators / classifiers -------------------------------------------
//
// Everything below converts stored free text into typed, bounded
// values. Anything unrecognized degrades to a safe constant — never
// to the raw string.

/// `contest`/`task` path-safe id token.
fn id_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `contest/task` problem key, or `None` when either side is not a
/// safe id (prevents path-ish or oversized keys reaching consumers).
fn problem_key_opt(key: Option<&str>) -> Value {
    let Some(key) = key else {
        return Value::Null;
    };
    let Some((contest, task)) = key.split_once('/') else {
        return Value::Null;
    };
    if id_token(contest) && id_token(task) {
        Value::String(format!("{contest}/{task}"))
    } else {
        Value::Null
    }
}

/// Activity kind restricted to the known command set.
fn kind_token(kind: &str) -> &'static str {
    match kind {
        "test" => "test",
        "submit" => "submit",
        "join" => "join",
        "get" => "get",
        "login" => "login",
        "doctor" => "doctor",
        _ => "unknown",
    }
}

/// Job origin restricted to known sources.
fn source_token(source: &str) -> &'static str {
    match source {
        "cli" => "cli",
        "tui" => "tui",
        _ => "unknown",
    }
}

/// Coarse progress stage derived from the free-text phase. The raw
/// phase is never emitted; consumers get this enum plus `progress`.
fn stage_of(phase: &str) -> &'static str {
    let p = phase.to_ascii_lowercase();
    if p.contains("building") {
        "building"
    } else if p.contains("running cases") {
        "running_cases"
    } else if p.contains("waiting for turnstile") || p.contains("waiting for sign-in") {
        "waiting_auth"
    } else if p.contains("judging")
        || p.contains("checking judge")
        || p.contains("submission status")
    {
        "judging"
    } else if p.contains("locating submission")
        || p.contains("posting submission")
        || p.contains("fetching submissions")
    {
        "submitting"
    } else if p.contains("fetching") {
        "fetching"
    } else if p.contains("preparing") || p.contains("skipping") {
        "preparing"
    } else if p == "starting" {
        "starting"
    } else {
        "working"
    }
}

/// Structured progress for `running cases N/M` phases.
fn progress_of(phase: &str) -> Value {
    let p = phase.to_ascii_lowercase();
    if let Some(rest) = p.strip_prefix("running cases ") {
        if let Some((done, total)) = rest.split_once('/') {
            if let (Ok(done), Ok(total)) = (done.trim().parse::<u64>(), total.trim().parse::<u64>())
            {
                if total > 0 {
                    return json!({ "done": done, "total": total });
                }
            }
        }
    }
    Value::Null
}

/// Submission route collapsed to an enum — the raw description is
/// free text and stays server-side.
fn route_kind(route: Option<&str>) -> Value {
    match route {
        None => Value::Null,
        Some(r) if r.contains("Turnstile") => Value::String("extension_turnstile".to_owned()),
        Some(r) if r.contains("direct POST") => Value::String("direct_post".to_owned()),
        Some(_) => Value::String("other".to_owned()),
    }
}

/// Language display name restricted to the charset real `AtCoder`
/// names use (`C++ (GCC 12.2)`, `Python (PyPy 3.10-v7.3.15)`,
/// `F# (GHC 9.4.7)`): ASCII letters/digits plus `space()+-.#,`.
/// Underscores and everything else are rejected — hostile strings
/// degrade to `null` rather than passing through `bounded_text`.
fn language_token(name: &str) -> Value {
    let ok = !name.is_empty()
        && name.chars().count() <= 48
        && name.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, ' ' | '(' | ')' | '+' | '-' | '.' | ',' | '#')
        });
    if ok {
        Value::String(name.to_owned())
    } else {
        Value::Null
    }
}

/// Verdict token restricted to judge-style labels (`AC`, `WJ`,
/// `12/25`, …); anything else becomes `UNKNOWN`.
fn verdict_token(verdict: &str) -> String {
    let ok = !verdict.is_empty()
        && verdict.len() <= 16
        && verdict
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'|' || b == b'/');
    if ok {
        verdict.to_owned()
    } else {
        "UNKNOWN".to_owned()
    }
}

/// Submission id restricted to digits.
fn submission_id_opt(id: Option<&str>) -> Option<String> {
    let id = id?;
    if !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit()) {
        Some(id.to_owned())
    } else {
        None
    }
}

/// `AtCoder` submission-page URL or `null` — anything else is dropped.
fn atcoder_url(url: &str) -> Value {
    if url.len() <= 200 && url.starts_with("https://atcoder.jp/") {
        Value::String(url.to_owned())
    } else {
        Value::Null
    }
}

/// Truncate to `max_chars` chars and strip control characters —
/// applied to the few bounded display strings that remain.
fn bounded_text(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}

#[cfg(test)]
mod tests;
