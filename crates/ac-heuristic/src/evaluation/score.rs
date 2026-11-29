//! Score-report parsing and job-outcome classification (spike #11 §3,
//! §8.2, §9).
//!
//! Official tools emit `Score = <i64>` — stdout for `vis`/`score`, stderr
//! for `tester`. The value may be negative and `0` does not imply invalid
//! output, so [`parse_score_report`] keeps the score and the surrounding
//! diagnostic lines separate; [`classify_job`] maps job-manager states to
//! coarse [`TrialFailure`] classes with the raw detail preserved.

use std::path::Path;

use ac_services::jobs::{JobRecord, JobState};

use crate::score::Score;
use crate::trial::TrialFailure;

/// How much of a job log tail is scanned for the score line and
/// diagnostics. Official tools print `Score =` at the end of their
/// output, so a bounded tail is sufficient and keeps huge transcripts
/// cheap to inspect.
///
/// Only the unix evaluation runner consumes this today (ADR-0006).
#[cfg_attr(not(unix), allow(dead_code))]
pub const LOG_TAIL_BYTES: usize = 256 * 1024;

/// Maximum diagnostic lines kept per report.
const MAX_DIAGNOSTICS: usize = 20;

/// Parsed `Score =` output of an official tool.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScoreReport {
    /// Last `Score = <i64>` value found, when present.
    pub score: Option<Score>,
    /// Non-empty lines that are not the score line — the official error
    /// or warning text, kept raw (contest-specific wording, spike #11
    /// §8.2). Capped at [`MAX_DIAGNOSTICS`] entries.
    pub diagnostics: Vec<String>,
}

impl ScoreReport {
    /// Returns `true` when the report carries diagnostic output alongside
    /// (or instead of) a score — the local proxy for "the official tool
    /// reported a problem" until level-B adapters exist (spike #11 §9).
    #[must_use]
    pub fn has_diagnostics(&self) -> bool {
        !self.diagnostics.is_empty()
    }
}

/// Parses tool output text into a [`ScoreReport`].
///
/// The **last** well-formed `Score = <int>` line wins (tools may print
/// intermediate values); every other non-empty line is kept as a
/// diagnostic, trimmed and capped.
#[must_use]
pub fn parse_score_report(text: &str) -> ScoreReport {
    let mut report = ScoreReport::default();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(value) = parse_score_line(line) {
            report.score = Some(Score::new(value));
        } else if report.diagnostics.len() < MAX_DIAGNOSTICS {
            report.diagnostics.push(line.to_owned());
        }
    }
    // Older tools (e.g. ahc001's `vis`) print the bare score integer
    // instead of `Score = N` (verified against the real archive, see
    // docs/verification/ahc-real-archive.md). Accept the whole trimmed
    // output being a single integer as a score report; anything richer
    // stays diagnostics-only.
    if report.score.is_none() {
        let trimmed = text.trim();
        if !trimmed.is_empty() && !trimmed.contains(char::is_whitespace) {
            if let Ok(value) = trimmed.parse::<i64>() {
                report.score = Some(Score::new(value));
                report.diagnostics.clear();
            }
        }
    }
    report
}

/// Parses one line of the form `Score = <i64>` (whitespace tolerant).
/// Returns `None` for anything else, including `Score =` followed by
/// non-numeric text.
fn parse_score_line(line: &str) -> Option<i64> {
    let rest = line.strip_prefix("Score")?.trim_start();
    let rest = rest.strip_prefix('=')?.trim();
    // The whole remainder must be a single integer literal.
    if rest.is_empty() || rest.contains(char::is_whitespace) {
        return None;
    }
    rest.parse::<i64>().ok()
}

/// Which side of the evaluation contract a job plays; decides how
/// abnormal exits classify.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvalRole {
    /// The solver invocation itself (batch solver, or `tester` driving an
    /// interactive solver). Nonzero exits and signals mean the *solution*
    /// died → [`TrialFailure::RuntimeError`]; output-limit kills mean the
    /// solution produced too much → [`TrialFailure::InvalidOutput`].
    Solver,
    /// An official tool (`gen`, `vis`, `score`). Failures are harness or
    /// tool problems → [`TrialFailure::ToolError`].
    Tool,
}

/// Coarse outcome of a finished job for trial classification.
#[derive(Clone, Debug, PartialEq)]
pub enum JobOutcome {
    /// Process exited cleanly; proceed to score parsing.
    Success,
    /// Cancellation was requested; the trial is `Cancelled`, not failed.
    Cancelled,
    /// The job failed; carries the coarse class and raw detail.
    Failed {
        /// Coarse failure classification.
        failure: TrialFailure,
        /// Raw job error / exit description.
        detail: String,
    },
}

