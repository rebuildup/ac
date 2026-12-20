//! `ac get`: re-fetch statement and samples for joined problems.

use serde_json::json;

use crate::atcoder;
use crate::commands::emit;
use crate::error::{AppError, Result};
use crate::http::Client;
use crate::state::{ProblemEntry, Project, load_state, require_project, resolve_problem};
use crate::ui::Ui;
use crate::workspace::materialize::refresh_problem;

/// One problem refreshed by [`refresh_targets`].
#[derive(Debug)]
pub(crate) struct Refreshed {
    /// Workspace slug.
    pub slug: String,
    /// `AtCoder` contest id.
    pub contest: String,
    /// Task screen name.
    pub task: String,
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
    let project = require_project()?;
    let spinner = ui.spinner("fetching statements");
    let refreshed = refresh_targets(&project, problem, &|phase| spinner.set_phase(phase))?;
    spinner.finish();
    let results: Vec<serde_json::Value> = refreshed
        .iter()
        .map(|r| {
            json!({
                "slug": r.slug,
                "contest": r.contest,
                "task": r.task,
                "changed": r.changed,
            })
        })
        .collect();
    emit(json, &json!({ "problems": results }), || {
        for r in &refreshed {
            println!("{}: {} file(s) updated", ui.cyan(&r.slug), r.changed);
        }
    });
    Ok(())
}

/// Core refresh logic shared by the CLI and the TUI worker.
///
/// # Errors
///
/// Unknown selector, network/parse/I/O failures.
pub(crate) fn refresh_targets(
    project: &Project,
    problem: Option<&str>,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<Vec<Refreshed>> {
    let slug = problem.and_then(|selector| {
        load_state(project).ok().and_then(|state| {
            resolve_problem(&state, selector)
                .ok()
                .map(|(slug, _)| slug.to_owned())
        })
    });
    let writer = crate::activity::ActivityWriter::begin(project, "get", slug.as_deref());
    let result = refresh_targets_inner(project, problem, &|text| {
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
    project: &Project,
    problem: Option<&str>,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<Vec<Refreshed>> {
    let state = load_state(project)?;
    let client = Client::new(project.clone());
    let targets: Vec<(String, ProblemEntry)> = match problem {
        Some(selector) => {
            let (slug, entry) = resolve_problem(&state, selector)?;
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

    // Statements fetch concurrently (same worker pool as `ac join`);
    // disk materialization stays sequential and in target order.
    let fetch_targets: Vec<(&str, &str)> = targets
        .iter()
        .map(|(_, entry)| (entry.contest.as_str(), entry.task.as_str()))
        .collect();
    let statements = atcoder::statements(&client, &fetch_targets, phase)?;

    let mut results = Vec::new();
    for ((slug, entry), statement) in targets.iter().zip(statements) {
        let changed = refresh_problem(project, slug, &statement)?;
        results.push(Refreshed {
            slug: slug.clone(),
            contest: entry.contest.clone(),
            task: entry.task.clone(),
            changed: changed.len(),
        });
    }
    Ok(results)
}
