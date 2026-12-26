//! `atc test`: build each selected solution and run its sample cases.

pub(crate) mod cases;
pub(crate) mod diff;
pub(crate) mod engine;
mod run;

use std::fs;
use std::time::Duration;

use serde_json::json;

use crate::commands::emit;
use crate::error::{AppError, Result};
use crate::state::WorkspaceRoot;
use crate::ui::Ui;
use crate::workspace::ProblemRef;
use crate::workspace::scope::{require_root, scope_here, select_problems};

use engine::{CaseReport, Verdict, execute};

/// Aggregated result of [`run_tests`].
#[derive(Debug)]
pub(crate) struct TestReport {
    /// `true` when every case passed.
    pub all_pass: bool,
    /// Per-case results in job order.
    pub cases: Vec<CaseReport>,
    /// Joined problems skipped before any case ran (untestable
    /// scaffold, case-collection failure); empty for single-target
    /// runs, which error instead.
    pub skipped: Vec<SkippedTarget>,
}

/// `(targets, skipped)` pair returned by [`select_targets`].
type TargetSelection = (Vec<ProblemRef>, Vec<SkippedTarget>);

/// A problem `atc test` did not run, with the reason.
#[derive(Debug)]
pub(crate) struct SkippedTarget {
    /// The skipped problem.
    pub problem: ProblemRef,
    /// Why it was skipped.
    pub reason: String,
}

/// Runs `atc test [problem] [--case N] [--timeout SECS]`.
///
/// # Errors
///
/// Build failures, missing files, I/O failures, or failing cases.
pub fn run(problem: Option<&str>, case: Option<usize>, timeout: u64, json: bool) -> Result<()> {
    let ui = Ui::detect(json);
    let root = require_root()?;
    let scope = scope_here(&root)?;
    let spinner = ui.spinner("building");
    let report = run_tests(
        &root,
        &scope,
        problem,
        case,
        Duration::from_secs(timeout),
        &|phase| spinner.set_phase(phase),
        &|note| eprintln!("{note}"),
    )?;
    spinner.finish();

    let value = json!({
        "pass": report.all_pass,
        "skipped": report.skipped.iter().map(|s| json!({
            "contest": s.problem.contest(),
            "task": s.problem.task(),
            "label": s.problem.label,
            "reason": s.reason,
        })).collect::<Vec<_>>(),
        "cases": report.cases.iter().map(|c| json!({
            "contest": c.problem.contest(),
            "task": c.problem.task(),
            "label": c.problem.label,
            "case": c.case,
            "status": c.status,
            "verdict": c.verdict.label(),
            "pass": c.pass,
            "elapsed_ms": c.elapsed_ms,
            "exit_code": c.exit_code,
            "cmd": c.cmd,
        })).collect::<Vec<_>>(),
    });
    emit(json, &value, || {
        print_results(ui, &report);
        if report.all_pass {
            println!("{}", ui.ok("all cases passed"));
        }
    });
    if !report.all_pass {
        return Err(AppError::usage("some cases failed"));
    }
    Ok(())
}

/// Core test logic shared by the CLI and the TUI worker: resolves the
/// target problems, builds, runs cases in parallel, evaluates.
/// `problem` is a scope selector (`None` = scope default); `phase`
/// receives progress text and may be called from scoped worker
/// threads. `note` receives human-readable notices (result-recording
/// warnings); it must never write to the terminal directly because
/// TUI workers share this core (design §8.6). Progress is persisted
/// to `.atc/activities/` and finished reports to
/// `.atc/results/<contest>/<task>.json` so the resident TUI can follow
/// along.
///
/// # Errors
///
/// Unknown/ambiguous selector, build/I/O failures.
pub(crate) fn run_tests(
    root: &WorkspaceRoot,
    scope: &crate::workspace::Scope,
    problem: Option<&str>,
    case: Option<usize>,
    timeout: Duration,
    phase: &(dyn Fn(&str) + Sync),
    note: &(dyn Fn(&str) + Sync),
) -> Result<TestReport> {
    // Resolve the selector once for the activity record: single
    // target only, keyed by the collision-free `contest/task`.
    let problem_key = match select_problems(scope, problem) {
        Ok(targets) if targets.len() == 1 => Some(targets[0].key()),
        _ => None,
    };
    // Best-effort: make `.atc/` run state reachable to the paired
    // extension while this command runs; never fatal.
    crate::bridge::ensure_state(root);
    let writer = crate::activity::ActivityWriter::begin(root, "test", problem_key.as_deref());
    let result = run_tests_inner(
        root,
        scope,
        problem,
        case,
        timeout,
        &|text| {
            writer.phase(text);
            phase(text);
        },
        note,
    );
    if let Err(err) = &result {
        writer.set_error(&err.to_string());
    }
    writer.finish();
    result
}

