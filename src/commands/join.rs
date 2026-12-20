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
    Project, WorkspaceState, allocate_slug, find_problem, load_state, require_project, save_state,
};
use crate::ui::Ui;
use crate::workspace::{Materialized, is_statement_only, materialize_problem};

/// Maximum concurrent statement fetches for `join <contest>`.
const FETCH_WORKERS: usize = 4;

/// Parsed join target.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// Whole contest (`abc351`).
    Contest(String),
    /// Single problem (`abc351_a`, problem URL).
    Problem { contest: String, task: String },
}

/// One problem materialized by [`join_target`].
#[derive(Debug)]
pub(crate) struct JoinedProblem {
    /// Workspace slug (`cases/<slug>/`, `src/bin/<slug>.rs`).
    pub slug: String,
    /// `AtCoder` contest id.
    pub contest: String,
    /// Task screen name.
    pub task: String,
    /// Canonical statement URL.
    pub url: String,
    /// Files written by materialization.
    pub written: usize,
    /// Existing files kept.
    pub kept: usize,
    /// Whether a `src/bin` scaffold was created.
    pub scaffold: bool,
}

/// Runs `ac join <target>`.
///
/// # Errors
///
/// Bad target, network/parse failures, project errors.
pub fn run(target: &str, json: bool) -> Result<()> {
    let ui = Ui::detect(json);
    let project = require_project()?;
    let spinner = ui.spinner(&format!("joining {target}"));
    let joined = join_target(
        &project,
        target,
        &|phase| spinner.set_phase(phase),
        &|note| {
            if !json {
                spinner.println(&ui.ok(note));
            }
        },
    )?;
    spinner.finish();

    let results: Vec<Value> = joined
        .iter()
        .map(|j| {
            json!({
                "slug": j.slug,
                "contest": j.contest,
                "task": j.task,
                "url": j.url,
                "written": j.written,
                "kept": j.kept,
                "scaffold": j.scaffold,
            })
        })
        .collect();
    emit(json, &json!({ "problems": results }), || {
        for j in &joined {
            println!(
                "joined {} ({} {}) → cases/{}, src/bin/{}.rs",
                j.task,
                j.contest,
                ui.link(&j.url, &j.url),
                j.slug,
                j.slug
            );
        }
        println!("{} problem(s) ready", joined.len());
        println!("{}", ui.dim("next: ac test"));
    });
    Ok(())
}

/// Core join logic shared by the CLI and the TUI worker.
///
/// `phase` receives progress text (`fetching statements 3/8`), `note`
/// one-shot human notices (`registered for abc351`). Both may be
/// called from scoped worker threads, so they must be `Sync`.
///
/// # Errors
///
/// Bad target, network/parse failures, project errors.
pub(crate) fn join_target(
    project: &Project,
    target: &str,
    phase: &(dyn Fn(&str) + Sync),
    note: &(dyn Fn(&str) + Sync),
) -> Result<Vec<JoinedProblem>> {
    let writer = crate::activity::ActivityWriter::begin(project, "join", None);
    let result = join_target_inner(
        project,
        target,
        &|text| {
            writer.phase(text);
            phase(text);
        },
        &|text| {
            writer.notice(text);
            note(text);
        },
    );
    if let Err(err) = &result {
        writer.set_error(&err.to_string());
    }
    writer.finish();
    result
}

/// One fetched problem awaiting the locked state commit.
struct PendingItem {
    /// Task screen name (`abc351_a`) used for slug allocation.
    screen_name: String,
    /// Parsed statement used for materialization.
    statement: ProblemStatement,
}

/// Fetched join payload produced outside the state lock.
enum PendingJoin {
    /// Whole contest: every task statement already fetched.
    Contest {
        /// `AtCoder` contest id.
        contest: String,
        /// Tasks paired with their statements.
        items: Vec<PendingItem>,
    },
    /// Single problem.
    Problem {
        /// `AtCoder` contest id.
        contest: String,
        /// Task screen name.
        task: String,
        /// Parsed statement.
        statement: ProblemStatement,
    },
}

/// Untracked join body; see [`join_target`].
fn join_target_inner(
    project: &Project,
    target: &str,
    phase: &(dyn Fn(&str) + Sync),
    note: &(dyn Fn(&str) + Sync),
) -> Result<Vec<JoinedProblem>> {
    // First real workspace use materializes the default config so CLI
    // and TUI share one settings file from the start.
    if !project.config_file().exists() {
        let _ = crate::config::save_config(project, &crate::config::Config::default());
    }
    let client = Client::new(project.clone());
    let parsed = parse_target(target)?;

    // Network phase runs outside the state lock so concurrent joins
    // only serialize on the fast commit below.
    let pending = match parsed {
        Target::Contest(contest) => {
            phase(&format!("preparing {contest}"));
            // Open contests require official registration first.
            let page = atcoder::contest_page(&client, &contest)?;
            if page.registerable {
                client.ensure_authenticated()?;
                match atcoder::register(&client, &contest)? {
                    atcoder::RegisterOutcome::Registered => {
                        note(&format!("registered for {contest}"));
                    }
                    atcoder::RegisterOutcome::AlreadyRegistered => {}
                }
            }
            let tasks = atcoder::task_list(&client, &contest)?;
            phase(&format!("fetching {} statements", tasks.len()));
            let statements = fetch_statements(&client, &contest, &tasks, phase)?;
            let items = tasks
                .iter()
                .zip(statements)
                .map(|(task, statement)| PendingItem {
                    screen_name: task.screen_name.clone(),
                    statement,
                })
                .collect();
            PendingJoin::Contest { contest, items }
        }
        Target::Problem { contest, task } => {
            phase(&format!("fetching {task}"));
            let statement = atcoder::statement(&client, &contest, &task)?;
            PendingJoin::Problem {
                contest,
                task,
                statement,
            }
        }
    };
    commit_joins(project, pending)
}

