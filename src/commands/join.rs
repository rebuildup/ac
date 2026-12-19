//! `ac join`: materialize a contest's problems or a single problem.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use crate::atcoder;
use crate::commands::emit;
use crate::error::{AppError, Result};
use crate::http::Client;
use crate::parse::problem::{ProblemStatement, TaskSummary};
use crate::state::{
    WorkspaceState, allocate_slug, find_problem, load_state, require_project, save_state,
};
use crate::ui::{Spinner, Ui};
use crate::workspace::{is_statement_only, materialize_problem};

/// Maximum concurrent statement fetches for `join <contest>`.
const FETCH_WORKERS: usize = 4;

/// Parsed join target.
enum Target {
    /// Whole contest (`abc351`).
    Contest(String),
    /// Single problem (`abc351_a`, problem URL).
    Problem { contest: String, task: String },
}

/// Runs `ac join <target>`.
///
/// # Errors
///
/// Bad target, network/parse failures, project errors.
pub fn run(target: &str, json: bool) -> Result<()> {
    let ui = Ui::detect(json);
    let project = require_project()?;
    let client = Client::new(project.clone());
    let parsed = parse_target(target)?;
    let mut state = load_state(&project)?;
    let mut results: Vec<Value> = Vec::new();

    match parsed {
        Target::Contest(contest) => {
            let spinner = ui.spinner(&format!("preparing {contest}"));
            // Open contests require official registration first.
            let page = atcoder::contest_page(&client, &contest)?;
            if page.registerable {
                client.ensure_authenticated()?;
                match atcoder::register(&client, &contest)? {
                    atcoder::RegisterOutcome::Registered => {
                        if !json {
                            println!("{}", ui.ok(&format!("registered for {contest}")));
                        }
                    }
                    atcoder::RegisterOutcome::AlreadyRegistered => {}
                }
            }
            let tasks = atcoder::task_list(&client, &contest)?;
            spinner.set_phase(format!("fetching {} statements", tasks.len()));
            let statements = fetch_statements(&client, &contest, &tasks, &spinner)?;
            spinner.finish();
            for (task, statement) in tasks.iter().zip(statements) {
                let slug = allocate_slug(&state, &contest, &task.screen_name);
                let scaffold = !is_statement_only(&task.screen_name);
                let materialized = materialize_problem(
                    &project, &mut state, &contest, &statement, &slug, scaffold,
                )?;
                results.push(json!({
                    "slug": slug,
                    "contest": contest,
                    "task": task.screen_name,
                    "url": format!("https://atcoder.jp/contests/{contest}/tasks/{}", task.screen_name),
                    "written": materialized.written,
                    "kept": materialized.kept,
                    "scaffold": scaffold,
                }));
            }
        }
        Target::Problem { contest, task } => {
            let spinner = ui.spinner(&format!("fetching {task}"));
            let statement = atcoder::statement(&client, &contest, &task)?;
            spinner.finish();
            let slug = allocate_slug(&state, &contest, &task);
            let scaffold = !is_statement_only(&task);
            let materialized =
                materialize_problem(&project, &mut state, &contest, &statement, &slug, scaffold)?;
            results.push(json!({
                "slug": slug,
                "contest": contest,
                "task": task,
                "url": format!("https://atcoder.jp/contests/{contest}/tasks/{task}"),
                "written": materialized.written,
                "kept": materialized.kept,
                "scaffold": scaffold,
            }));
        }
    }

    save_state(&project, &state)?;
    emit(json, &json!({ "problems": results }), || {
        for r in &results {
            let url = r["url"].as_str().unwrap_or("");
            println!(
                "joined {} ({} {}) → cases/{}, src/bin/{}.rs",
                r["task"].as_str().unwrap_or("?"),
                r["contest"].as_str().unwrap_or("?"),
                ui.link(url, url),
                r["slug"].as_str().unwrap_or("?"),
                r["slug"].as_str().unwrap_or("?")
            );
        }
        println!("{} problem(s) ready", results.len());
        println!("{}", ui.dim("next: ac test"));
    });
    Ok(())
}

/// Fetches every task statement with up to [`FETCH_WORKERS`]
/// concurrent requests (`std::thread::scope`, no async runtime),
/// reporting `done/total` progress on the spinner.
fn fetch_statements(
    client: &Client,
    contest: &str,
    tasks: &[TaskSummary],
    spinner: &Spinner,
) -> Result<Vec<ProblemStatement>> {
    let total = tasks.len();
    let slots: Vec<Mutex<Option<Result<ProblemStatement>>>> =
        tasks.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..FETCH_WORKERS.min(total.max(1)) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= total {
                        break;
                    }
                    let statement = atcoder::statement(client, contest, &tasks[index].screen_name);
                    *slots[index]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(statement);
                    let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                    spinner.set_phase(format!("fetching statements {finished}/{total}"));
                }
            });
        }
    });
    slots
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .unwrap_or_else(|| {
                    Err(AppError::env(
                        "statement fetch thread did not run".to_owned(),
                    ))
                })
        })
        .collect()
}

fn parse_target(target: &str) -> Result<Target> {
    let trimmed = target.trim();
    if trimmed.contains("://") {
        return parse_url(trimmed);
    }
    if let Some((contest, _)) = trimmed.rsplit_once('_') {
        if valid_slug(contest) && !contest.is_empty() {
            return Ok(Target::Problem {
                contest: contest.to_owned(),
                task: trimmed.to_owned(),
            });
        }
    }
    if valid_slug(trimmed) {
        return Ok(Target::Contest(trimmed.to_owned()));
    }
    Err(AppError::usage(format!(
        "cannot parse join target `{trimmed}`; use a contest id (`abc351`), a task (`abc351_a`), or a problem URL"
    )))
}

fn parse_url(url: &str) -> Result<Target> {
    let path = url
        .split("://")
        .nth(1)
        .map(|rest| rest.split('/').skip(1).collect::<Vec<_>>().join("/"))
        .unwrap_or_default();
    let segments: Vec<&str> = path.split('/').collect();
    // expect: contests / {contest} / tasks / {task}
    if segments.len() >= 4 && segments[0] == "contests" && segments[2] == "tasks" {
        let contest = segments[1];
        let task = segments[3];
        if valid_slug(contest) && valid_slug(task) {
            return Ok(Target::Problem {
                contest: contest.to_owned(),
                task: task.to_owned(),
            });
        }
    }
    Err(AppError::usage(format!(
        "unsupported URL `{url}`; expected https://atcoder.jp/contests/<contest>/tasks/<task>"
    )))
}

fn valid_slug(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Re-export for callers that resolve problem selectors.
#[allow(dead_code)]
pub(crate) fn resolve<'a>(
    state: &'a WorkspaceState,
    selector: &str,
) -> Result<(&'a str, &'a crate::state::ProblemEntry)> {
    find_problem(state, selector)
        .ok_or_else(|| AppError::usage(format!("no joined problem matches `{selector}`")))
}
