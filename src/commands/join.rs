//! `atc join`: materialize a contest's problems or a single problem
//! into `src/<label>.rs` + `cases/<label>/` (design doc §5.2).

use serde_json::{Value, json};

use self::commit::{PendingItem, PendingJoin, commit_joins};
use self::target::{Target, label_for, parse_target};
use crate::atcoder;
use crate::commands::emit;
use crate::error::Result;
use crate::http::Client;
use crate::state::WorkspaceRoot;
use crate::ui::Ui;

mod commit;
mod target;
#[cfg(test)]
mod tests;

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
    /// Whether a `src/<label>.rs` scaffold was created.
    pub scaffold: bool,
}

/// Runs `atc join <target>`.
///
/// # Errors
///
/// Bad target, network/parse failures, workspace errors.
pub fn run(target: &str, json: bool) -> Result<()> {
    let ui = Ui::detect(json);
    let root = crate::workspace::require_root()?;
    let spinner = ui.spinner(&format!("joining {target}"));
    let joined = join_target(&root, target, &|phase| spinner.set_phase(phase), &|note| {
        if note.starts_with("warning:") {
            eprintln!("{note}");
        } else if !json {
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
        let cwd = std::env::current_dir().ok();
        for j in &joined {
            let url = ui.link(&j.url, &j.url);
            if j.scaffold {
                let source = commit::contest_dir_for(&root, &j.contest)
                    .join("src")
                    .join(format!("{}.rs", j.label));
                let path = cwd
                    .as_ref()
                    .and_then(|dir| source.strip_prefix(dir).ok())
                    .unwrap_or(&source);
                println!("joined {} ({url}) → edit {}", j.task, path.display());
            } else {
                println!("joined {} ({url}) → statement only", j.task);
            }
        }
        println!("{} problem(s) ready", joined.len());
        if let Some(j) = joined.iter().find(|j| j.scaffold) {
            let selector = format!("{}/{}", j.contest, j.task);
            let in_scope = crate::workspace::scope::scope_here(&root)
                .and_then(|scope| crate::workspace::scope::select_problem(&scope, Some(&selector)))
                .is_ok();
            if in_scope {
                println!("after editing, run: atc test {selector}");
            } else {
                println!(
                    "after editing, run from {}:\n  atc test {selector}",
                    root.root.display()
                );
            }
        }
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
    // Legacy flat-layout roots are refused before *any* side effect
    // of the shared entry — no activity record, no default config,
    // no network. `commit_joins` re-checks under the lock as
    // defense in depth (design doc §5.6).
    if crate::workspace::is_legacy_layout(&root.root) {
        return Err(legacy_layout_error(root));
    }
    // The replaced v2.0.0 problem layout is refused the same way:
    // detection only, never an in-place migration (design doc §5.5).
    if let Some(dir) = crate::workspace::previous_layout_package(root) {
        return Err(crate::workspace::previous_layout_error(&dir));
    }
    crate::bridge::ensure_state(root);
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
    let pending =
        match parsed {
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
                    .map(|(task, statement)| {
                        Ok(PendingItem {
                            label: label_for(&task.screen_name, &task.label)?,
                            task: task.screen_name.clone(),
                            statement,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                PendingJoin::Contest { contest, items }
            }
            Target::Problem { contest, task } => {
                phase(&format!("fetching {task}"));
                // Fetch the contest's task table too: the official label
                // keeps single-task joins on the same directory names as
                // whole-contest joins, and membership confirms the task
                // really belongs to this contest.
                let tasks = atcoder::task_list(&client, &contest)?;
                let official = tasks.iter().find(|t| t.screen_name == task).ok_or_else(|| {
                crate::error::AppError::usage(format!(
                    "task `{task}` is not listed in contest `{contest}`'s official task table"
                ))
            })?;
                let label = label_for(&official.screen_name, &official.label)?;
                let statement = atcoder::statement(&client, &contest, &task)?;
                PendingJoin::Problem {
                    contest,
                    task: task.clone(),
                    label,
                    statement,
                }
            }
        };
    let contest_env = if pending.needs_new_package(root) {
        phase("checking official Rust environment");
        Some(crate::rust_env::for_join(root, pending.contest(), note)?)
    } else {
        None
    };
    commit_joins(root, pending, contest_env.as_ref())
}

/// Shared legacy-layout refusal for [`join_target`] and
/// [`commit::commit_joins`].
pub(super) fn legacy_layout_error(root: &WorkspaceRoot) -> crate::error::AppError {
    crate::error::AppError::usage(format!(
        "{} uses the retired flat layout (.atc/state.json + root Cargo.toml); join from a new collection directory instead",
        root.root.display()
    ))
}
