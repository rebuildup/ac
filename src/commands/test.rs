//! `ac test`: build each selected solution and run its sample cases.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::commands::emit;
use crate::error::{AppError, Result, io};
use crate::state::{ProblemEntry, find_problem, load_state, require_project};
use crate::ui::{Spinner, Ui};

/// Maximum concurrent sample-case executions.
const CASE_WORKERS: usize = 4;
/// Diff context lines shown around the first mismatch.
const DIFF_CONTEXT: usize = 3;
/// Cap on printed diff lines per side.
const DIFF_LINE_CAP: usize = 60;

/// One sample-case job: which binary, which input/expected pair.
struct CaseJob {
    slug: String,
    case: usize,
    exe: PathBuf,
    input: PathBuf,
    expected: PathBuf,
}

/// Raw outcome of executing one case (before comparing outputs).
struct CaseRun {
    /// `true` when the timeout killed the process.
    timed_out: bool,
    /// Process exit code when it exited on its own.
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    elapsed: Duration,
}

/// Runs `ac test [problem] [--case N] [--timeout SECS]`.
///
/// # Errors
///
/// Build failures, missing files, I/O failures, or failing cases.
pub fn run(problem: Option<&str>, case: Option<usize>, timeout: u64, json: bool) -> Result<()> {
    let ui = Ui::detect(json);
    let project = require_project()?;
    let state = load_state(&project)?;
    let targets: Vec<(String, ProblemEntry)> = match problem {
        Some(selector) => {
            let (slug, entry) = find_problem(&state, selector).ok_or_else(|| {
                AppError::usage(format!("no joined problem matches `{selector}`"))
            })?;
            vec![(slug.to_owned(), entry.clone())]
        }
        None => state
            .problems
            .iter()
            .map(|(slug, entry)| (slug.clone(), entry.clone()))
            .collect(),
    };
    if targets.is_empty() {
        return Err(AppError::usage(
            "no joined problems; run `ac join <contest-or-task>` first",
        ));
    }

    let spinner = ui.spinner("building");
    for (slug, _) in &targets {
        let bin = project.src_bin_dir().join(format!("{slug}.rs"));
        if !bin.is_file() {
            return Err(AppError::usage(format!(
                "no solution file {} (statement-only problem?)",
                bin.display()
            )));
        }
        spinner.set_phase(format!("building {slug}"));
        run_cargo(&project.root, &["build", "--bin", slug])?;
    }

    let mut jobs = Vec::new();
    for (slug, _) in &targets {
        let cases = collect_cases(&project, slug, case)?;
        let exe = target_exe(&project.root, slug);
        for (index, (input_path, expected_path)) in cases.iter().enumerate() {
            jobs.push(CaseJob {
                slug: slug.clone(),
                case: index + 1,
                exe: exe.clone(),
                input: input_path.clone(),
                expected: expected_path.clone(),
            });
        }
    }

    let runs = run_cases(&jobs, Duration::from_secs(timeout), &spinner)?;
    spinner.finish();

    // Evaluate in job order: verdict kind + pass + timing.
    let mut evaluated = Vec::with_capacity(jobs.len());
    let mut all_pass = true;
    for (job, run) in jobs.iter().zip(runs.iter()) {
        let expected = fs::read_to_string(&job.expected).map_err(|e| io(&job.expected, e))?;
        let verdict = verdict_of(run, &expected, &run.stdout);
        let pass = matches!(verdict, Verdict::Pass);
        all_pass &= pass;
        evaluated.push(Evaluated {
            job,
            run,
            expected,
            verdict,
            pass,
        });
    }

    let value = json!({
        "pass": all_pass,
        "cases": evaluated.iter().map(|e| json!({
            "slug": e.job.slug,
            "case": e.job.case,
            "status": e.run.status_label(),
            "verdict": e.verdict.label(),
            "pass": e.pass,
            "elapsed_ms": u64::try_from(e.run.elapsed.as_millis()).unwrap_or(u64::MAX),
            "exit_code": e.run.exit_code,
            "cmd": format!("{} < {}", e.job.exe.display(), e.job.input.display()),
        })).collect::<Vec<_>>(),
    });
    emit(json, &value, || {
        print_results(ui, &evaluated);
        if all_pass {
            println!("{}", ui.ok("all cases passed"));
        }
    });
    if !all_pass {
        return Err(AppError::usage("some cases failed"));
    }
    Ok(())
}