/// Applies a fetched join under the inter-process state lock:
/// `load_state` → slug allocation → materialize → `save_state` is a
/// read-modify-write that concurrent `ac join` processes (CLI panes,
/// TUI workers, watch-join) would otherwise lose updates on.
fn commit_joins(project: &Project, pending: PendingJoin) -> Result<Vec<JoinedProblem>> {
    let _state_lock = crate::state::lock_state(project)?;
    let mut state = load_state(project)?;
    let mut results = Vec::new();
    match pending {
        PendingJoin::Contest { contest, items } => {
            for item in items {
                let slug = allocate_slug(&state, &contest, &item.screen_name);
                let scaffold = !is_statement_only(&item.screen_name);
                let materialized = materialize_problem(
                    project,
                    &mut state,
                    &contest,
                    &item.statement,
                    &slug,
                    scaffold,
                )?;
                results.push(joined_row(
                    &contest,
                    &item.statement.task,
                    &slug,
                    scaffold,
                    materialized,
                ));
            }
        }
        PendingJoin::Problem {
            contest,
            task,
            statement,
        } => {
            let slug = allocate_slug(&state, &contest, &task);
            let scaffold = !is_statement_only(&task);
            let materialized =
                materialize_problem(project, &mut state, &contest, &statement, &slug, scaffold)?;
            results.push(joined_row(&contest, &task, &slug, scaffold, materialized));
        }
    }
    save_state(project, &state)?;
    Ok(results)
}

fn joined_row(
    contest: &str,
    task: &str,
    slug: &str,
    scaffold: bool,
    m: Materialized,
) -> JoinedProblem {
    JoinedProblem {
        slug: slug.to_owned(),
        contest: contest.to_owned(),
        task: task.to_owned(),
        url: format!("https://atcoder.jp/contests/{contest}/tasks/{task}"),
        written: m.written.len(),
        kept: m.kept.len(),
        scaffold,
    }
}

/// Fetches every task statement with up to [`FETCH_WORKERS`]
/// concurrent requests (`std::thread::scope`, no async runtime),
/// reporting `done/total` progress through `phase`.
fn fetch_statements(
    client: &Client,
    contest: &str,
    tasks: &[TaskSummary],
    phase: &(dyn Fn(&str) + Sync),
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
                    phase(&format!("fetching statements {finished}/{total}"));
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
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = authority.split([':', '?', '#']).next().unwrap_or(authority);
    if host != "atcoder.jp" && host != "www.atcoder.jp" {
        return Err(AppError::usage(format!(
            "unsupported join URL host `{host}`; expected atcoder.jp"
        )));
    }
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match segments.as_slice() {
        ["contests", contest] if valid_slug(contest) => Ok(Target::Contest((*contest).to_owned())),
        ["contests", contest, "tasks", task] if valid_slug(contest) && valid_slug(task) => {
            Ok(Target::Problem {
                contest: (*contest).to_owned(),
                task: (*task).to_owned(),
            })
        }
        _ => Err(AppError::usage(format!(
            "unsupported URL `{url}`; expected https://atcoder.jp/contests/<contest> or https://atcoder.jp/contests/<contest>/tasks/<task>"
        ))),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contest_url_joins_whole_contest() {
        assert_eq!(
            parse_target("https://atcoder.jp/contests/abc351").expect("contest url"),
            Target::Contest("abc351".to_owned())
        );
        assert_eq!(
            parse_target("https://atcoder.jp/contests/abc351/").expect("trailing slash"),
            Target::Contest("abc351".to_owned())
        );
    }

    #[test]
    fn task_url_ignores_query_and_fragment() {
        assert_eq!(
            parse_target("https://atcoder.jp/contests/abc351/tasks/abc351_a?lang=ja#foo")
                .expect("task url"),
            Target::Problem {
                contest: "abc351".to_owned(),
                task: "abc351_a".to_owned(),
            }
        );
    }

    #[test]
    fn foreign_host_is_rejected() {
        assert!(parse_target("https://example.com/contests/abc351/tasks/abc351_a").is_err());
    }

    #[test]
    fn deep_and_malformed_paths_are_rejected() {
        assert!(parse_target("https://atcoder.jp/contests/abc351/submissions").is_err());
        assert!(parse_target("https://atcoder.jp/").is_err());
    }
}
