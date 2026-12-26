//! Case execution engine for `atc test`: cargo build inside each
//! contest package, parallel case runs, verdict evaluation. Shared
//! by the CLI renderer and the TUI worker — no printing happens here;
//! progress goes through `phase`.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::error::{AppError, Result, io};
use crate::state::WorkspaceRoot;
use crate::workspace::ProblemRef;

use super::SkippedTarget;
use super::build::{BuiltBin, DependencyArtifacts, build_problem};
use super::run::{CaseTiming, run_case};
use super::{cases, report};

pub(crate) use super::diff::diff;
pub(crate) use super::report::CaseReport;

/// One sample-case job: which binary, which input/expected pair.
pub(crate) struct CaseJob {
    /// The problem under test.
    pub problem: ProblemRef,
    /// 1-based case index.
    pub case: usize,
    /// Built solution binary.
    pub exe: PathBuf,
    /// `.in` file.
    pub input: PathBuf,
    /// Expected output captured before execution.
    pub expected: String,
}

/// Raw outcome of executing one case (before comparing outputs).
pub(crate) struct CaseRun {
    pub input_digest: ring::digest::Digest,
    /// `true` when the timeout killed the process.
    pub timed_out: bool,
    /// Process exit code when it exited on its own.
    pub exit_code: Option<i32>,
    /// Input sent to the child, captured at execution time.
    pub input: String,
    /// Captured stdout.
    pub stdout: String,
    /// Captured stderr.
    pub stderr: String,
    /// Wall-clock run time.
    pub elapsed: Duration,
    /// Case process phase measurements.
    pub timing: CaseTiming,
}

impl CaseRun {
    /// `timeout` / `ok` / `error`.
    pub(crate) fn status_label(&self) -> &'static str {
        if self.timed_out {
            "timeout"
        } else if self.exit_code == Some(0) {
            "ok"
        } else {
            "error"
        }
    }
}

/// Display verdict derived from run status + output comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Output matches expected.
    Pass,
    /// Exit 0 but output differs.
    Wa,
    /// Non-zero exit or runtime failure.
    Re,
    /// Killed by the timeout.
    Tle,
    /// Solution failed to compile (multi-target runs only).
    Ce,
}

impl Verdict {
    /// Short label (`PASS`, `WA`, `RE`, `TLE`, `CE`).
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Wa => "WA",
            Self::Re => "RE",
            Self::Tle => "TLE",
            Self::Ce => "CE",
        }
    }
}

/// Wall-clock timings of a test command in milliseconds.
#[derive(Debug, Serialize)]
#[allow(clippy::struct_field_names)] // The JSON fields carry their units.
pub(crate) struct TestTiming {
    build_ms: u64,
    run_ms: u64,
    total_ms: u64,
    first_verdict_ms: Option<u64>,
}

impl std::fmt::Display for TestTiming {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            out,
            "build {} ms · run {} ms · total {} ms",
            self.build_ms, self.run_ms, self.total_ms
        )
    }
}

pub(super) fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

pub(super) struct Progress<'a> {
    pub started: Instant,
    pub phase: &'a (dyn Fn(&str) + Sync),
    pub note: &'a dyn Fn(&str),
    pub started_target: &'a dyn Fn(&ProblemRef, &[cases::CasePair]),
    pub original_timeout: Duration,
    pub finished_target: &'a dyn Fn(&[CaseReport]),
}

#[derive(Debug, Serialize)]
pub(crate) struct DependencyBuild {
    problem: String,
    #[serde(flatten)]
    artifacts: DependencyArtifacts,
    preparation_note: Option<String>,
}

pub(super) struct Execution {
    pub cases: Vec<CaseReport>,
    pub skipped: Vec<SkippedTarget>,
    pub timing: TestTiming,
    pub dependencies: Vec<DependencyBuild>,
}

