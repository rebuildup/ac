//! `ac test`: build each selected solution and run its sample cases.

pub(crate) mod cases;
pub(crate) mod diff;
pub(crate) mod engine;
mod run;

use std::fs;
use std::time::Duration;

use serde_json::json;

use crate::commands::emit;
use crate::error::{AppError, Result};
use crate::state::{ProblemEntry, load_state, require_project, resolve_problem};
use crate::ui::Ui;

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
type TargetSelection = (Vec<(String, ProblemEntry)>, Vec<SkippedTarget>);

/// A problem `ac test` did not run, with the reason.
#[derive(Debug)]
pub(crate) struct SkippedTarget {
    /// Problem slug.
    pub slug: String,
    /// Why it was skipped.
    pub reason: String,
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
        &|note| eprintln!("{note}"),
    )?;
    spinner.finish();

    let value = json!({
        "pass": report.all_pass,
        "skipped": report.skipped.iter().map(|s| json!({
            "slug": s.slug,
            "reason": s.reason,
        })).collect::<Vec<_>>(),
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
/// `problem` is a selector (`None` = all joined); `phase` receives
/// progress text and may be called from scoped worker threads.
/// `note` receives human-readable notices (result-recording warnings);
/// it must never write to the terminal directly because TUI workers
/// share this core (design §8.6). Progress is persisted to
/// `.ac/activity.json` and finished reports to `.ac/results/<slug>.json`
/// so the resident TUI can follow along.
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
    note: &(dyn Fn(&str) + Sync),
) -> Result<TestReport> {
    // Record the normalized slug (`a`), not the raw selector
    // (`abc351_a`), so the dashboard can match activities to problems.
    let slug = problem.and_then(|selector| {
        load_state(project).ok().and_then(|state| {
            resolve_problem(&state, selector)
                .ok()
                .map(|(slug, _)| slug.to_owned())
        })
    });
    let writer = crate::activity::ActivityWriter::begin(project, "test", slug.as_deref());
    let result = run_tests_inner(project, problem, case, timeout, &|text| {
        writer.phase(text);
        phase(text);
    });
    match &result {
        Ok(report) => {
            if let Err(err) = crate::activity::record_test(project, &report.cases) {
                // Route through `note`, never stderr: TUI workers
                // share this core and a raw `eprintln!` would corrupt
                // the alternate-screen display (design §8.6).
                note(&format!("warning: could not record test results: {err}"));
            }
        }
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
    let (targets, mut skipped) = select_targets(project, &state, problem, phase)?;
    if targets.is_empty() {
        return Err(AppError::usage(if state.problems.is_empty() {
            "no joined problems; run `ac join <contest-or-task>` first".to_owned()
        } else {
            untestable_summary(&skipped)
        }));
    }
    let config = crate::config::load_config(project);
    let scaled = timeout.mul_f64(config.timeout_scale.clamp(0.1, 100.0));
    let (cases, exec_skipped) = execute(
        project,
        &targets,
        case,
        scaled,
        config.test_parallelism,
        crate::config::cargo_profile(&config.build_profile),
        phase,
    )?;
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

/// Resolves which joined problems `ac test` runs. An explicit
/// selector must match; the all-problems form skips entries that
/// cannot be tested locally (no `src/bin/<slug>.rs` scaffold or zero
/// sample inputs, e.g. AHC/statement-only tasks) instead of aborting
/// the whole run, and reports the skips through `phase`.
fn select_targets(
    project: &crate::state::Project,
    state: &crate::state::WorkspaceState,
    problem: Option<&str>,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<TargetSelection> {
    if let Some(selector) = problem {
        let (slug, entry) = resolve_problem(state, selector)?;
        return Ok((vec![(slug.to_owned(), entry.clone())], Vec::new()));
    }
    let mut usable = Vec::new();
    let mut skipped = Vec::new();
    for (slug, entry) in state
        .problems
        .iter()
        .map(|(slug, entry)| (slug.clone(), entry.clone()))
    {
        match untestable_reason(project, &slug) {
            Some(reason) => skipped.push(SkippedTarget { slug, reason }),
            None => usable.push((slug, entry)),
        }
    }
    if !skipped.is_empty() {
        phase(&format!(
            "skipping {}",
            skipped
                .iter()
                .map(|s| format!("{} ({})", s.slug, s.reason))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok((usable, skipped))
}

/// Why `slug` cannot run under `ac test`, or `None` when it can:
/// the solution scaffold and at least one sample input are the
/// minimum a local run needs. Reasons name the actual gap so bare
/// `ac test` does not misreport a missing `src/bin/<slug>.rs` as
/// missing test cases.
fn untestable_reason(project: &crate::state::Project, slug: &str) -> Option<String> {
    if !project.src_bin_dir().join(format!("{slug}.rs")).is_file() {
        return Some(format!("missing src/bin/{slug}.rs"));
    }
    let has_inputs = fs::read_dir(project.cases_dir().join(slug)).is_ok_and(|entries| {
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
/// each slug's concrete reason.
fn untestable_summary(skipped: &[SkippedTarget]) -> String {
    if skipped.is_empty() {
        return "no joined problem has local test cases".to_owned();
    }
    let detail = skipped
        .iter()
        .map(|s| format!("{}: {}", s.slug, s.reason))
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
            mark, c.slug, c.case, exit_note, c.elapsed_ms
        );
    }
    if let Some(first) = report.cases.iter().find(|c| !c.pass) {
        print_failure(ui, first);
    }
    if !report.skipped.is_empty() {
        println!("{}", ui.dim("skipped:"));
        for s in &report.skipped {
            println!("  {} — {}", s.slug, s.reason);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{ProblemEntry, Project, WorkspaceState};

    fn entry(task: &str) -> ProblemEntry {
        ProblemEntry {
            contest: "abc351".to_owned(),
            task: task.to_owned(),
            url: String::new(),
            slug: task.to_owned(),
        }
    }

    fn project_with(dir: &tempfile::TempDir, slugs: &[&str]) -> (Project, WorkspaceState) {
        let root = dir.path().to_path_buf();
        let ac_dir = root.join(".ac");
        fs::create_dir_all(&ac_dir).expect("mkdir .ac");
        for slug in slugs {
            let case_dir = root.join("cases").join(slug);
            fs::create_dir_all(&case_dir).expect("mkdir cases");
            fs::write(case_dir.join("sample_1.in"), b"1\n").expect("write in");
            fs::write(case_dir.join("sample_1.out"), b"1\n").expect("write out");
            let bin_dir = root.join("src/bin");
            fs::create_dir_all(&bin_dir).expect("mkdir bin");
            fs::write(bin_dir.join(format!("{slug}.rs")), b"fn main() {}\n").expect("write bin");
        }
        let mut state = WorkspaceState::default();
        for slug in slugs {
            state.problems.insert((*slug).to_owned(), entry(slug));
        }
        (Project { root, ac_dir }, state)
    }

    #[test]
    fn select_targets_skips_untestable_problems() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (project, mut state) = project_with(&dir, &["a", "b"]);
        // `b` loses its sample inputs (AHC-style problem).
        fs::remove_file(project.cases_dir().join("b").join("sample_1.in")).expect("remove in");
        fs::remove_file(project.cases_dir().join("b").join("sample_1.out")).expect("remove out");
        // `c` has cases but no solution scaffold (statement-only).
        state.problems.insert("c".to_owned(), entry("c"));
        let cdir = project.cases_dir().join("c");
        fs::create_dir_all(&cdir).expect("mkdir c");
        fs::write(cdir.join("sample_1.in"), b"1\n").expect("write c in");
        fs::write(cdir.join("sample_1.out"), b"1\n").expect("write c out");

        let phases = std::sync::Mutex::new(Vec::new());
        let (targets, skipped) = select_targets(&project, &state, None, &|p| {
            phases.lock().expect("phases").push(p.to_owned());
        })
        .expect("select");
        let slugs: Vec<&str> = targets.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(slugs, vec!["a"]);
        let skipped_slugs: Vec<&str> = skipped.iter().map(|s| s.slug.as_str()).collect();
        assert_eq!(skipped_slugs, vec!["b", "c"]);
        assert_eq!(
            skipped[0].reason, "no sample inputs",
            "b lost its .in files"
        );
        assert_eq!(
            skipped[1].reason, "missing src/bin/c.rs",
            "c has cases but no scaffold"
        );
        assert!(
            phases
                .lock()
                .expect("phases")
                .iter()
                .any(|p| p.contains("b (no sample inputs)")
                    && p.contains("c (missing src/bin/c.rs)"))
        );

        // Explicit selector still resolves the skipped problem.
        let (targets, skipped) =
            select_targets(&project, &state, Some("b"), &|_| {}).expect("explicit select");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].0, "b");
        assert!(skipped.is_empty());
    }
}
