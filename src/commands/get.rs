//! `ac get`: re-fetch statement and samples for joined problems.

use serde_json::json;

use crate::atcoder;
use crate::commands::emit;
use crate::error::{AppError, Result};
use crate::http::Client;
use crate::state::{ProblemEntry, find_problem, load_state, require_project};
use crate::ui::Ui;
use crate::workspace::refresh_problem;

/// Runs `ac get [problem]`.
///
/// # Errors
///
/// Unknown selector, network/parse/I/O failures.
pub fn run(problem: Option<&str>, json: bool) -> Result<()> {
    let ui = Ui::detect(json);
    let project = require_project()?;
    let state = load_state(&project)?;
    let client = Client::new(project.clone());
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

    let spinner = ui.spinner("fetching statements");
    let mut results = Vec::new();
    for (index, (slug, entry)) in targets.iter().enumerate() {
        spinner.set_phase(format!(
            "fetching {} ({}/{})",
            entry.task,
            index + 1,
            targets.len()
        ));
        let statement = atcoder::statement(&client, &entry.contest, &entry.task)?;
        let changed = refresh_problem(&project, slug, &statement)?;
        results.push(json!({
            "slug": slug,
            "contest": entry.contest,
            "task": entry.task,
            "changed": changed,
        }));
    }
    spinner.finish();
    emit(json, &json!({ "problems": results }), || {
        for r in &results {
            let changed = r["changed"].as_array().map_or(0, Vec::len);
            println!(
                "{}: {} file(s) updated",
                ui.cyan(r["slug"].as_str().unwrap_or("?")),
                changed
            );
        }
    });
    Ok(())
}
