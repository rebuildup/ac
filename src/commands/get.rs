//! `ac get`: re-fetch statement and samples for joined problems.

use serde_json::json;

use crate::atcoder;
use crate::commands::emit;
use crate::error::{AppError, Result};
use crate::http::Client;
use crate::state::WorkspaceRoot;
use crate::ui::Ui;
use crate::workspace::ProblemRef;
use crate::workspace::materialize::refresh_problem;
use crate::workspace::scope::{require_root, scope_here, select_problems};

/// One problem refreshed by [`refresh_targets`].
#[derive(Debug)]
pub(crate) struct Refreshed {
    /// Problem directory (`<contest>/<label>`).
    pub problem: ProblemRef,
    /// Number of files changed on disk.
    pub changed: usize,
}

/// Runs `ac get [problem]`.
///
/// # Errors
///
/// Unknown selector, network/parse/I/O failures.
pub fn run(problem: Option<&str>, json: bool) -> Result<()> {
    let ui = Ui::detect(json);
    let root = require_root()?;
    let scope = scope_here(&root)?;
    let spinner = ui.spinner("fetching statements");
    let refreshed = refresh_targets(&root, &scope, problem, &|phase| spinner.set_phase(phase))?;
    spinner.finish();
    let results: Vec<serde_json::Value> = refreshed
        .iter()
        .map(|r| {
            json!({
                "contest": r.problem.contest(),
                "task": r.problem.task(),
                "label": r.problem.label,
                "changed": r.changed,
            })
        })
        .collect();
    emit(json, &json!({ "problems": results }), || {
        for r in &refreshed {
            println!(
                "{}: {} file(s) updated",
                ui.cyan(&r.problem.display()),
                r.changed
            );
        }
    });
    Ok(())
}

/// Core refresh logic shared by the CLI and the TUI worker.
///
/// `problem` is a scope selector (`None` = scope default); see
/// [`crate::workspace::select_problems`].
///
/// # Errors
///
/// Unknown/ambiguous selector, network/parse/I/O failures.
pub(crate) fn refresh_targets(
    root: &WorkspaceRoot,
    scope: &crate::workspace::Scope,
    problem: Option<&str>,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<Vec<Refreshed>> {
    let targets = select_problems(scope, problem)?;
    // Activity key: single target only, same convention as `ac test`.
    let problem_key = (targets.len() == 1).then(|| targets[0].key());
    let writer = crate::activity::ActivityWriter::begin(root, "get", problem_key.as_deref());
    let result = refresh_targets_inner(root, &targets, &|text| {
        writer.phase(text);
        phase(text);
    });
    if let Err(err) = &result {
        writer.set_error(&err.to_string());
    }
    writer.finish();
    result
}

/// Untracked refresh body; see [`refresh_targets`].
fn refresh_targets_inner(
    root: &WorkspaceRoot,
    targets: &[ProblemRef],
    phase: &(dyn Fn(&str) + Sync),
) -> Result<Vec<Refreshed>> {
    if targets.is_empty() {
        return Err(AppError::usage(
            "no joined problems; run `ac join <contest-or-task>` first",
        ));
    }
    let client = Client::new(root.clone());
    let fetch_targets: Vec<(&str, &str)> =
        targets.iter().map(|p| (p.contest(), p.task())).collect();
    let statements = atcoder::statements(&client, &fetch_targets, phase)?;

    let mut results = Vec::new();
    for (problem, statement) in targets.iter().zip(statements) {
        // The contest package dir is the problem dir's parent.
        let contest_dir = problem
            .dir
            .parent()
            .ok_or_else(|| AppError::env(format!("{} has no parent", problem.dir.display())))?;
        let changed = refresh_problem(contest_dir, &problem.label, &statement)?;
        results.push(Refreshed {
            problem: problem.clone(),
            changed: changed.len(),
        });
    }
    Ok(results)
}