/// Untracked test body; see [`run_tests`].
fn run_tests_inner(
    root: &WorkspaceRoot,
    scope: &crate::workspace::Scope,
    problem: Option<&str>,
    case: Option<usize>,
    timeout: Duration,
    phase: &(dyn Fn(&str) + Sync),
    note: &(dyn Fn(&str) + Sync),
) -> Result<TestReport> {
    let (targets, mut skipped) = select_targets(scope, problem, phase)?;
    if targets.is_empty() {
        return Err(AppError::usage(if select_problems(scope, None).is_err() {
            "no joined problems; run `atc join <contest-or-task>` first".to_owned()
        } else {
            untestable_summary(&skipped)
        }));
    }
    let config = crate::config::load_config(root);
    let scaled = timeout.mul_f64(config.timeout_scale.clamp(0.1, 100.0));
    let attempts: Vec<_> = targets
        .iter()
        .map(|problem| crate::activity::results::TestAttempt::begin(problem, case))
        .collect();
    let execution = execute(
        targets,
        case,
        scaled,
        config.test_parallelism,
        crate::config::cargo_profile(&config.build_profile),
        phase,
    );
    let reports = execution
        .as_ref()
        .map_or(&[][..], |(cases, _)| cases.as_slice());
    if let Err(err) = crate::activity::record_test(root, reports, &attempts) {
        note(&format!("warning: could not record test results: {err}"));
    }
    let (cases, exec_skipped) = execution?;
    skipped.extend(exec_skipped);
    if cases.is_empty() {
        return Err(AppError::usage(match case {
            Some(n) => format!("no joined problem has case {n}"),
            None => untestable_summary(&skipped),
        }));
    }
    let all_pass = cases.iter().all(|c| c.pass);
    Ok(TestReport {
        all_pass,
        cases,
        skipped,
    })
}

/// Resolves which joined problems `atc test` runs. An explicit
/// selector must match; the scope-default form skips problems that
/// cannot be tested locally (no `src/<label>.rs` scaffold or zero `.in`
/// inputs, e.g. AHC/statement-only tasks) instead of aborting the
/// whole run, and reports the skips through `phase`.
fn select_targets(
    scope: &crate::workspace::Scope,
    problem: Option<&str>,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<TargetSelection> {
    let problems = select_problems(scope, problem)?;
    if problem.is_some() {
        return Ok((problems, Vec::new()));
    }
    let mut usable = Vec::new();
    let mut skipped = Vec::new();
    for problem in problems {
        match untestable_reason(&problem) {
            Some(reason) => skipped.push(SkippedTarget { problem, reason }),
            None => usable.push(problem),
        }
    }
    if !skipped.is_empty() {
        phase(&format!(
            "skipping {}",
            skipped
                .iter()
                .map(|s| format!("{} ({})", s.problem.display(), s.reason))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok((usable, skipped))
}

/// Why `problem` cannot run under `atc test`, or `None` when it can:
/// `src/<label>.rs` and at least one `.in` input are the minimum a
/// local run needs. Reasons name the actual gap so bare `atc test`
/// does not misreport a missing scaffold as missing test cases.
fn untestable_reason(problem: &ProblemRef) -> Option<String> {
    // A linked package/metadata/source/case entry is untestable —
    // the explicit-selector path fails hard in `build_problem`,
    // while scope defaults skip it like any other untestable
    // problem (design doc §5.6).
    if problem.verify_files().is_err() {
        return Some("linked file in problem package".to_owned());
    }
    if !problem.source_path().is_file() {
        return Some(format!("missing src/{}.rs", problem.label));
    }
    let has_inputs = fs::read_dir(problem.cases_dir()).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            e.path().is_file()
                && e.file_name()
                    .to_str()
                    .is_some_and(|n| n.to_ascii_lowercase().ends_with(".in"))
        })
    });
    if !has_inputs {
        return Some("no sample inputs".to_owned());
    }
    None
}

/// Terminal error when every joined problem was skipped, listing
/// each problem's concrete reason.
fn untestable_summary(skipped: &[SkippedTarget]) -> String {
    if skipped.is_empty() {
        return "no joined problem has local test cases".to_owned();
    }
    let detail = skipped
        .iter()
        .map(|s| format!("{}: {}", s.problem.display(), s.reason))
        .collect::<Vec<_>>()
        .join("; ");
    format!("no joined problem is testable ({detail})")
}

fn print_results(ui: Ui, report: &TestReport) {
    for c in &report.cases {
        let mark = match c.verdict {
            Verdict::Pass => ui.ok(c.verdict.label()),
            Verdict::Wa | Verdict::Re | Verdict::Tle | Verdict::Ce => ui.err(c.verdict.label()),
        };
        let exit_note = match c.verdict {
            Verdict::Re => format!(" (exit {})", c.exit_code.unwrap_or(-1)),
            _ => String::new(),
        };
        println!(
            "{} {} case {}{}  {}ms",
            mark,
            c.problem.display(),
            c.case,
            exit_note,
            c.elapsed_ms
        );
    }
    if let Some(first) = report.cases.iter().find(|c| !c.pass) {
        print_failure(ui, first);
    }
    if !report.skipped.is_empty() {
        println!("{}", ui.dim("skipped:"));
        for s in &report.skipped {
            println!("  {} — {}", s.problem.display(), s.reason);
        }
    }
}

/// Prints the run command, expected/actual diff, and stderr for the
/// first failing case.
fn print_failure(ui: Ui, c: &CaseReport) {
    println!(
        "{}",
        ui.paint("--- first failure ---", crate::ui::Style::Bold)
    );
    println!("{}", ui.dim(&format!("cmd: {}", c.cmd)));
    if !c.stderr.trim().is_empty() {
        println!("{}", ui.dim("stderr:"));
        for line in c.stderr.lines().take(20) {
            println!("  {line}");
        }
    }
    println!("{}", ui.dim("diff (expected vs actual):"));
    print_diff(ui, &c.expected, &c.actual);
}

/// Prints the shared [`engine::diff`] for the first failing case.
fn print_diff(ui: Ui, expected: &str, actual: &str) {
    for line in engine::diff(expected, actual) {
        let styled = match line.marker {
            '-' => ui.err(&format!("-{}", line.text)),
            '+' => ui.ok(&format!("+{}", line.text)),
            _ => ui.dim(&format!(" {}", line.text)),
        };
        println!("  {styled}");
    }
}
