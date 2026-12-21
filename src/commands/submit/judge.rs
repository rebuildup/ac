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

/// Outcome of matching `submissions/me` rows against the pre-POST
/// baseline for one task.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SubmissionPick {
    /// Exactly one provable new submission id.
    Found(String),
    /// No new same-task row observed yet; keep polling.
    Pending,
    /// New same-task rows exist but none is provably ours.
    Ambiguous,
}

/// Picks the submission created by this POST from `submissions/me`
/// rows: only ids absent from the pre-POST `before` snapshot AND
/// linked to `task` can be ours — task-unknown rows and list order
/// are never evidence (#768).
///
/// A single new same-task row is accepted: with the per-task submit
/// lock, ac-originated interleaving is excluded and an external
/// same-task submit in the window cannot be fully ruled out.
/// Multiple candidates are narrowed by official row metadata
/// (language, then code size); anything still unproven is
/// [`SubmissionPick::Ambiguous`] — never a guess.
fn pick_new_submission(
    rows: &[SubmissionRow],
    before: &HashSet<String>,
    task: &str,
    language: &str,
    source_len: usize,
) -> SubmissionPick {
    let candidates: Vec<&SubmissionRow> = rows
        .iter()
        .filter(|row| !before.contains(&row.submission_id) && row.task.as_deref() == Some(task))
        .collect();
    let [only] = candidates.as_slice() else {
        if candidates.is_empty() {
            return SubmissionPick::Pending;
        }
        return narrow_candidates(&candidates, language, source_len);
    };
    SubmissionPick::Found(only.submission_id.clone())
}

/// Disambiguates multiple new same-task rows by official metadata.
/// A candidate stays consistent while every metadata cell it carries
/// matches what this POST sent (language key, exact code size);
/// missing cells are wildcards, contradictory cells eliminate the
/// row. Exactly one consistent row is provable; zero or several is
/// [`SubmissionPick::Ambiguous`] — never a guess.
fn narrow_candidates(
    candidates: &[&SubmissionRow],
    language: &str,
    source_len: usize,
) -> SubmissionPick {
    let wanted_lang = lang_key(language);
    let wanted_size = u64::try_from(source_len).ok();
    let consistent: Vec<&&SubmissionRow> = candidates
        .iter()
        .filter(|row| {
            row.language
                .as_deref()
                .is_none_or(|lang| lang_key(lang) == wanted_lang)
                && row.code_size.is_none_or(|size| Some(size) == wanted_size)
        })
        .collect();
    match consistent.as_slice() {
        [only] => SubmissionPick::Found(only.submission_id.clone()),
        _ => SubmissionPick::Ambiguous,
    }
}

/// Comparison key for a language display name: lowercase, ASCII
/// parenthesized tags stripped, whitespace collapsed. `Rust
/// (1.85.0)` and `Rust` compare equal; `C` and `C++` do not.
fn lang_key(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut depth = 0u32;
    for c in value.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c.to_ascii_lowercase()),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Official `submissions/me` URL for manual verification when the
/// new submission id cannot be proven.
pub(super) fn submissions_url(contest: &str) -> String {
    format!("https://atcoder.jp/contests/{contest}/submissions/me")
}

