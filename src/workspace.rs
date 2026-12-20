//! Workspace layout: `ac init` scaffolding and problem
//! materialization (`cases/<slug>/`, `src/bin/<slug>.rs`).
//!
//! The layout is the single-package structure of design doc §5:
//! root `Cargo.toml` + `src/bin/<slug>.rs` per problem +
//! `cases/<slug>/` per problem + `.ac/` state. Nothing outside the
//! project directory is touched.

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result, io};
use crate::parse::problem::ProblemStatement;
use crate::state::{ProblemEntry, Project, WorkspaceState};

/// Files `ac init` creates, relative to the project root.
const INIT_FILES: &[(&str, &str)] = &[
    (
        "Cargo.toml",
        "[package]\nname = \"workspace\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n\n[workspace]\n",
    ),
    (
        "src/lib.rs",
        "//! ac workspace — problem solutions live in `src/bin/<slug>.rs`.\n",
    ),
    (".gitignore", "/target\n"),
    (
        ".ac/.gitignore",
        "credentials/\nbridge.json\nactivities/\nresults/\ncache/\nstate.lock\n",
    ),
    (".ac/state.json", "{\n  \"problems\": {}\n}\n"),
];

/// Rust template written to `src/bin/<slug>.rs` on join (never
/// overwrites an existing file).
const BIN_TEMPLATE: &str = "use std::io::{self, Read};\n\nfn main() {\n    let mut input = String::new();\n    io::stdin().read_to_string(&mut input).unwrap();\n    // TODO: read the problem input and solve it.\n}\n";

/// Result of [`init_project`].
#[derive(Debug)]
pub struct InitOutcome {
    /// Project root that was initialized.
    pub root: PathBuf,
    /// `true` when files were created; `false` when already present
    /// and left untouched.
    pub created: bool,
}

/// Initializes the single-package workspace under `dir`.
///
/// `cases/<slug>/meta.json`: statement-derived I/O constraints and
/// sample count, shown by the dashboard's active-problem header.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProblemMeta {
    /// Execution time limit text (e.g. `2000 ms`).
    #[serde(default)]
    pub time_limit: Option<String>,
    /// Memory limit text.
    #[serde(default)]
    pub memory_limit: Option<String>,
    /// Number of sample cases materialized.
    #[serde(default)]
    pub samples: usize,
    /// Point score from the statement (`Score: N points`), when the
    /// contest is scored. Shown as the live-contest rail badge.
    #[serde(default)]
    pub points: Option<i64>,
}

/// Fails when `dir` already contains a `Cargo.toml` or `.ac/` — `ac`
/// never adopts foreign projects.
///
/// # Errors
///
/// [`AppError::usage`] on existing project markers; I/O failures.
pub fn init_project(dir: &Path) -> Result<InitOutcome> {
    let root = dir.to_path_buf();
    if root.join("Cargo.toml").exists() || root.join(".ac").exists() {
        return Err(AppError::usage(format!(
            "{} already looks like an ac/cargo project; run `ac init` in an empty directory",
            root.display()
        )));
    }
    fs::create_dir_all(&root).map_err(|e| io(&root, e))?;
    let mut created = false;
    for (rel, contents) in INIT_FILES {
        let path = root.join(rel);
        if path.exists() {
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
        }
        fs::write(&path, contents).map_err(|e| io(&path, e))?;
        created = true;
    }
    fs::create_dir_all(root.join("src/bin")).map_err(|e| io(&root.join("src/bin"), e))?;
    fs::create_dir_all(root.join("cases")).map_err(|e| io(&root.join("cases"), e))?;
    fs::create_dir_all(root.join(".ac/credentials"))
        .map_err(|e| io(&root.join(".ac/credentials"), e))?;
    Ok(InitOutcome { root, created })
}

/// What [`materialize_problem`] wrote.
#[derive(Debug, Default)]
pub struct Materialized {
    /// Files written (paths relative to project root).
    pub written: Vec<String>,
    /// Existing files left untouched (join never clobbers).
    pub kept: Vec<String>,
}