/// Build and run each target before building the next so a slow
/// unrelated compile cannot hold up the first verdict.
pub(super) fn execute(
    root: &WorkspaceRoot,
    targets: Vec<ProblemRef>,
    only_case: Option<usize>,
    timeout: Duration,
    workers: usize,
    profile: &str,
    progress: &Progress<'_>,
) -> Result<Execution> {
    let phase = progress.phase;
    let multi = targets.len() > 1;
    let (case_sets, skipped) = cases::collect_all_cases(&targets, only_case, multi, phase)?;
    let mut reports = Vec::new();
    let mut dependencies = Vec::new();
    let mut build_time = Duration::ZERO;
    let mut run_time = Duration::ZERO;
    let first_verdict = OnceLock::new();

    for (problem, cases) in case_sets {
        (progress.started_target)(&problem, &cases);
        phase(&format!("building {}", problem.display()));
        let build_started = Instant::now();
        let build = build_problem(root, &problem, profile);
        build_time += build_started.elapsed();
        let mut result = match build {
            Ok(BuiltBin {
                executable,
                lock: _lock,
                dependencies: artifacts,
                preparation_note,
            }) => {
                if let Some(note) = &preparation_note {
                    (progress.note)(&format!("warning: {}: {note}", problem.display()));
                }
                dependencies.push(DependencyBuild {
                    problem: problem.key(),
                    artifacts,
                    preparation_note,
                });
                let jobs = cases
                    .into_iter()
                    .enumerate()
                    .map(|(index, (input, expected))| {
                        Ok(CaseJob {
                            problem: problem.clone(),
                            case: only_case.unwrap_or(index + 1),
                            exe: executable.clone(),
                            input,
                            expected: fs::read_to_string(&expected)
                                .map_err(|e| io(&expected, e))?,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                let run_started = Instant::now();
                let result = run_cases(jobs, timeout, workers, phase, &first_verdict)?;
                run_time += run_started.elapsed();
                result
            }
            Err(err) if multi => {
                first_verdict.get_or_init(Instant::now);
                compile_errors(&problem, cases, only_case, &err)
            }
            Err(err) => return Err(err),
        };
        if progress.original_timeout != Duration::from_secs(30) {
            for row in &mut result {
                row.cmd.push_str(&format!(
                    " --timeout {}",
                    progress.original_timeout.as_secs()
                ));
            }
        }
        (progress.finished_target)(&result);
        reports.extend(result);
    }

    Ok(Execution {
        cases: reports,
        skipped,
        dependencies,
        timing: TestTiming {
            build_ms: millis(build_time),
            run_ms: millis(run_time),
            total_ms: millis(progress.started.elapsed()),
            first_verdict_ms: first_verdict
                .get()
                .map(|first| millis(*first - progress.started)),
        },
    })
}

fn compile_errors(
    problem: &ProblemRef,
    cases: Vec<(PathBuf, PathBuf)>,
    only_case: Option<usize>,
    error: &AppError,
) -> Vec<CaseReport> {
    let detail = error.to_string();
    cases
        .into_iter()
        .enumerate()
        .map(|(index, (input, expected))| {
            let case = only_case.unwrap_or(index + 1);
            CaseReport {
                problem: problem.clone(),
                case,
                verdict: Verdict::Ce,
                pass: false,
                status: "error",
                exit_code: None,
                elapsed_ms: 0,
                timing_us: None,
                input_file: report::filename(&input),
                input_digest: None,
                input: None,
                expected: fs::read_to_string(expected).unwrap_or_default(),
                actual: String::new(),
                stderr: detail.clone(),
                cmd: report::rerun(problem, case),
            }
        })
        .collect()
}

/// Runs every job with up to `workers` concurrent processes.
fn run_cases(
    jobs: Vec<CaseJob>,
    timeout: Duration,
    workers: usize,
    phase: &(dyn Fn(&str) + Sync),
    first_verdict: &OnceLock<Instant>,
) -> Result<Vec<CaseReport>> {
    let total = jobs.len();
    let slots: Vec<Mutex<Option<Result<CaseReport>>>> =
        jobs.iter().map(|_| Mutex::new(None)).collect();
    let pending = Mutex::new(jobs.into_iter().enumerate());
    let done = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers.max(1).min(total.max(1)) {
            scope.spawn(|| {
                loop {
                    let Some((index, job)) = pending
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .next()
                    else {
                        break;
                    };
                    phase(&format!(
                        "running {} case {} ({}/{total})",
                        job.problem.display(),
                        job.case,
                        done.load(Ordering::Relaxed) + 1
                    ));
                    let report = evaluate_case(job, timeout);
                    let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if report.is_ok() {
                        first_verdict.get_or_init(Instant::now);
                    }
                    phase(&format!("running cases {finished}/{total}"));
                    *slots[index]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(report);
                }
            });
        }
    });
    slots
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .ok_or_else(|| AppError::env("case runner thread did not run".to_owned()))?
        })
        .collect()
}

