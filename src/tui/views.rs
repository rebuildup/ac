//! Per-problem view data cached by the TUI: statement text, last test
//! report, submission history. Pure data — built from the shared
//! `commands::*` report types, rendered by `render.rs`.

use crate::commands::test::TestReport;
use crate::commands::test::engine::{self, CaseReport, DiffLine, Verdict};

/// Stderr lines kept for the first-failure detail.
const FAILURE_STDERR_CAP: usize = 10;

/// Per-case row in the Test pane.
#[derive(Clone, Debug)]
pub struct CaseView {
    /// Problem slug.
    pub slug: String,
    /// 1-based case index.
    pub case: usize,
    /// Verdict label (`PASS`, `WA`, `RE`, `TLE`).
    pub verdict: String,
    /// Wall-clock milliseconds.
    pub elapsed_ms: u64,
    /// Extra note (`(exit 101)`).
    pub note: String,
}

/// First-failure detail for the Test pane.
#[derive(Clone, Debug)]
pub struct FailureView {
    /// Reproduction command.
    pub cmd: String,
    /// Captured stderr lines (capped).
    pub stderr: Vec<String>,
    /// Expected/actual diff lines.
    pub diff: Vec<DiffLine>,
}

/// Latest test run for one problem.
#[derive(Clone, Debug)]
pub struct TestView {
    /// All cases passed.
    pub all_pass: bool,
    /// Per-case rows.
    pub cases: Vec<CaseView>,
    /// First failing case detail.
    pub failure: Option<FailureView>,
}

/// One submission record in the Submit pane history.
#[derive(Clone, Debug)]
pub struct SubmitView {
    /// Submission route description.
    pub route: String,
    /// Judge verdict (`AC`, `WJ`, …).
    pub verdict: String,
    /// Execution time in ms when reported.
    pub exec_ms: Option<u64>,
    /// Language used.
    pub language: String,
    /// Submission URL.
    pub url: String,
    /// Formatted total elapsed.
    pub elapsed: String,
}

/// Per-problem cached view data.
#[derive(Default)]
pub struct ProblemView {
    /// `cases/<slug>/problem.md` contents (loaded lazily).
    pub statement: Option<String>,
    /// Latest test run.
    pub test: Option<TestView>,
    /// Submission history, newest last (capped).
    pub submits: Vec<SubmitView>,
}

/// Builds the Test-pane view from a finished [`TestReport`].
pub fn test_view(report: &TestReport) -> TestView {
    TestView {
        all_pass: report.all_pass,
        cases: report.cases.iter().map(case_view).collect(),
        failure: report.cases.iter().find(|c| !c.pass).map(|c| FailureView {
            cmd: c.cmd.clone(),
            stderr: c
                .stderr
                .lines()
                .take(FAILURE_STDERR_CAP)
                .map(str::to_owned)
                .collect(),
            diff: engine::diff(&c.expected, &c.actual),
        }),
    }
}

fn case_view(c: &CaseReport) -> CaseView {
    CaseView {
        slug: c.slug.clone(),
        case: c.case,
        verdict: c.verdict.label().to_owned(),
        elapsed_ms: c.elapsed_ms,
        note: match c.verdict {
            Verdict::Re => format!(" (exit {})", c.exit_code.unwrap_or(-1)),
            _ => String::new(),
        },
    }
}