/// Runs every job with up to [`CASE_WORKERS`] concurrent processes.
fn run_cases(jobs: &[CaseJob], timeout: Duration, spinner: &Spinner) -> Result<Vec<CaseRun>> {
    let total = jobs.len();
    let slots: Vec<Mutex<Option<Result<CaseRun>>>> =
        jobs.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..CASE_WORKERS.min(total.max(1)) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= total {
                        break;
                    }
                    let job = &jobs[index];
                    spinner.set_phase(format!(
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
                    spinner.set_phase(format!("running cases {finished}/{total}"));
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

fn run_cargo(cwd: &Path, args: &[&str]) -> Result<()> {
    let status = Command::new("cargo")
        .args(args)
        .current_dir(cwd)
        .status()
        .map_err(|e| AppError::env(format!("cannot run cargo: {e}")))?;
    if !status.success() {
        return Err(AppError::env(format!(
            "cargo {} failed for {}",
            args.join(" "),
            cwd.display()
        )));
    }
    Ok(())
}

fn target_exe(root: &Path, slug: &str) -> PathBuf {
    let exe_name = if cfg!(windows) {
        format!("{slug}.exe")
    } else {
        slug.to_owned()
    };
    root.join("target").join("debug").join(exe_name)
}

/// Collects `(input, expected)` pairs for `slug`, optionally only
/// the 1-based `--case N`.
fn collect_cases(
    project: &crate::state::Project,
    slug: &str,
    only: Option<usize>,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let dir = project.cases_dir().join(slug);
    if !dir.is_dir() {
        return Err(AppError::usage(format!(
            "no cases for `{slug}`; run `ac join` first"
        )));
    }
    let mut inputs: Vec<PathBuf> = fs::read_dir(&dir)
        .map_err(|e| io(&dir, e))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.to_ascii_lowercase().ends_with(".in"))
        })
        .collect();
    inputs.sort();
    if inputs.is_empty() {
        return Err(AppError::usage(format!(
            "no sample inputs under {}",
            dir.display()
        )));
    }
    let selected: Vec<PathBuf> = match only {
        Some(n) => {
            if n == 0 || n > inputs.len() {
                return Err(AppError::usage(format!(
                    "case {n} out of range ({} cases)",
                    inputs.len()
                )));
            }
            vec![inputs[n - 1].clone()]
        }
        None => inputs,
    };
    selected
        .into_iter()
        .map(|input| {
            let expected = input.with_extension("out");
            if !expected.is_file() {
                return Err(AppError::usage(format!(
                    "missing expected output {}",
                    expected.display()
                )));
            }
            Ok((input, expected))
        })
        .collect()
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
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&data);
    }
    let deadline = Instant::now() + timeout;
    let timed_out = loop {
        match child.try_wait() {
            Ok(Some(_)) => break false,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break true;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                return Err(AppError::env(format!(
                    "cannot wait for {}: {e}",
                    exe.display()
                )));
            }
        }
    };
    let output = child
        .wait_with_output()
        .map_err(|e| AppError::env(format!("cannot read output of {}: {e}", exe.display())))?;
    Ok(CaseRun {
        timed_out,
        exit_code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        elapsed: started.elapsed(),
    })
}

impl CaseRun {
    fn status_label(&self) -> &'static str {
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
enum Verdict {
    Pass,
    Wa,
    Re,
    Tle,
}

impl Verdict {
    fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Wa => "WA",
            Self::Re => "RE",
            Self::Tle => "TLE",
        }
    }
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

struct Evaluated<'a> {
    job: &'a CaseJob,
    run: &'a CaseRun,
    expected: String,
    verdict: Verdict,
    pass: bool,
}

fn print_results(ui: Ui, evaluated: &[Evaluated<'_>]) {
    for e in evaluated {
        let mark = match e.verdict {
            Verdict::Pass => ui.ok(e.verdict.label()),
            Verdict::Wa | Verdict::Re | Verdict::Tle => ui.err(e.verdict.label()),
        };
        let detail = match e.verdict {
            Verdict::Re => format!("RE(exit {})", e.run.exit_code.unwrap_or(-1)),
            _ => e.verdict.label().to_owned(),
        };
        println!(
            "{} {} case {} {} {}",
            mark,
            ui.cyan(&e.job.slug),
            e.job.case,
            ui.dim(&detail),
            ui.dim(&format!("{}ms", e.run.elapsed.as_millis())),
        );
    }
    if let Some(first) = evaluated.iter().find(|e| !e.pass) {
        print_failure(ui, first);
    }
}

/// Prints the run command, expected/actual diff, and stderr for the
/// first failing case.
fn print_failure(ui: Ui, e: &Evaluated<'_>) {
    println!(
        "{}",
        ui.paint("--- first failure ---", crate::ui::Style::Bold)
    );
    println!(
        "{}",
        ui.dim(&format!(
            "cmd: {} < {}",
            e.job.exe.display(),
            e.job.input.display()
        ))
    );
    if !e.run.stderr.trim().is_empty() {
        println!("{}", ui.dim("stderr:"));
        for line in e.run.stderr.lines().take(20) {
            println!("  {line}");
        }
    }
    println!("{}", ui.dim("diff (expected vs actual):"));
    print_diff(ui, &e.expected, &e.run.stdout);
}

/// Minimal unified-style diff: common prefix/suffix trimmed, middle
/// shown with `-`/`+` markers and a little context.
fn print_diff(ui: Ui, expected: &str, actual: &str) {
    let exp: Vec<&str> = expected.lines().collect();
    let act: Vec<&str> = actual.lines().collect();
    let mut pre = 0;
    while pre < exp.len() && pre < act.len() && exp[pre] == act[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < exp.len() - pre
        && suf < act.len() - pre
        && exp[exp.len() - 1 - suf] == act[act.len() - 1 - suf]
    {
        suf += 1;
    }
    let exp_mid = &exp[pre..exp.len() - suf];
    let act_mid = &act[pre..act.len() - suf];
    let ctx_start = pre.saturating_sub(DIFF_CONTEXT);
    for line in &exp[ctx_start..pre] {
        println!("  {}", ui.dim(&format!(" {line}")));
    }
    let exp_shown = exp_mid.len().min(DIFF_LINE_CAP);
    let act_shown = act_mid.len().min(DIFF_LINE_CAP);
    for line in &exp_mid[..exp_shown] {
        println!("{}", ui.err(&format!("-{line}")));
    }
    for line in &act_mid[..act_shown] {
        println!("{}", ui.ok(&format!("+{line}")));
    }
    if exp_mid.len() > exp_shown || act_mid.len() > act_shown {
        println!("  {}", ui.dim("… (diff truncated)"));
    }
    let suf_start = act.len() - suf;
    for line in &act[suf_start..(suf_start + DIFF_CONTEXT).min(act.len())] {
        println!("  {}", ui.dim(&format!(" {line}")));
    }
}

fn normalize(text: &str) -> String {
    text.trim_end().replace("\r\n", "\n")
}
