//! Sample-case collection for `atc test`: locating `.in`/`.out` pairs,
//! natural ordering, and per-problem skip accounting. Split from
//! `engine.rs` to keep each file focused and under the line gate.
//!
//! Sibling of `engine`/`diff`, not a child: the guard rejects
//! single-child directories.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{AppError, Result, io};
use crate::workspace::ProblemRef;
use crate::workspace::compare_case_inputs;

use super::SkippedTarget;

/// All targets' case pairs: `(problem, (input, expected) cases)`.
pub(crate) type CasePair = (PathBuf, PathBuf);
pub(super) type CollectedCases = Vec<(ProblemRef, Vec<CasePair>)>;

/// Collects case pairs for every target. With several targets a
/// collection failure skips that problem (recorded in `skipped`);
/// a lone target keeps the immediate error.
pub(super) fn collect_all_cases(
    targets: &[ProblemRef],
    only_case: Option<usize>,
    multi: bool,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<(CollectedCases, Vec<SkippedTarget>)> {
    let mut case_sets = Vec::with_capacity(targets.len());
    let mut skipped = Vec::new();
    for problem in targets {
        match collect_cases(problem, only_case) {
            Ok(cases) => case_sets.push((problem.clone(), cases)),
            Err(err) if multi => {
                phase(&format!("skipping {}: {err}", problem.display()));
                skipped.push(SkippedTarget {
                    problem: problem.clone(),
                    reason: err.to_string(),
                });
            }
            Err(err) => return Err(err),
        }
    }
    Ok((case_sets, skipped))
}

/// Collects `(input, expected)` pairs for `problem`, optionally only
/// the 1-based `--case N`.
pub(crate) fn collect_cases(
    problem: &ProblemRef,
    only: Option<usize>,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    problem.verify_files()?;
    let dir = problem.cases_dir();
    if !dir.is_dir() {
        return Err(AppError::usage(format!(
            "no cases for `{}`; run `atc join` first",
            problem.display()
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
    use crate::workspace::{ProblemInfo, is_problem_dir};
    use std::fs;

    fn fixture(dir: &tempfile::TempDir, label: &str) -> ProblemRef {
        let problem_dir = dir.path().join("abc351").join("cases").join(label);
        fs::create_dir_all(&problem_dir).expect("mkdir cases");
        fs::write(
            problem_dir.join("problem.json"),
            serde_json::to_string(&ProblemInfo {
                contest: "abc351".to_owned(),
                task: format!("abc351_{label}"),
                url: format!("https://atcoder.jp/contests/abc351/tasks/abc351_{label}"),
                time_limit: None,
                memory_limit: None,
                score: None,
                samples: 1,
            })
            .expect("json"),
        )
        .expect("write problem.json");
        assert!(is_problem_dir(&problem_dir));
        crate::workspace::read_problem(&problem_dir).expect("read problem")
    }

    #[test]
    fn directories_named_in_are_not_case_inputs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let problem = fixture(&dir, "a");
        let case_dir = problem.cases_dir();
        fs::create_dir_all(case_dir.join("evil.in")).expect("mkdir evil.in");
        fs::write(case_dir.join("sample_1.in"), b"1\n").expect("write in");
        fs::write(case_dir.join("sample_1.out"), b"1\n").expect("write out");

        let cases = collect_cases(&problem, None).expect("collect");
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
