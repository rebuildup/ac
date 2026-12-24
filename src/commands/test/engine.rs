//! Case execution engine for `atc test`: cargo build inside each
//! contest package, parallel case runs, verdict evaluation. Shared
//! by the CLI renderer and the TUI worker — no printing happens here;
//! progress goes through `phase`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::error::{AppError, Result, io};
use crate::workspace::ProblemRef;
use crate::workspace::manifest::resolve_bin;

use super::SkippedTarget;
use super::cases;
use super::run::run_case;

pub(crate) use super::diff::diff;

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
    /// `.out` file.
    pub expected: PathBuf,
}

/// Raw outcome of executing one case (before comparing outputs).
pub(crate) struct CaseRun {
    /// `true` when the timeout killed the process.
    pub timed_out: bool,
    /// Process exit code when it exited on its own.
    pub exit_code: Option<i32>,
    /// Captured stdout.
    pub stdout: String,
    /// Captured stderr.
    pub stderr: String,
    /// Wall-clock run time.
    pub elapsed: Duration,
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

/// Collects case jobs, builds each target binary inside its contest
/// package, runs cases in parallel, and evaluates verdicts. `phase`
/// receives progress text.
///
/// # Errors
///
/// Missing solution files, build failures, I/O failures.
pub(crate) fn execute(
    targets: Vec<ProblemRef>,
    only_case: Option<usize>,
    timeout: Duration,
    workers: usize,
    profile: &str,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<(Vec<CaseReport>, Vec<SkippedTarget>)> {
    // Collect cases up front so per-problem failures can be reported
    // or skipped instead of aborting the whole run. With several
    // targets a collection failure (e.g. `--case N` beyond a
    // problem's case count, a missing `.out`) skips that problem with
    // a notice; a lone target keeps the immediate error.
    let multi = targets.len() > 1;
    let (case_sets, skipped) = cases::collect_all_cases(&targets, only_case, multi, phase)?;

    // With several targets a single uncompilable solution becomes a
    // `CE` report and the rest still run; a lone target keeps the
    // immediate build error (explicit `atc test <problem>`).
    let mut built = Vec::with_capacity(case_sets.len());
    let mut build_errors: Vec<(ProblemRef, String)> = Vec::new();
    for (problem, _) in &case_sets {
        phase(&format!("building {}", problem.display()));
        let result = build_problem(problem, profile);
        match result {
            Ok((bin_name, exe)) => built.push((problem.clone(), bin_name, exe)),
            Err(err) if multi => build_errors.push((problem.clone(), err.to_string())),
            Err(err) => return Err(err),
        }
    }

    let mut jobs = Vec::new();
    for (problem, cases) in &case_sets {
        let Some((_, _, exe)) = built.iter().find(|(p, _, _)| p == problem) else {
            continue;
        };
        for (index, (input_path, expected_path)) in cases.iter().enumerate() {
            jobs.push(CaseJob {
                problem: problem.clone(),
                // `--case N` selects a single sample; keep its real
                // 1-based index instead of renumbering to 1.
                case: only_case.unwrap_or(index + 1),
                exe: exe.clone(),
                input: input_path.clone(),
                expected: expected_path.clone(),
            });
        }
    }

    let runs = run_cases(&jobs, timeout, workers, phase)?;

    let mut run_reports = Vec::with_capacity(jobs.len());
    for (job, run) in jobs.iter().zip(runs.iter()) {
        let expected = fs::read_to_string(&job.expected).map_err(|e| io(&job.expected, e))?;
        let verdict = verdict_of(run, &expected, &run.stdout);
        run_reports.push(CaseReport {
            problem: job.problem.clone(),
            case: job.case,
            verdict,
            pass: verdict == Verdict::Pass,
            status: run.status_label(),
            exit_code: run.exit_code,
            elapsed_ms: u64::try_from(run.elapsed.as_millis()).unwrap_or(u64::MAX),
            expected,
            actual: run.stdout.clone(),
            stderr: run.stderr.clone(),
            cmd: format!("{} < {}", job.exe.display(), job.input.display()),
        });
    }

    // Reassemble in target order: CE rows for failed builds, run
    // reports (already in job order) for the rest.
    let mut run_reports = run_reports.into_iter();
    let mut reports = Vec::new();
    for (problem, cases) in &case_sets {
        if let Some((_, detail)) = build_errors.iter().find(|(p, _)| p == problem) {
            for (index, (_, expected_path)) in cases.iter().enumerate() {
                reports.push(CaseReport {
                    problem: problem.clone(),
                    // Same rule as run reports: `--case N` keeps the
                    // real sample index instead of renumbering to 1.
                    case: only_case.unwrap_or(index + 1),
                    verdict: Verdict::Ce,
                    pass: false,
                    status: "error",
                    exit_code: None,
                    elapsed_ms: 0,
                    expected: fs::read_to_string(expected_path).unwrap_or_default(),
                    actual: String::new(),
                    stderr: detail.clone(),
                    cmd: format!(
                        "cargo build --manifest-path {}/Cargo.toml --profile {profile}",
                        contest_dir(problem).display()
                    ),
                });
            }
        } else {
            for _ in cases {
                reports.push(
                    run_reports
                        .next()
                        .ok_or_else(|| AppError::env("missing case report".to_owned()))?,
                );
            }
        }
    }
    Ok((reports, skipped))
}

/// The contest package directory owning `problem`.
fn contest_dir(problem: &ProblemRef) -> &Path {
    &problem.package
}

/// Builds the problem's `[[bin]]` target inside its contest package
/// and returns `(bin name, executable path)`. The bin name resolves
/// back from `path = "src/<label>.rs"` so a user-renamed target keeps
/// working — and resolution is fail-closed: an unparseable manifest,
/// a missing target, or duplicate path targets are errors, never a
/// guess at the label.
fn build_problem(problem: &ProblemRef, profile: &str) -> Result<(String, PathBuf)> {
    // Boundary check before `cargo` is spawned: no linked
    // package/manifest/source/case entry may feed the build or the
    // executed binary's inputs (design doc §5.6).
    problem.verify_files()?;
    let dir = contest_dir(problem);
    let manifest = dir.join("Cargo.toml");
    if !manifest.is_file() {
        return Err(AppError::usage(format!(
            "no contest package at {}",
            dir.display()
        )));
    }
    if !problem.source_path().is_file() {
        return Err(AppError::usage(format!(
            "no solution file {} (statement-only problem?)",
            problem.source_path().display()
        )));
    }
    let bin = resolve_bin(dir, &problem.label)?;
    let exe = build_bin(dir, profile, &bin)?;
    Ok((bin, exe))
}

/// One evaluated case: everything the CLI and TUI need to render it.
#[derive(Debug)]
pub(crate) struct CaseReport {
    /// The problem under test.
    pub problem: ProblemRef,
    /// 1-based case index.
    pub case: usize,
    /// Display verdict.
    pub verdict: Verdict,
    /// `true` on `PASS`.
    pub pass: bool,
    /// Run status label (`ok`/`error`/`timeout`).
    pub status: &'static str,
    /// Process exit code.
    pub exit_code: Option<i32>,
    /// Wall-clock milliseconds.
    pub elapsed_ms: u64,
    /// Expected output text.
    pub expected: String,
    /// Actual stdout.
    pub actual: String,
    /// Captured stderr.
    pub stderr: String,
    /// Reproduction command.
    pub cmd: String,
}

/// Runs every job with up to `workers` concurrent processes.
fn run_cases(
    jobs: &[CaseJob],
    timeout: Duration,
    workers: usize,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<Vec<CaseRun>> {
    let total = jobs.len();
    let slots: Vec<Mutex<Option<Result<CaseRun>>>> =
        jobs.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers.max(1).min(total.max(1)) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= total {
                        break;
                    }
                    let job = &jobs[index];
                    phase(&format!(
                        "running {} case {} ({}/{total})",
                        job.problem.display(),
                        job.case,
                        done.load(Ordering::Relaxed) + 1
                    ));
                    let run = run_case(&job.exe, &job.input, timeout);
                    *slots[index]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(run);
                    let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                    phase(&format!("running cases {finished}/{total}"));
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

/// Builds `--bin <bin>` inside `dir` (the contest package) and
/// returns the executable path cargo reports. The path comes from
/// `--message-format=json` artifact messages, so `CARGO_TARGET_DIR`,
/// `build.target-dir`, and custom target triples all resolve
/// correctly — guessing `target/<profile>` would run a stale binary
/// or fail outright. Child output never reaches the terminal; on
/// failure the stderr tail is the error.
fn build_bin(dir: &Path, profile: &str, bin: &str) -> Result<PathBuf> {
    let output = Command::new("cargo")
        .args(["build", "--profile", profile, "--bin", bin])
        .arg("--message-format=json-render-diagnostics")
        .current_dir(dir)
        .output()
        .map_err(|e| AppError::env(format!("cannot run cargo: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<&str> = stderr.lines().rev().take(8).collect();
        let tail: String = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
        return Err(AppError::env(format!(
            "cargo build failed for {}:\n{tail}",
            dir.display()
        )));
    }
    artifact_exe(&output.stdout, bin).ok_or_else(|| {
        AppError::env(format!(
            "cargo build succeeded for {bin} but reported no executable"
        ))
    })
}

/// Finds the `executable` path of `bin`'s bin artifact in cargo's
/// JSON message stream.
fn artifact_exe(stdout: &[u8], bin: &str) -> Option<PathBuf> {
    stdout.split(|b| *b == b'\n').find_map(|line| {
        let msg = serde_json::from_slice::<serde_json::Value>(line).ok()?;
        if msg["reason"] != "compiler-artifact" {
            return None;
        }
        let is_bin = msg["target"]["kind"]
            .as_array()
            .is_some_and(|k| k.iter().any(|v| v == "bin"));
        if !is_bin || msg["target"]["name"].as_str() != Some(bin) {
            return None;
        }
        msg["executable"].as_str().map(PathBuf::from)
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
            stdout: String::new(),
            stderr: String::new(),
            elapsed: Duration::from_millis(1),
        }
    }

    #[test]
    fn artifact_exe_picks_the_matching_bin() {
        let stdout = concat!(
            r#"{"reason":"compiler-artifact","target":{"kind":["custom-build"],"name":"build-script-build"},"executable":"/x/build_script_build"}"#,
            "\n",
            r#"{"reason":"compiler-artifact","target":{"kind":["lib"],"name":"atc"}}"#,
            "\n",
            r#"{"reason":"compiler-artifact","target":{"kind":["bin"],"name":"a-2"},"executable":"/custom/dir/debug/a-2"}"#,
            "\n",
            "not json\n",
        );
        assert_eq!(
            artifact_exe(stdout.as_bytes(), "a-2"),
            Some(PathBuf::from("/custom/dir/debug/a-2"))
        );
        assert_eq!(artifact_exe(stdout.as_bytes(), "a-3"), None);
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

#[cfg(unix)]
#[test]
fn build_problem_refuses_linked_source_before_cargo() {
    let dir = tempfile::tempdir().expect("tempdir");
    let package = dir.path().join("abc350");
    fs::create_dir_all(package.join("src")).expect("mkdir src");
    fs::create_dir_all(package.join("cases/a")).expect("mkdir cases/a");
    let outside = dir.path().join("outside.rs");
    fs::write(&outside, "fn main() {}\n").expect("sentinel");
    std::os::unix::fs::symlink(&outside, package.join("src/a.rs")).expect("symlink");
    let problem = ProblemRef {
        package,
        label: "a".to_owned(),
        info: crate::workspace::ProblemInfo {
            contest: "abc350".to_owned(),
            task: "abc350_a".to_owned(),
            url: "https://atcoder.jp/contests/abc350/tasks/abc350_a".to_owned(),
            time_limit: None,
            memory_limit: None,
            score: None,
            samples: 0,
        },
    };
    // The boundary check precedes `resolve_bin`/`build_bin`, so the
    // error is the link refusal — `cargo` is never spawned.
    let err = build_problem(&problem, "dev").expect_err("linked source");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
}
