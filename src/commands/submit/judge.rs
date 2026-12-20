//! Submission discovery and judge polling for `ac submit`.
//!
//! Split from `mod.rs` to keep both files under the 500-line cap.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::atcoder;
use crate::error::{AppError, Result};
use crate::http::Client;
use crate::parse::submit::{StatusClass, SubmissionRow};
use crate::state::ProblemEntry;

/// Consecutive `status/json` fetch failures tolerated inside the
/// judge-wait window before giving up. Session expiry (`usage`
/// errors) still aborts immediately.
const STATUS_FETCH_FAILURES: u32 = 5;

/// Fetches `submissions/me` ids with a small retry budget. Called
/// before the submit POST; a persistent failure aborts the submit so
/// the new submission never goes untracked.
pub(super) fn snapshot_submissions(client: &Client, contest: &str) -> Result<HashSet<String>> {
    let mut last_err = None;
    for _ in 0..3 {
        match atcoder::my_submissions(client, contest) {
            Ok(rows) => return Ok(rows.into_iter().map(|r| r.submission_id).collect()),
            Err(err) => last_err = Some(err),
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(last_err.unwrap_or_else(|| AppError::env("submissions snapshot failed")))
}

/// Picks the submission created by this POST from `submissions/me`
/// rows: only ids absent from the pre-POST `before` snapshot can be
/// ours. Same-task rows win; a row whose task link failed to parse
/// is accepted as a fallback since it is still provably new.
fn pick_new_submission<'a>(
    rows: &'a [SubmissionRow],
    before: &HashSet<String>,
    task: &str,
) -> Option<&'a str> {
    let mut untyped = None;
    for row in rows {
        if before.contains(&row.submission_id) {
            continue;
        }
        match row.task.as_deref() {
            Some(t) if t == task => return Some(row.submission_id.as_str()),
            None if untyped.is_none() => untyped = Some(row.submission_id.as_str()),
            _ => {}
        }
    }
    untyped
}

/// Finds the submission id created by this POST among `submissions/me`
/// rows, retrying transient fetch failures inside the poll window.
pub(super) fn discover_submission(
    client: &Client,
    entry: &ProblemEntry,
    before: &HashSet<String>,
) -> Result<String> {
    for _ in 0..10 {
        let Ok(rows) = atcoder::my_submissions(client, &entry.contest) else {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        };
        if let Some(id) = pick_new_submission(&rows, before, &entry.task) {
            return Ok(id.to_owned());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Err(AppError::env(
        "submission accepted but the new submission id was not found; check submissions/me",
    ))
}

/// Polls `status/json` until a terminal verdict or timeout. Returns
/// the verdict code and the execution time in ms when reported.
///
/// Transient fetch failures (`env` errors: transport, HTTP, parse)
/// are retried within the deadline — a single blip during a
/// multi-minute judge wait must not lose an already-accepted
/// submission. User-fixable errors (expired session) and persistent
/// failures abort with the submission URL so the verdict stays
/// reachable.
pub(super) fn poll_verdict(
    client: &Client,
    contest: &str,
    submission_id: &str,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<(String, Option<u64>)> {
    let started = Instant::now();
    let deadline = started + super::POLL_TIMEOUT;
    let mut interval = Duration::from_secs(2);
    let mut failures = 0u32;
    loop {
        let snapshot = match atcoder::submission_status(
            client,
            contest,
            &[submission_id.to_owned()],
        ) {
            Ok(snapshot) => {
                failures = 0;
                snapshot
            }
            Err(err) => {
                if err.code() != 2 {
                    return Err(err);
                }
                failures += 1;
                if failures > STATUS_FETCH_FAILURES || Instant::now() >= deadline {
                    return Err(AppError::env(format!(
                        "lost contact with the judge for submission {submission_id} ({err}); check https://atcoder.jp/contests/{contest}/submissions/{submission_id}"
                    )));
                }
                phase("submission status fetch failed; retrying");
                std::thread::sleep(interval);
                continue;
            }
        };
        if let Some(ms) = snapshot.interval_ms {
            interval = Duration::from_millis(ms.max(500));
        }
        for entry in &snapshot.entries {
            match &entry.class {
                StatusClass::Final(code) => {
                    return Ok((code.clone(), exec_time_ms(entry.detail.as_deref())));
                }
                StatusClass::Judging => {
                    phase("judging WJ");
                }
                StatusClass::Unknown => {
                    phase("checking judge status");
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(verdict_timeout_error(contest, submission_id));
        }
        std::thread::sleep(interval);
    }
}

/// Timeout error naming the submission so its verdict stays
/// reachable on `AtCoder`.
fn verdict_timeout_error(contest: &str, submission_id: &str) -> AppError {
    AppError::env(format!(
        "judge result timed out for submission {submission_id}; check https://atcoder.jp/contests/{contest}/submissions/{submission_id}"
    ))
}

/// Extracts `N` from a `"N ms …"` detail payload.
fn exec_time_ms(detail: Option<&str>) -> Option<u64> {
    let detail = detail?;
    let (num, _) = detail.split_once(" ms")?;
    num.trim().parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, task: Option<&str>) -> SubmissionRow {
        SubmissionRow {
            submission_id: id.to_owned(),
            task: task.map(str::to_owned),
        }
    }

    #[test]
    fn pick_new_submission_rejects_preexisting_same_task_row() {
        // Regression for #666: the old fallback returned the newest
        // same-task row even when it was already in `before`, so an
        // unreflected POST reported the previous submission's verdict.
        let rows = vec![row("100", Some("abc351_a")), row("99", Some("abc351_a"))];
        let before: HashSet<String> = ["100".to_owned(), "99".to_owned()].into_iter().collect();
        assert_eq!(pick_new_submission(&rows, &before, "abc351_a"), None);
    }

    #[test]
    fn pick_new_submission_prefers_same_task_new_row() {
        let rows = vec![row("101", Some("abc351_b")), row("100", Some("abc351_a"))];
        let before: HashSet<String> = ["99".to_owned()].into_iter().collect();
        assert_eq!(pick_new_submission(&rows, &before, "abc351_a"), Some("100"));
    }

    #[test]
    fn pick_new_submission_accepts_untyped_new_row() {
        let rows = vec![row("101", None)];
        let before = HashSet::new();
        assert_eq!(pick_new_submission(&rows, &before, "abc351_a"), Some("101"));
    }

    #[test]
    fn pick_new_submission_ignores_other_task_rows() {
        let rows = vec![row("101", Some("abc351_b"))];
        let before = HashSet::new();
        assert_eq!(pick_new_submission(&rows, &before, "abc351_a"), None);
    }
}
