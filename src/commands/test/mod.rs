//! `ac test`: build each selected solution and run its sample cases.

pub(crate) mod engine;

use std::time::Duration;

use serde_json::json;

use crate::commands::emit;
use crate::error::{AppError, Result};
use crate::state::{ProblemEntry, find_problem, load_state, require_project};
use crate::ui::Ui;

use engine::{CaseReport, Verdict, execute};

/// Aggregated result of [`run_tests`].
#[derive(Debug)]
pub(crate) struct TestReport {
    /// `true` when every case passed.
    pub all_pass: bool,
    /// Per-case results in job order.
    pub cases: Vec<CaseReport>,
}

/// Runs `ac test [problem] [--case N] [--timeout SECS]`.
///
/// # Errors
///
/// Build failures, missing files, I/O failures, or failing cases.
pub fn run(problem: Option<&str>, case: Option<usize>, timeout: u64, json: bool) -> Result<()> {
    let ui = Ui::detect(json);
    let project = require_project()?;
    let spinner = ui.spinner("building");
    let report = run_tests(
        &project,
        problem,
        case,
        Duration::from_secs(timeout),
        &|phase| spinner.set_phase(phase),
    )?;
    spinner.finish();

    let value = json!({
        "pass": report.all_pass,
        "cases": report.cases.iter().map(|c| json!({
            "slug": c.slug,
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
        print_results(ui, &report.cases);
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
/// `problem` is a selector (`None` = all joined); `phase` receives
/// progress text and may be called from scoped worker threads.
/// Progress is persisted to `.ac/activity.json` and finished reports
/// to `.ac/results/<slug>.json` so the resident TUI can follow along.
///
/// # Errors
///
/// Unknown selector, no joined problems, build/I/O failures.
pub(crate) fn run_tests(
    project: &crate::state::Project,
    problem: Option<&str>,
    case: Option<usize>,
    timeout: Duration,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<TestReport> {
    // Record the normalized slug (`a`), not the raw selector
    // (`abc351_a`), so the dashboard can match activities to problems.
    let slug = problem.and_then(|selector| {
        load_state(project)
            .ok()
            .and_then(|state| find_problem(&state, selector).map(|(slug, _)| slug.to_owned()))
    });
    let writer = crate::activity::ActivityWriter::begin(project, "test", slug.as_deref());
    let result = run_tests_inner(project, problem, case, timeout, &|text| {
        writer.phase(text);
        phase(text);
    });
    match &result {
        Ok(report) => crate::activity::record_test(project, &report.cases),
        Err(err) => writer.set_error(&err.to_string()),
    }
    writer.finish();
    result
}

/// Untracked test body; see [`run_tests`].
fn run_tests_inner(
    project: &crate::state::Project,
    problem: Option<&str>,
    case: Option<usize>,
    timeout: Duration,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<TestReport> {
    let state = load_state(project)?;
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
    let config = crate::config::load_config(project);
    let scaled = timeout.mul_f64(config.timeout_scale.clamp(0.1, 100.0));
    let cases = execute(
        project,
        &targets,
        case,
        scaled,
        config.test_parallelism,
        crate::config::cargo_profile(&config.build_profile),
        phase,
    )?;
    let all_pass = cases.iter().all(|c| c.pass);
    Ok(TestReport { all_pass, cases })
}

fn print_results(ui: Ui, cases: &[CaseReport]) {
    for c in cases {
        let mark = match c.verdict {
            Verdict::Pass => ui.ok(c.verdict.label()),
            Verdict::Wa | Verdict::Re | Verdict::Tle => ui.err(c.verdict.label()),
        };
        let exit_note = match c.verdict {
            Verdict::Re => format!(" (exit {})", c.exit_code.unwrap_or(-1)),
            _ => String::new(),
        };
        println!(
            "{} {} case {}{}  {}ms",
            mark, c.slug, c.case, exit_note, c.elapsed_ms
        );
    }
    if let Some(first) = cases.iter().find(|c| !c.pass) {
        print_failure(ui, first);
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