/// Writes `cases/<slug>/` and `src/bin/<slug>.rs` for one problem.
/// Existing files are kept (reported in [`Materialized::kept`]); use
/// [`refresh_problem`] via `ac get` to overwrite.
///
/// # Errors
///
/// I/O or serialization failures.
pub fn materialize_problem(
    project: &Project,
    state: &mut WorkspaceState,
    contest: &str,
    statement: &ProblemStatement,
    slug: &str,
    scaffold: bool,
) -> Result<Materialized> {
    let entry = ProblemEntry {
        contest: contest.to_owned(),
        task: statement.task.clone(),
        url: format!(
            "https://atcoder.jp/contests/{contest}/tasks/{}",
            statement.task
        ),
        slug: slug.to_owned(),
    };
    state.problems.insert(slug.to_owned(), entry);

    let mut out = Materialized::default();
    let case_dir = project.cases_dir().join(slug);
    fs::create_dir_all(&case_dir).map_err(|e| io(&case_dir, e))?;

    let problem_md = render_problem_md(statement);
    write_or_keep(
        &case_dir.join("problem.md"),
        problem_md.as_bytes(),
        &mut out,
    )?;

    let localized = crate::parse::problem::select_statement(statement, None)
        .ok_or_else(|| AppError::env("statement has no language sections".to_owned()))?;
    for (index, sample) in localized.samples.iter().enumerate() {
        let n = index + 1;
        write_or_keep(
            &case_dir.join(format!("sample_{n}.in")),
            sample.input.as_bytes(),
            &mut out,
        )?;
        write_or_keep(
            &case_dir.join(format!("sample_{n}.out")),
            sample.output.as_bytes(),
            &mut out,
        )?;
    }

    let meta = problem_meta(statement);
    write_or_keep(
        &case_dir.join("meta.json"),
        serde_json::to_string_pretty(&meta)
            .map_err(|e| AppError::env(format!("cannot serialize meta.json: {e}")))?
            .as_bytes(),
        &mut out,
    )?;

    if scaffold {
        let bin_path = project.src_bin_dir().join(format!("{slug}.rs"));
        write_or_keep(&bin_path, BIN_TEMPLATE.as_bytes(), &mut out)?;
    }
    Ok(out)
}

/// Overwrites `cases/<slug>/` files with fresh statement data
/// (`ac get`). Returns the list of changed relative paths.
///
/// # Errors
///
/// I/O failures.
pub fn refresh_problem(
    project: &Project,
    slug: &str,
    statement: &ProblemStatement,
) -> Result<Vec<String>> {
    let case_dir = project.cases_dir().join(slug);
    fs::create_dir_all(&case_dir).map_err(|e| io(&case_dir, e))?;
    let mut changed = Vec::new();
    write_if_changed(
        &case_dir.join("problem.md"),
        render_problem_md(statement).as_bytes(),
        &mut changed,
    )?;
    let localized = crate::parse::problem::select_statement(statement, None)
        .ok_or_else(|| AppError::env("statement has no language sections".to_owned()))?;
    for (index, sample) in localized.samples.iter().enumerate() {
        let n = index + 1;
        write_if_changed(
            &case_dir.join(format!("sample_{n}.in")),
            sample.input.as_bytes(),
            &mut changed,
        )?;
        write_if_changed(
            &case_dir.join(format!("sample_{n}.out")),
            sample.output.as_bytes(),
            &mut changed,
        )?;
    }
    let meta = problem_meta(statement);
    write_if_changed(
        &case_dir.join("meta.json"),
        serde_json::to_string_pretty(&meta)
            .map_err(|e| AppError::env(format!("cannot serialize meta.json: {e}")))?
            .as_bytes(),
        &mut changed,
    )?;
    Ok(changed)
}

/// Builds `meta.json` content from a parsed statement.
fn problem_meta(statement: &ProblemStatement) -> ProblemMeta {
    let samples = crate::parse::problem::select_statement(statement, None)
        .map_or(0, |localized| localized.samples.len());
    ProblemMeta {
        time_limit: statement.time_limit.clone(),
        memory_limit: statement.memory_limit.clone(),
        samples,
        points: statement.score,
    }
}

fn write_or_keep(path: &Path, bytes: &[u8], out: &mut Materialized) -> Result<()> {
    if path.exists() {
        out.kept.push(display_rel(path));
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
    }
    fs::write(path, bytes).map_err(|e| io(path, e))?;
    out.written.push(display_rel(path));
    Ok(())
}

