//! Per-problem result persistence under `.atc/results/<contest>/<task>.json`.
//!
//! Written by the shared command cores (`atc test`, `atc submit`) and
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

mod provenance;
use provenance::TestProvenance;
pub(crate) use provenance::{TestAttempt, TestStatus, submission_test_status};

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
    /// Case filename and the text supplied to stdin for this run.
    #[serde(default)]
    pub input_file: String,
    #[serde(default)]
    pub input: Option<String>,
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

/// Latest `atc test` outcome for one problem.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct TestResultFile {
    /// Every case passed.
    pub all_pass: bool,
    /// Per-case rows.
    pub cases: Vec<CaseResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) provenance: Option<TestProvenance>,
    /// Write time, unix ms.
    #[serde(default)]
    pub updated_at_ms: u64,
}

/// One `atc submit` record in the per-problem history.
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

/// `.atc/results/<contest>/<task>.json` content.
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
    let path = project.result_file(contest, task);
    project.check_state_path(&path).ok()?;
    let text = fs::read_to_string(path).ok()?;
    crate::json::from_str(&text).ok()
}

/// Persists the latest test cases, grouped per problem. Merges into
/// any existing results file so submit history is preserved.
///
/// The whole read-modify-write runs under the workspace lock:
/// `atomic_write` prevents torn files but not lost updates, and a
/// concurrent `atc submit`/`atc test` finishing at the same time would
/// otherwise overwrite this record with a stale copy.
///
/// # Errors
///
/// Lock acquisition, serialization, or write failures.
pub(crate) fn record_test(
    project: &WorkspaceRoot,
    cases: &[CaseReport],
    attempts: &[TestAttempt],
) -> Result<()> {
    let mut by_key: BTreeMap<String, Vec<&CaseReport>> = BTreeMap::new();
    for case in cases {
        by_key.entry(case.problem.key()).or_default().push(case);
    }
    let _lock = crate::state::lock_state(project)?;
    for attempt in attempts {
        let problem = &attempt.problem;
        let key = problem.key();
        let mut results = read_results(project, problem.contest(), problem.task())
            .filter(|result| result.problem == key)
            .unwrap_or_else(|| ProblemResults {
                problem: key.clone(),
                ..ProblemResults::default()
            });
        let cases = by_key.remove(&key).unwrap_or_default();
        let Some(provenance) = attempt.finish(&cases, results.test.as_ref()) else {
            continue;
        };
        let cases = cases
            .into_iter()
            .map(|case| CaseResult {
                case: case.case,
                verdict: case.verdict.label().to_owned(),
                pass: case.pass,
                elapsed_ms: case.elapsed_ms,
                exit_code: case.exit_code,
                status: case.status.to_owned(),
                cmd: case.cmd.clone(),
                input_file: case.input_file.clone(),
                input: case.input.clone(),
                expected: case.expected.clone(),
                actual: case.actual.clone(),
                stderr: case.stderr.clone(),
            })
            .collect();
        results.test = Some(TestResultFile {
            all_pass: provenance.complete_pass(),
            cases,
            provenance: Some(provenance),
            updated_at_ms: now_ms(),
        });
        results.updated_at_ms = now_ms();
        write_results(project, problem.contest(), problem.task(), &results)?;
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
mod tests;
