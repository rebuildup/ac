//! Sample-case collection for `ac test`: locating `.in`/`.out` pairs,
//! natural ordering, and per-problem skip accounting. Split from
//! `engine.rs` to keep each file focused and under the line gate.
//!
//! Sibling of `engine`/`diff`, not a child: the guard rejects
//! single-child directories.

use std::fs;
use std::path::{Path, PathBuf};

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
    let files: Vec<PathBuf> = fs::read_dir(&dir)
        .map_err(|e| io(&dir, e))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    let mut inputs: Vec<PathBuf> = files
        .iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.to_ascii_lowercase().ends_with(".in"))
        })
        .cloned()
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
            let expected = expected_for(&input, &files).ok_or_else(|| {
                AppError::usage(format!(
                    "missing expected output {}",
                    input.with_extension("out").display()
                ))
            })?;
            Ok((input, expected))
        })
        .collect()
}

/// The `.out` sibling of an `.in` input. Inputs are matched
/// case-insensitively (`FOO.IN` is collected), so the expected file
/// is too — `with_extension` alone would miss `FOO.OUT` on
/// case-sensitive filesystems.
pub(crate) fn expected_for(input: &Path, files: &[PathBuf]) -> Option<PathBuf> {
    let direct = input.with_extension("out");
    if files.contains(&direct) {
        return Some(direct);
    }
    let stem = input.file_stem()?;
    files
        .iter()
        .find(|p| {
            p.file_stem() == Some(stem)
                && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("out"))
        })
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_named_in_are_not_case_inputs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let ac_dir = root.join(".ac");
        fs::create_dir_all(&ac_dir).expect("mkdir .ac");
        let project = Project { root, ac_dir };
        let case_dir = project.cases_dir().join("a");
        fs::create_dir_all(case_dir.join("evil.in")).expect("mkdir evil.in");
        fs::write(case_dir.join("sample_1.in"), b"1\n").expect("write in");
        fs::write(case_dir.join("sample_1.out"), b"1\n").expect("write out");

        let cases = collect_cases(&project, "a", None).expect("collect");
        assert_eq!(cases.len(), 1);
        assert!(cases[0].0.ends_with("sample_1.in"));
    }

    /// `.in` inputs match case-insensitively, so `FOO.IN` must find
    /// `FOO.OUT` even though `with_extension("out")` yields `FOO.out`
    /// (miss on case-sensitive filesystems).
    #[test]
    fn expected_for_matches_uppercase_out() {
        let dir = Path::new("/cases/a");
        let files = vec![
            dir.join("FOO.IN"),
            dir.join("FOO.OUT"),
            dir.join("notes.txt"),
        ];
        assert_eq!(
            expected_for(&dir.join("FOO.IN"), &files),
            Some(dir.join("FOO.OUT"))
        );
        let lower = vec![dir.join("bar.in"), dir.join("bar.out")];
        assert_eq!(
            expected_for(&dir.join("bar.in"), &lower),
            Some(dir.join("bar.out"))
        );
        assert_eq!(
            expected_for(&dir.join("bar.in"), &[dir.join("bar.in")]),
            None
        );
    }
}
