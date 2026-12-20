//! Problem materialization: `cases/<slug>/` + `src/bin/<slug>.rs`
//! written by `ac join` (never clobbers) and refreshed by `ac get`.
//!
//! Split from the workspace root module, which keeps `ac init`
//! scaffolding and case-file ordering.

use std::fs;
use std::path::Path;

use super::{BIN_TEMPLATE, ProblemMeta};
use crate::error::{AppError, Result, io};
use crate::parse::problem::ProblemStatement;
use crate::state::{ProblemEntry, Project, WorkspaceState};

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
    remove_stale_samples(&case_dir, localized.samples.len())?;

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
    remove_stale_samples(&case_dir, localized.samples.len())?;
    Ok(changed)
}

/// Deletes `sample_<n>.{in,out}` files numbered beyond `keep` so a
/// statement that shrank its sample set cannot leave phantom cases
/// for `ac test` to run. Files with any other name — including
/// user-added cases — are untouched.
fn remove_stale_samples(case_dir: &Path, keep: usize) -> Result<()> {
    let Ok(entries) = fs::read_dir(case_dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((stem, ext)) = name.rsplit_once('.') else {
            continue;
        };
        if ext != "in" && ext != "out" {
            continue;
        }
        let Some(num) = stem.strip_prefix("sample_") else {
            continue;
        };
        if num.is_empty() || !num.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(n) = num.parse::<usize>() else {
            continue;
        };
        if n > keep {
            let path = entry.path();
            fs::remove_file(&path).map_err(|e| io(&path, e))?;
        }
    }
    Ok(())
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

#[cfg(test)]
mod refresh_tests {
    use super::*;
    use crate::parse::problem::{LocalizedStatement, Sample};
    use std::fs;

    fn statement_with_samples(n: usize) -> ProblemStatement {
        ProblemStatement {
            contest: "abc351".to_owned(),
            task: "abc351_a".to_owned(),
            score: None,
            time_limit: None,
            memory_limit: None,
            statements: vec![LocalizedStatement {
                lang: "en".to_owned(),
                sections: vec![],
                samples: (1..=n)
                    .map(|i| Sample {
                        input: format!("in{i}\n"),
                        output: format!("out{i}\n"),
                    })
                    .collect(),
            }],
        }
    }

    fn temp_project() -> (tempfile::TempDir, Project) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let ac_dir = root.join(".ac");
        fs::create_dir_all(&ac_dir).expect("mkdir .ac");
        (dir, Project { root, ac_dir })
    }

    #[test]
    fn refresh_prunes_samples_beyond_new_count() {
        let (_dir, project) = temp_project();
        let case_dir = project.cases_dir().join("a");
        fs::create_dir_all(&case_dir).expect("mkdir cases");
        // Stale third sample plus a user-added case that must survive.
        fs::write(case_dir.join("sample_3.in"), "old\n").expect("write");
        fs::write(case_dir.join("sample_3.out"), "old\n").expect("write");
        fs::write(case_dir.join("sample_10.in"), "old\n").expect("write");
        fs::write(case_dir.join("extra.in"), "user\n").expect("write");

        refresh_problem(&project, "a", &statement_with_samples(2)).expect("refresh");

        assert!(!case_dir.join("sample_3.in").exists());
        assert!(!case_dir.join("sample_3.out").exists());
        assert!(!case_dir.join("sample_10.in").exists());
        assert!(case_dir.join("sample_1.in").exists());
        assert!(case_dir.join("sample_2.out").exists());
        assert!(case_dir.join("extra.in").exists());
    }
}
