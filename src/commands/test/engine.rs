//! Case execution engine for `ac test`: cargo build, parallel case
//! runs, verdict evaluation. Shared by the CLI renderer and the TUI
//! worker — no printing happens here; progress goes through `phase`.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::error::{AppError, Result, io};
use crate::state::Project;

use super::SkippedTarget;
use super::cases;

pub(crate) use super::diff::diff;

/// One sample-case job: which binary, which input/expected pair.
pub(crate) struct CaseJob {
    /// Problem slug.
    pub slug: String,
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

/// Builds every target binary, collects case jobs, runs them in
/// parallel, and evaluates verdicts. `phase` receives progress text.
///
/// # Errors
///
/// Missing solution files, build failures, I/O failures.
pub(crate) fn execute(
    project: &Project,
    targets: &[(String, crate::state::ProblemEntry)],
    only_case: Option<usize>,
    timeout: Duration,
    workers: usize,
    profile: &str,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<(Vec<CaseReport>, Vec<SkippedTarget>)> {
    // Collect cases up front so per-problem failures can be reported
    // or skipped instead of aborting the whole run. With several
    // targets a collection failure (e.g. `--case N` beyond a problem's
    // sample count, a missing `.out`) skips that problem with a
    // notice; a lone target keeps the immediate error.
    let multi = targets.len() > 1;
    let (case_sets, skipped) = cases::collect_all_cases(project, targets, only_case, multi, phase)?;

    // With several targets a single uncompilable solution becomes a
    // `CE` report and the rest still run; a lone target keeps the
    // immediate build error (explicit `ac test <slug>`).
    let mut built = Vec::with_capacity(case_sets.len());
    let mut build_errors: Vec<(String, String)> = Vec::new();
    for (slug, _) in &case_sets {
        phase(&format!("building {slug}"));
        let bin = project.src_bin_dir().join(format!("{slug}.rs"));
        let result = if bin.is_file() {
            run_cargo(
                &project.root,
                &["build", "--profile", profile, "--bin", slug],
            )
        } else {
            Err(AppError::usage(format!(
                "no solution file {} (statement-only problem?)",
                bin.display()
            )))
        };
        match result {
            Ok(()) => built.push(slug.clone()),
            Err(err) if multi => build_errors.push((slug.clone(), err.to_string())),
            Err(err) => return Err(err),
        }
    }

    let mut jobs = Vec::new();
    for (slug, cases) in &case_sets {
        if !built.contains(slug) {
            continue;
        }
        let exe = target_exe(&project.root, slug, profile);
        for (index, (input_path, expected_path)) in cases.iter().enumerate() {
            jobs.push(CaseJob {
                slug: slug.clone(),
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
            slug: job.slug.clone(),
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
    for (slug, cases) in &case_sets {
        if let Some((_, detail)) = build_errors.iter().find(|(s, _)| s == slug) {
            for (index, (_, expected_path)) in cases.iter().enumerate() {
                reports.push(CaseReport {
                    slug: slug.clone(),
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
                    cmd: format!("cargo build --profile {profile} --bin {slug}"),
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

/// One evaluated case: everything the CLI and TUI need to render it.
#[derive(Debug)]
pub(crate) struct CaseReport {
    /// Problem slug.
    pub slug: String,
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
                        job.slug,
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

/// Runs `cargo` with captured output: child stdout/stderr never reach
/// the terminal, so the TUI alternate screen (and piped CLI output)
/// stays clean. On failure the stderr tail is included in the error.
fn run_cargo(cwd: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("cargo")
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|e| AppError::env(format!("cannot run cargo: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<&str> = stderr.lines().rev().take(8).collect();
        let tail: String = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
        return Err(AppError::env(format!(
            "cargo {} failed for {}:\n{tail}",
            args.join(" "),
            cwd.display()
        )));
    }
    Ok(())
}

/// `target/<dir>/<slug><exe-suffix>` for a cargo `--profile` value.
/// Cargo names the dev profile's output directory `debug`, not `dev`.
fn target_exe(root: &Path, slug: &str, profile: &str) -> PathBuf {
    let dir = if profile == "dev" { "debug" } else { profile };
    root.join("target")
        .join(dir)
        .join(format!("{slug}{}", std::env::consts::EXE_SUFFIX))
}

fn run_case(exe: &Path, input: &Path, timeout: Duration) -> Result<CaseRun> {
    let started = Instant::now();
    let data = fs::read(input).map_err(|e| io(input, e))?;
    let mut child: Child = Command::new(exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AppError::env(format!("cannot run {}: {e}", exe.display())))?;
    // Feed stdin on a helper thread: a solution that never reads
    // (or stops reading) would otherwise block `write_all` on a full
    // pipe forever, and the timeout below would never be evaluated.
    // Killing the child closes the pipe, so the writer exits with
    // EPIPE and is always joined before returning.
    let writer = child.stdin.take().map(|mut stdin| {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        })
    });
    // Drain stdout/stderr on helper threads for the whole run: a
    // solution writing more than the pipe buffer would otherwise
    // block in `write()` before exiting and be killed as a false
    // TLE. The threads end at EOF — i.e. once every write end is
    // closed — which is also what bounds the post-kill join (#676:
    // grandchildren inheriting the pipes can still hold them open).
    let stdout_reader = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_reader = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let deadline = Instant::now() + timeout;
    let mut exit_status = None;
    let timed_out = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_status = Some(status);
                break false;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    exit_status = child.wait().ok();
                    break true;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                let _ = join_writer(writer);
                let _ = join_reader(stdout_reader);
                let _ = join_reader(stderr_reader);
                return Err(AppError::env(format!(
                    "cannot wait for {}: {e}",
                    exe.display()
                )));
            }
        }
    };
    // Reap the child, then collect drained output.
    if exit_status.is_none() {
        exit_status = child.wait().ok();
    }
    let stdout = join_reader(stdout_reader);
    let stderr = join_reader(stderr_reader);
    let _ = join_writer(writer);
    Ok(CaseRun {
        timed_out,
        exit_code: exit_status.and_then(|status| status.code()),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        elapsed: started.elapsed(),
    })
}

fn join_writer(handle: Option<std::thread::JoinHandle<()>>) -> Option<()> {
    handle.and_then(|h| h.join().ok())
}

fn join_reader(handle: Option<std::thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    handle.and_then(|h| h.join().ok()).unwrap_or_default()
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

fn normalize(text: &str) -> String {
    text.trim_end().replace("\r\n", "\n")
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
    fn target_exe_uses_profile_dir_and_platform_suffix() {
        let exe = target_exe(Path::new("/proj"), "abc351_a", "dev");
        assert_eq!(
            exe,
            Path::new("/proj/target/debug")
                .join(format!("abc351_a{}", std::env::consts::EXE_SUFFIX))
        );
        let exe = target_exe(Path::new("/proj"), "abc351_a", "release");
        assert_eq!(exe.parent().unwrap().file_name().unwrap(), "release");
        assert!(
            exe.to_string_lossy()
                .ends_with(std::env::consts::EXE_SUFFIX)
        );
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
}

#[cfg(all(test, unix))]
mod stdin_timeout_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Regression for #674: a solution that never reads stdin must not
    /// let `write_all` block past the case timeout.
    #[test]
    fn stdin_write_cannot_outlive_timeout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("sleep.sh");
        fs::write(&script, "#!/bin/sh\nexec sleep 30\n").expect("write script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");
        let input = dir.path().join("big.in");
        fs::write(&input, vec![b'x'; 1 << 20]).expect("write input");

        let started = Instant::now();
        let run = run_case(&script, &input, Duration::from_secs(1)).expect("run_case");
        assert!(run.timed_out, "expected timeout verdict");
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "run_case blocked {:?}",
            started.elapsed()
        );
    }

    /// Regression for #687: output beyond the pipe buffer must be
    /// drained while the child runs — otherwise `write()` blocks,
    /// the process never exits, and a correct solution reports TLE.
    #[test]
    fn large_stdout_does_not_causes_false_tle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("verbose.sh");
        // ~800 KiB across 20k lines — far beyond any pipe buffer.
        fs::write(
            &script,
            "#!/bin/sh\nfor i in $(seq 1 20000); do echo 0123456789012345678901234567890123456789; done\nexit 0\n",
        )
        .expect("write script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");
        let input = dir.path().join("in.txt");
        fs::write(&input, "1\n").expect("write input");

        let run = run_case(&script, &input, Duration::from_secs(30)).expect("run_case");
        assert!(!run.timed_out, "large output caused a false TLE");
        assert_eq!(run.exit_code, Some(0));
        assert!(run.stdout.len() > 500_000, "stdout was truncated");
    }
}