fn write_if_changed(path: &Path, bytes: &[u8], changed: &mut Vec<String>) -> Result<()> {
    if let Ok(existing) = fs::read(path) {
        if existing == bytes {
            return Ok(());
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
    }
    fs::write(path, bytes).map_err(|e| io(path, e))?;
    changed.push(display_rel(path));
    Ok(())
}

fn display_rel(path: &Path) -> String {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    match path.parent().and_then(|p| p.file_name()) {
        Some(dir) => format!("{}/{name}", dir.to_string_lossy()),
        None => name,
    }
}

/// Renders `problem.md`: title, limits, sections, and fenced samples.
fn render_problem_md(statement: &ProblemStatement) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {} {}\n\n", statement.contest, statement.task));
    out.push_str(&format!(
        "Source: https://atcoder.jp/contests/{}/tasks/{}\n\n",
        statement.contest, statement.task
    ));
    if let Some(score) = statement.score {
        out.push_str(&format!("Score: {score} points\n\n"));
    }
    if statement.time_limit.is_some() || statement.memory_limit.is_some() {
        out.push_str(&format!(
            "Time Limit: {} / Memory Limit: {}\n\n",
            statement.time_limit.as_deref().unwrap_or("-"),
            statement.memory_limit.as_deref().unwrap_or("-")
        ));
    }
    let Some(localized) = crate::parse::problem::select_statement(statement, None) else {
        return out;
    };
    for section in &localized.sections {
        out.push_str(&format!(
            "## {}\n\n{}\n\n",
            section.title, section.body_text
        ));
    }
    for (index, sample) in localized.samples.iter().enumerate() {
        let n = index + 1;
        out.push_str(&format!(
            "### Sample Input {n}\n\n```\n{}\n```\n\n### Sample Output {n}\n\n```\n{}\n```\n\n",
            sample.input.trim_end(),
            sample.output.trim_end()
        ));
    }
    out
}

/// `true` for exhibition/practice tasks that get a statement but no
/// solution scaffold (`_ex` suffix, e.g. `abc351_ex`).
#[must_use]
pub fn is_statement_only(task: &str) -> bool {
    task.rsplit('_').next() == Some("ex") || task.ends_with("_ex")
}

/// Orders case input paths so numbers inside file names compare
/// numerically: `sample_2.in` precedes `sample_10.in`. Both `ac test`
/// and the TUI inspector sort with this so case numbers match the
/// `AtCoder` sample numbers even with 10+ samples.
#[must_use]
pub(crate) fn compare_case_inputs(a: &Path, b: &Path) -> Ordering {
    natural_cmp(case_file_name(a), case_file_name(b))
        .then_with(|| case_file_name(a).cmp(case_file_name(b)))
}

fn case_file_name(p: &Path) -> &str {
    p.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// Natural-order string compare: ASCII digit runs compare by numeric
/// value, all other characters compare lexically.
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ac = a.chars().peekable();
    let mut bc = b.chars().peekable();
    loop {
        match (ac.peek().copied(), bc.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let ord = cmp_digit_run(&mut ac, &mut bc);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = x.cmp(&y);
                if ord != Ordering::Equal {
                    return ord;
                }
                ac.next();
                bc.next();
            }
        }
    }
}

/// Consumes the digit run at each iterator head and compares the runs
/// by numeric value, ignoring leading zeros.
fn cmp_digit_run(
    a: &mut std::iter::Peekable<std::str::Chars>,
    b: &mut std::iter::Peekable<std::str::Chars>,
) -> Ordering {
    let mut da = String::new();
    while a.peek().is_some_and(char::is_ascii_digit) {
        da.push(a.next().expect("peeked digit"));
    }
    let mut db = String::new();
    while b.peek().is_some_and(char::is_ascii_digit) {
        db.push(b.next().expect("peeked digit"));
    }
    let na = da.trim_start_matches('0');
    let nb = db.trim_start_matches('0');
    na.len().cmp(&nb.len()).then_with(|| na.cmp(nb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_inputs_order_embedded_numbers_numerically() {
        let dir = Path::new("/p/cases/x");
        let mut inputs = [
            dir.join("sample_10.in"),
            dir.join("sample_2.in"),
            dir.join("extra.in"),
            dir.join("sample_1.in"),
        ];
        inputs.sort_by(|a, b| compare_case_inputs(a, b));
        let names: Vec<_> = inputs
            .iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            names,
            ["extra.in", "sample_1.in", "sample_2.in", "sample_10.in"]
        );
    }

    #[test]
    fn case_inputs_tiebreak_is_deterministic() {
        let dir = Path::new("/p/cases/x");
        let mut inputs = [dir.join("sample_1.in"), dir.join("sample_01.in")];
        inputs.sort_by(|a, b| compare_case_inputs(a, b));
        let names: Vec<_> = inputs
            .iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["sample_01.in", "sample_1.in"]);
    }
}