fn evaluate_case(job: CaseJob, timeout: Duration) -> Result<CaseReport> {
    let run = run_case(&job.exe, &job.input, timeout)?;
    let verdict = verdict_of(&run, &job.expected, &run.stdout);
    Ok(CaseReport {
        cmd: report::rerun(&job.problem, job.case),
        problem: job.problem,
        case: job.case,
        verdict,
        pass: verdict == Verdict::Pass,
        status: run.status_label(),
        exit_code: run.exit_code,
        elapsed_ms: millis(run.elapsed),
        timing_us: Some(run.timing),
        input_file: report::filename(&job.input),
        input_digest: Some(run.input_digest),
        input: Some(run.input),
        expected: job.expected,
        actual: run.stdout,
        stderr: run.stderr,
    })
}

fn verdict_of(run: &CaseRun, expected: &str, actual: &str) -> Verdict {
    if run.timed_out {
        return Verdict::Tle;
    }
    if run.exit_code != Some(0) {
        return Verdict::Re;
    }
    if normalize(actual) == normalize(expected) {
        Verdict::Pass
    } else {
        Verdict::Wa
    }
}

/// Judge-equivalent normalization: `AtCoder` ignores trailing
/// whitespace at the end of each line and the presence of a final
/// newline, so local verdicts must too — otherwise `atc test` reports
/// WA for output the real judge accepts.
fn normalize(text: &str) -> String {
    text.lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(timed_out: bool, code: Option<i32>) -> CaseRun {
        CaseRun {
            timed_out,
            exit_code: code,
            input_digest: ring::digest::digest(&ring::digest::SHA256, b""),
            input: String::new(),
            stdout: String::new(),
            stderr: String::new(),
            elapsed: Duration::from_millis(1),
            timing: CaseTiming::default(),
        }
    }

    #[test]
    fn verdict_matrix() {
        assert_eq!(
            verdict_of(&run(false, Some(0)), "1\n", "1\n"),
            Verdict::Pass
        );
        assert_eq!(verdict_of(&run(false, Some(0)), "1\n", "2\n"), Verdict::Wa);
        assert_eq!(verdict_of(&run(false, Some(1)), "1\n", "1\n"), Verdict::Re);
        assert_eq!(verdict_of(&run(true, None), "1\n", "1\n"), Verdict::Tle);
    }

    /// The judge ignores per-line trailing whitespace, a missing
    /// final newline, and CRLF — local verdicts must match.
    #[test]
    fn verdict_ignores_trailing_whitespace_like_the_judge() {
        assert_eq!(
            verdict_of(&run(false, Some(0)), "1 2\n3\n", "1 2\n3"),
            Verdict::Pass
        );
        assert_eq!(
            verdict_of(&run(false, Some(0)), "1\n3\n", "1 \t\n3\r\n"),
            Verdict::Pass
        );
        // Interior whitespace and content still count.
        assert_eq!(
            verdict_of(&run(false, Some(0)), "1 2\n", "1  2\n"),
            Verdict::Wa
        );
        assert_eq!(
            verdict_of(&run(false, Some(0)), "1\n\n3\n", "1\n3\n"),
            Verdict::Wa
        );
    }
}
