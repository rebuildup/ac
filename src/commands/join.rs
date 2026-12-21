//! `ac join`: materialize a contest's problems or a single problem
//! into `<contest>/<label>/` directories (design doc §5.2).

use serde_json::{Value, json};

use crate::atcoder;
use crate::commands::emit;
use crate::error::{AppError, Result};
use crate::http::Client;
use crate::parse::problem::ProblemStatement;
use crate::state::{WorkspaceRoot, lock_state};
use crate::ui::Ui;
use crate::workspace::manifest::{ensure_bin, ensure_package};
use crate::workspace::materialize::{Materialized, is_statement_only, materialize_problem};
use crate::workspace::{ContestProject, normalize_label};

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
    /// Problem directory label (`a`, `ex`, …).
    pub label: String,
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
    /// Whether a `main.rs` scaffold was created.
    pub scaffold: bool,
}

/// Runs `ac join <target>`.
///
/// # Errors
///
/// Bad target, network/parse failures, workspace errors.
pub fn run(target: &str, json: bool) -> Result<()> {
    let ui = Ui::detect(json);
    let root = crate::workspace::require_root()?;
    let spinner = ui.spinner(&format!("joining {target}"));
    let joined = join_target(&root, target, &|phase| spinner.set_phase(phase), &|note| {
        if !json {
            spinner.println(&ui.ok(note));
        }
    })?;
    spinner.finish();

    let results: Vec<Value> = joined
        .iter()
        .map(|j| {
            json!({
                "label": j.label,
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
                "joined {} ({} {}) → {}/{}/main.rs",
                j.task,
                j.contest,
                ui.link(&j.url, &j.url),
                j.contest,
                j.label
            );
        }
        println!("{} problem(s) ready", joined.len());
        println!("{}", ui.dim("next: cd <contest>/<label> && ac test"));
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
/// Bad target, network/parse failures, workspace errors.
pub(crate) fn join_target(
    root: &WorkspaceRoot,
    target: &str,
    phase: &(dyn Fn(&str) + Sync),
    note: &(dyn Fn(&str) + Sync),
) -> Result<Vec<JoinedProblem>> {
    let writer = crate::activity::ActivityWriter::begin(root, "join", None);
    let result = join_target_inner(
        root,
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

/// One fetched problem awaiting the locked commit.
struct PendingItem {
    /// Directory label (normalized official label).
    label: String,
    /// Task screen name (`abc351_a`).
    task: String,
    /// Parsed statement used for materialization.
    statement: ProblemStatement,
}

/// Fetched join payload produced outside the workspace lock.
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
        /// Directory label.
        label: String,
        /// Parsed statement.
        statement: ProblemStatement,
    },
}

/// Untracked join body; see [`join_target`].
fn join_target_inner(
    root: &WorkspaceRoot,
    target: &str,
    phase: &(dyn Fn(&str) + Sync),
    note: &(dyn Fn(&str) + Sync),
) -> Result<Vec<JoinedProblem>> {
    // First real workspace use materializes the default config so CLI
    // and TUI share one settings file from the start.
    if !root.config_file().exists() {
        let _ = crate::config::save_config(root, &crate::config::Config::default());
    }
    let client = Client::new(root.clone());
    let parsed = parse_target(target)?;

    // Network phase runs outside the workspace lock so concurrent
    // joins only serialize on the fast commit below.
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
            let fetch_targets: Vec<(&str, &str)> = tasks
                .iter()
                .map(|task| (contest.as_str(), task.screen_name.as_str()))
                .collect();
            let statements = atcoder::statements(&client, &fetch_targets, phase)?;
            let items = tasks
                .iter()
                .zip(statements)
                .map(|(task, statement)| PendingItem {
                    label: label_for(&task.screen_name, Some(task.label.as_str())),
                    task: task.screen_name.clone(),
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
                task: task.clone(),
                label: label_for(&task, None),
                statement,
            }
        }
    };
    commit_joins(root, pending)
}

/// Directory label for a task: the official table label when known
/// (`A` → `a`), else the trailing `_`-separated component of the
/// screen name (`abc351_ex` → `ex`).
fn label_for(screen_name: &str, official: Option<&str>) -> String {
    let raw = official
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                screen_name
                    .rsplit('_')
                    .next()
                    .unwrap_or(screen_name)
                    .to_owned()
            },
            str::to_owned,
        );
    normalize_label(&raw).unwrap_or_else(|_| "problem".to_owned())
}

/// Applies a fetched join under the workspace lock: ensure the
/// contest package, register `[[bin]]` targets, materialize problem
/// directories.
fn commit_joins(root: &WorkspaceRoot, pending: PendingJoin) -> Result<Vec<JoinedProblem>> {
    let _lock = lock_state(root)?;
    let (contest, items) = match pending {
        PendingJoin::Contest { contest, items } => (contest, items),
        PendingJoin::Problem {
            contest,
            task,
            label,
            statement,
        } => (
            contest,
            vec![PendingItem {
                label,
                task,
                statement,
            }],
        ),
    };
    let contest_dir = contest_dir_for(root, &contest);
    let project = ensure_package(&contest_dir, &contest)?;
    check_standalone_contest(root, &project, &contest)?;

    let mut results = Vec::new();
    for item in items {
        ensure_bin(&project.dir, &item.label)?;
        let scaffold = !is_statement_only(&item.task);
        let materialized = materialize_problem(&project, &item.statement, &item.label, scaffold)?;
        results.push(joined_row(
            &contest,
            &item.task,
            &item.label,
            scaffold,
            materialized,
        ));
    }
    Ok(results)
}

/// Directory the contest package lives in. Collection roots get
/// `<root>/<contest>`; a standalone contest root is its own package
/// (the join must name the same contest).
fn contest_dir_for(root: &WorkspaceRoot, contest: &str) -> std::path::PathBuf {
    if crate::workspace::is_contest_package(&root.root) {
        return root.root.clone();
    }
    root.root.join(contest)
}

/// In a standalone contest root, `problem.json` already fixes the
/// official contest id; joining a different contest would mix two
/// contests in one package.
fn check_standalone_contest(
    root: &WorkspaceRoot,
    project: &ContestProject,
    contest: &str,
) -> Result<()> {
    if project.dir != root.root {
        return Ok(());
    }
    let official = project.official_contest();
    if official != contest {
        return Err(AppError::usage(format!(
            "this directory is a standalone contest project for `{official}`; join `{contest}` from a collection root instead"
        )));
    }
    Ok(())
}

fn joined_row(
    contest: &str,
    task: &str,
    label: &str,
    scaffold: bool,
    m: Materialized,
) -> JoinedProblem {
    JoinedProblem {
        label: label.to_owned(),
        contest: contest.to_owned(),
        task: task.to_owned(),
        url: format!("https://atcoder.jp/contests/{contest}/tasks/{task}"),
        written: m.written.len(),
        kept: m.kept.len(),
        scaffold,
    }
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

    #[test]
    fn label_prefers_official_then_screen_suffix() {
        assert_eq!(label_for("abc351_a", Some("A")), "a");
        assert_eq!(label_for("abc351_ex", None), "ex");
        assert_eq!(label_for("tenka1-1_c", None), "c");
        assert_eq!(label_for("abc351_a", Some("  ")), "a");
    }
}