/// Finds the submission id created by this POST among `submissions/me`
/// rows, retrying transient fetch failures inside the poll window.
///
/// An accepted POST whose id stays unproven is an error, never a
/// success report: no result is recorded and nothing is re-POSTed
/// (#768).
pub(super) fn discover_submission(
    client: &Client,
    entry: &ProblemEntry,
    before: &HashSet<String>,
    language: &str,
    source_len: usize,
) -> Result<String> {
    for _ in 0..10 {
        if let Ok(rows) = atcoder::my_submissions(client, &entry.contest) {
            match pick_new_submission(&rows, before, &entry.task, language, source_len) {
                SubmissionPick::Found(id) => return Ok(id),
                SubmissionPick::Ambiguous => {
                    return Err(AppError::env(format!(
                        "submission accepted but multiple new {} submissions make the official id ambiguous; check {} — do not resubmit blindly",
                        entry.task,
                        submissions_url(&entry.contest)
                    )));
                }
                SubmissionPick::Pending => {}
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Err(AppError::env(format!(
        "submission accepted but the new submission id was not found; check {}",
        submissions_url(&entry.contest)
    )))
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

    const LANG: &str = "Rust (1.85.0)";
    const SIZE: usize = 4321;

    fn row(id: &str, task: Option<&str>) -> SubmissionRow {
        SubmissionRow {
            submission_id: id.to_owned(),
            task: task.map(str::to_owned),
            language: None,
            code_size: None,
        }
    }

    fn rich_row(id: &str, task: &str, language: &str, size: u64) -> SubmissionRow {
        SubmissionRow {
            submission_id: id.to_owned(),
            task: Some(task.to_owned()),
            language: Some(language.to_owned()),
            code_size: Some(size),
        }
    }

    fn before(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn pick_rejects_preexisting_same_task_row() {
        // Regression for #666: an unreflected POST must not report
        // the previous submission's verdict.
        let rows = vec![row("100", Some("abc351_a")), row("99", Some("abc351_a"))];
        assert_eq!(
            pick_new_submission(&rows, &before(&["100", "99"]), "abc351_a", LANG, SIZE),
            SubmissionPick::Pending
        );
    }

    #[test]
    fn pick_finds_single_new_same_task_row() {
        let rows = vec![row("101", Some("abc351_b")), row("100", Some("abc351_a"))];
        assert_eq!(
            pick_new_submission(&rows, &before(&["99"]), "abc351_a", LANG, SIZE),
            SubmissionPick::Found("100".to_owned())
        );
    }

    #[test]
    fn pick_ignores_task_unknown_and_other_task_rows() {
        // Task-unknown rows and list order are never evidence (#768).
        let rows = vec![row("101", None), row("100", Some("abc351_b"))];
        assert_eq!(
            pick_new_submission(&rows, &HashSet::new(), "abc351_a", LANG, SIZE),
            SubmissionPick::Pending
        );
    }

    #[test]
    fn pick_narrows_multiple_new_rows_by_language() {
        // Concurrent same-task submits (e.g. browser + ac): the row
        // whose language matches the submitted one is provable.
        let rows = vec![
            rich_row("102", "abc351_a", "C++", 100),
            rich_row("101", "abc351_a", "Rust", SIZE as u64),
        ];
        assert_eq!(
            pick_new_submission(&rows, &HashSet::new(), "abc351_a", LANG, SIZE),
            SubmissionPick::Found("101".to_owned())
        );
    }

    #[test]
    fn pick_narrows_by_code_size_when_language_is_ambiguous() {
        let rows = vec![
            rich_row("102", "abc351_a", "Rust", 111),
            rich_row("101", "abc351_a", "Rust", SIZE as u64),
        ];
        assert_eq!(
            pick_new_submission(&rows, &HashSet::new(), "abc351_a", LANG, SIZE),
            SubmissionPick::Found("101".to_owned())
        );
    }

    #[test]
    fn pick_is_ambiguous_when_metadata_cannot_separate() {
        // Same task, same language, same size — nothing proves which
        // row is ours.
        let rows = vec![
            rich_row("102", "abc351_a", "Rust", SIZE as u64),
            rich_row("101", "abc351_a", "Rust", SIZE as u64),
        ];
        assert_eq!(
            pick_new_submission(&rows, &HashSet::new(), "abc351_a", LANG, SIZE),
            SubmissionPick::Ambiguous
        );
    }

    #[test]
    fn pick_is_ambiguous_on_conflicting_metadata() {
        // Language says 101, size says 102 — contradictory evidence
        // fails closed.
        let rows = vec![
            rich_row("102", "abc351_a", "C++", SIZE as u64),
            rich_row("101", "abc351_a", "Rust", 111),
        ];
        assert_eq!(
            pick_new_submission(&rows, &HashSet::new(), "abc351_a", LANG, SIZE),
            SubmissionPick::Ambiguous
        );
    }

    #[test]
    fn pick_is_ambiguous_when_layout_drops_metadata() {
        // Markup drift: no language/size cells → cannot separate.
        let rows = vec![row("102", Some("abc351_a")), row("101", Some("abc351_a"))];
        assert_eq!(
            pick_new_submission(&rows, &HashSet::new(), "abc351_a", LANG, SIZE),
            SubmissionPick::Ambiguous
        );
    }

    #[test]
    fn delayed_reflection_stays_pending_until_row_appears() {
        // The POST is accepted but the row is not yet visible; later
        // polls see exactly one new same-task row.
        let empty = vec![];
        assert_eq!(
            pick_new_submission(&empty, &HashSet::new(), "abc351_a", LANG, SIZE),
            SubmissionPick::Pending
        );
        let rows = vec![row("100", Some("abc351_a"))];
        assert_eq!(
            pick_new_submission(&rows, &HashSet::new(), "abc351_a", LANG, SIZE),
            SubmissionPick::Found("100".to_owned())
        );
    }

    #[test]
    fn lang_key_ignores_version_tags_but_not_language_families() {
        assert_eq!(lang_key("Rust (1.85.0)"), lang_key("Rust"));
        assert_eq!(lang_key("C++ (GCC 12.2)"), "c++");
        assert_ne!(lang_key("C"), lang_key("C++"));
    }
}
