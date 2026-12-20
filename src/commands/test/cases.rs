//! Sample-case collection for `ac test`: locating `.in`/`.out` pairs,
//! natural ordering, and per-problem skip accounting. Split from
//! `engine.rs` to keep each file focused and under the line gate.
//!
//! Sibling of `engine`/`diff`, not a child: the guard rejects
//! single-child directories.

use std::fs;
use std::path::PathBuf;

use crate::error::{AppError, Result, io};
use crate::state::Project;
use crate::workspace::compare_case_inputs;

use super::SkippedTarget;

/// All targets' case pairs: `(slug, (input, expected) cases)`.
pub(super) type CollectedCases = Vec<(String, Vec<(PathBuf, PathBuf)>)>;

/// Collects case pairs for every target. With several targets a
/// collection failure skips that problem (recorded in `skipped`);
/// a lone target keeps the immediate error.
pub(super) fn collect_all_cases(
    project: &Project,
    targets: &[(String, crate::state::ProblemEntry)],
    only_case: Option<usize>,
    multi: bool,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<(CollectedCases, Vec<SkippedTarget>)> {
    let mut case_sets = Vec::with_capacity(targets.len());
    let mut skipped = Vec::new();
    for (slug, _) in targets {
        match collect_cases(project, slug, only_case) {
            Ok(cases) => case_sets.push((slug.clone(), cases)),
            Err(err) if multi => {
                phase(&format!("skipping {slug}: {err}"));
                skipped.push(SkippedTarget {
                    slug: slug.clone(),
                    reason: err.to_string(),
                });
            }
            Err(err) => return Err(err),
        }
    }
    Ok((case_sets, skipped))
}

/// Collects `(input, expected)` pairs for `slug`, optionally only
/// the 1-based `--case N`.
fn collect_cases(
    project: &Project,
    slug: &str,
    only: Option<usize>,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let dir = project.cases_dir().join(slug);
    if !dir.is_dir() {
        return Err(AppError::usage(format!(
            "no cases for `{slug}`; run `ac join` first"
        )));
    }
    let mut inputs: Vec<PathBuf> = fs::read_dir(&dir)
        .map_err(|e| io(&dir, e))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.to_ascii_lowercase().ends_with(".in"))
        })
        .collect();
    inputs.sort_by(|a, b| compare_case_inputs(a, b));
    if inputs.is_empty() {
        return Err(AppError::usage(format!(
            "no sample inputs under {}",
            dir.display()
        )));
    }
    let selected: Vec<PathBuf> = match only {
        Some(n) => {
            if n == 0 || n > inputs.len() {
                return Err(AppError::usage(format!(
                    "case {n} out of range ({} cases)",
                    inputs.len()
                )));
            }
            vec![inputs[n - 1].clone()]
        }
        None => inputs,
    };
    selected
        .into_iter()
        .map(|input| {
            let expected = input.with_extension("out");
            if !expected.is_file() {
                return Err(AppError::usage(format!(
                    "missing expected output {}",
                    expected.display()
                )));
            }
            Ok((input, expected))
        })
        .collect()
}