/// Classifies a terminal [`JobRecord`] for trial recording.
///
/// Timeout detection relies on the runner's `timed out` error text —
/// the job layer does not expose the stop reason structurally. `Lost`
/// (unverifiable after restart) maps to [`TrialFailure::Lost`].
#[must_use]
pub fn classify_job(record: &JobRecord, role: EvalRole) -> JobOutcome {
    match record.state {
        JobState::Succeeded => JobOutcome::Success,
        JobState::Cancelled => JobOutcome::Cancelled,
        JobState::Lost => JobOutcome::Failed {
            failure: TrialFailure::Lost,
            detail: record
                .error
                .clone()
                .unwrap_or_else(|| "job lost after restart".to_owned()),
        },
        _ => {
            let detail = record
                .error
                .clone()
                .unwrap_or_else(|| format!("job ended in state {:?}", record.state));
            let failure = if detail.contains("timed out") {
                // A tool-side timeout is still a harness problem, not a
                // contest TLE — only solver-role timeouts are TimeLimit.
                if role == EvalRole::Solver {
                    TrialFailure::TimeLimit
                } else {
                    TrialFailure::ToolError
                }
            } else if detail.contains("output limit") {
                if role == EvalRole::Solver {
                    TrialFailure::InvalidOutput
                } else {
                    TrialFailure::ToolError
                }
            } else if record
                .exit
                .is_none_or(|exit| exit.signal.is_some() || exit.code.is_some_and(|code| code != 0))
            {
                // Nonzero exit/signal on the solver side means the
                // solution crashed; on the tool side it means the tool
                // failed. Spawn/io errors (no exit at all) are tool
                // errors either way.
                match role {
                    EvalRole::Solver if record.exit.is_some() => TrialFailure::RuntimeError,
                    _ => TrialFailure::ToolError,
                }
            } else {
                TrialFailure::ToolError
            };
            JobOutcome::Failed { failure, detail }
        }
    }
}

/// Reads at most the last [`LOG_TAIL_BYTES`] of `path` as lossy UTF-8.
/// Missing/unreadable files yield an empty string — callers treat empty
/// tool output as "no score reported".
#[must_use]
pub fn log_tail(path: &Path, max_bytes: usize) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    let start = bytes.len().saturating_sub(max_bytes);
    // Back off to a UTF-8 char boundary so lossy conversion stays clean.
    let mut start = start;
    while start < bytes.len() && (bytes[start] & 0b1100_0000) == 0b1000_0000 {
        start += 1;
    }
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_services::jobs::{JobExit, JobId, JobProgress, JobResourceUsage};
    use std::path::PathBuf;
    use std::time::SystemTime;

    fn record(state: JobState, error: Option<&str>) -> JobRecord {
        JobRecord {
            id: JobId::new("j-1"),
            spec: ac_services::jobs::JobSpec::new("prog"),
            state,
            pid: None,
            process_start_time: None,
            log_dir: PathBuf::from("/tmp"),
            created_at: SystemTime::UNIX_EPOCH,
            started_at: None,
            finished_at: None,
            exit: None,
            resources: None,
            progress: JobProgress::default(),
            cancel_requested: false,
            error: error.map(str::to_owned),
        }
    }

    #[test]
    fn score_line_parses_signed_integers() {
        let report = parse_score_report("noise\nScore = -42\nmore\nScore = 7\n");
        assert_eq!(report.score, Some(Score::new(7)));
        assert_eq!(report.diagnostics, vec!["noise", "more"]);
    }

    #[test]
    fn score_line_rejects_non_numeric() {
        let report = parse_score_report("Score = abc\nScore = \nScore=12x\n");
        assert_eq!(report.score, None);
        assert_eq!(report.diagnostics.len(), 3);
    }

    #[test]
    fn bare_integer_output_parses_as_score() {
        // ahc001's `vis` prints the score as a bare integer (real
        // archive verified, docs/verification/ahc-real-archive.md).
        let report = parse_score_report("12345\n");
        assert_eq!(report.score, Some(Score::new(12345)));
        assert!(!report.has_diagnostics());
        // Negative bare scores parse too.
        let report = parse_score_report("-7\n");
        assert_eq!(report.score, Some(Score::new(-7)));
        // Multi-line output is not a bare score.
        let report = parse_score_report("note\n42\n");
        assert_eq!(report.score, None);
        assert_eq!(report.diagnostics, vec!["note", "42"]);
    }

    #[test]
    fn clean_report_has_no_diagnostics() {
        let report = parse_score_report("Score = 0\n");
        assert_eq!(report.score, Some(Score::new(0)));
        assert!(!report.has_diagnostics());
    }

    #[test]
    fn classify_maps_states() {
        assert_eq!(
            classify_job(&record(JobState::Succeeded, None), EvalRole::Solver),
            JobOutcome::Success
        );
        assert_eq!(
            classify_job(&record(JobState::Cancelled, None), EvalRole::Solver),
            JobOutcome::Cancelled
        );
        let lost = classify_job(&record(JobState::Lost, Some("gone")), EvalRole::Solver);
        assert!(matches!(
            lost,
            JobOutcome::Failed {
                failure: TrialFailure::Lost,
                ..
            }
        ));

        let timeout = classify_job(
            &record(JobState::Failed, Some("timed out after 5s")),
            EvalRole::Solver,
        );
        assert!(matches!(
            timeout,
            JobOutcome::Failed {
                failure: TrialFailure::TimeLimit,
                ..
            }
        ));
        // Tool-side timeouts are tool errors, not contest TLE.
        let tool_timeout = classify_job(
            &record(JobState::Failed, Some("timed out after 5s")),
            EvalRole::Tool,
        );
        assert!(matches!(
            tool_timeout,
            JobOutcome::Failed {
                failure: TrialFailure::ToolError,
                ..
            }
        ));

        let mut crashed = record(JobState::Failed, Some("process exited with code 1"));
        crashed.exit = Some(JobExit {
            code: Some(1),
            signal: None,
        });
        crashed.resources = Some(JobResourceUsage::default());
        let outcome = classify_job(&crashed, EvalRole::Solver);
        assert!(matches!(
            outcome,
            JobOutcome::Failed {
                failure: TrialFailure::RuntimeError,
                ..
            }
        ));
        let tool_crash = classify_job(&crashed, EvalRole::Tool);
        assert!(matches!(
            tool_crash,
            JobOutcome::Failed {
                failure: TrialFailure::ToolError,
                ..
            }
        ));
    }
}
