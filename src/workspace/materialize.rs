//! Problem materialization: `<contest>/<label>/` written by
//! `ac join` (never clobbers) and refreshed by `ac get`.
//!
//! A problem directory holds `main.rs` (solution scaffold), `cases/`
//! (sample + user cases), and `problem.json` (official identity and
//! constraints). There is no `problem.md`/`meta.json` — the
//! statement text lives on `AtCoder` (design doc §5.1).

use std::fs;
use std::path::Path;

use super::{ContestProject, ProblemInfo, canonical_problem_url};
use crate::error::{AppError, Result, io};
use crate::parse::problem::ProblemStatement;
use crate::state::atomic_write;

/// Rust template written to `<label>/main.rs` on join (never
/// overwrites an existing file).
pub(crate) const SOLUTION_TEMPLATE: &str = "use std::io::{self, Read};\n\nfn main() {\n    let mut input = String::new();\n    io::stdin().read_to_string(&mut input).unwrap();\n    // TODO: read the problem input and solve it.\n}\n";

/// What [`materialize_problem`] wrote.
#[derive(Debug, Default)]
pub struct Materialized {
    /// Files written (paths relative to the contest directory).
    pub written: Vec<String>,
    /// Existing files left untouched (join never clobbers).
    pub kept: Vec<String>,
}

/// Writes `<contest>/<label>/` for one problem: `cases/` samples,
/// `problem.json`, and (unless `scaffold` is false) the `main.rs`
/// template. Existing files are kept (reported in
/// [`Materialized::kept`]); use [`refresh_problem`] via `ac get` to
/// overwrite statement-derived files.
///
/// # Errors
///
/// I/O or serialization failures.
pub fn materialize_problem(
    contest: &ContestProject,
    statement: &ProblemStatement,
    label: &str,
    scaffold: bool,
) -> Result<Materialized> {
    let dir = contest.dir.join(label);
    let case_dir = dir.join("cases");
    // Never write through a linked problem directory or `cases/` —
    // samples and `problem.json` would land outside the package.
    super::boundary::reject_symlinked_components(&contest.dir, &case_dir)?;
    fs::create_dir_all(&case_dir).map_err(|e| io(&case_dir, e))?;

    let mut out = Materialized::default();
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
    // Join never prunes: `sample_<n>` files beyond the current
    // statement may be user cases or leftovers the user wants;
    // `ac get` ([`refresh_problem`]) owns surplus removal.

    let info = ProblemInfo {
        contest: statement.contest.clone(),
        task: statement.task.clone(),
        url: canonical_problem_url(&statement.contest, &statement.task),
        time_limit: statement.time_limit.clone(),
        memory_limit: statement.memory_limit.clone(),
        score: statement.score,
        samples: localized.samples.len(),
    };
    write_or_keep(
        &dir.join("problem.json"),
        serde_json::to_string_pretty(&info)
            .map_err(|e| AppError::env(format!("cannot serialize problem.json: {e}")))?
            .as_bytes(),
        &mut out,
    )?;

    if scaffold {
        write_or_keep(&dir.join("main.rs"), SOLUTION_TEMPLATE.as_bytes(), &mut out)?;
    }
    Ok(out)
}

/// Overwrites `<contest>/<label>/cases/` samples and `problem.json`
/// with fresh statement data (`ac get`). `main.rs` and user-added
/// case files are never touched; surplus `sample_N.*` beyond the new
/// sample count are removed. Returns the list of changed paths
/// relative to the contest directory.
///
/// # Errors
///
/// I/O failures.
pub fn refresh_problem(
    contest_dir: &Path,
    label: &str,
    statement: &ProblemStatement,
) -> Result<Vec<String>> {
    let dir = contest_dir.join(label);
    let case_dir = dir.join("cases");
    // Same write boundary as join: a linked `cases/` (or problem
    // directory) must not receive refreshed samples.
    super::boundary::reject_symlinked_components(contest_dir, &case_dir)?;
    fs::create_dir_all(&case_dir).map_err(|e| io(&case_dir, e))?;
    let mut changed = Vec::new();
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
    remove_stale_samples(&case_dir, localized.samples.len())?;
    let info = ProblemInfo {
        contest: statement.contest.clone(),
        task: statement.task.clone(),
        url: canonical_problem_url(&statement.contest, &statement.task),
        time_limit: statement.time_limit.clone(),
        memory_limit: statement.memory_limit.clone(),
        score: statement.score,
        samples: localized.samples.len(),
    };
    write_if_changed(
        &dir.join("problem.json"),
        serde_json::to_string_pretty(&info)
            .map_err(|e| AppError::env(format!("cannot serialize problem.json: {e}")))?
            .as_bytes(),
        &mut changed,
    )?;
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

/// Writes via sibling tmp + rename so a concurrent `ac test` or
/// detail view never reads a torn file mid-refresh.
fn write_or_keep(path: &Path, bytes: &[u8], out: &mut Materialized) -> Result<()> {
    if path.exists() {
        out.kept.push(display_rel(path));
        return Ok(());
    }
    atomic_write(path, bytes, false)?;
    out.written.push(display_rel(path));
    Ok(())
}

fn write_if_changed(path: &Path, bytes: &[u8], changed: &mut Vec<String>) -> Result<()> {
    if let Ok(existing) = fs::read(path) {
        if existing == bytes {
            return Ok(());
        }
    }
    atomic_write(path, bytes, false)?;
    changed.push(display_rel(path));
    Ok(())
}

fn display_rel(path: &Path) -> String {
    // `<contest>/<label>/<file>` → `<label>/<file>` for readability.
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    match path.parent().and_then(|p| p.file_name()) {
        Some(dir) => format!("{}/{name}", dir.to_string_lossy()),
        None => name,
    }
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

    fn temp_contest() -> (tempfile::TempDir, ContestProject) {
        let dir = tempfile::tempdir().expect("tempdir");
        let contest =
            super::super::manifest::ensure_package(dir.path(), "abc351").expect("package");
        (dir, contest)
    }

    #[test]
    fn materialize_writes_problem_dir_without_overwriting() {
        let (_dir, contest) = temp_contest();
        let statement = statement_with_samples(2);
        let out = materialize_problem(&contest, &statement, "a", true).expect("materialize");
        assert!(contest.dir.join("a/main.rs").is_file());
        assert!(contest.dir.join("a/cases/sample_1.in").is_file());
        assert!(contest.dir.join("a/problem.json").is_file());
        assert_ne!(out.written.len(), 0);
        // Second join keeps everything.
        let out2 = materialize_problem(&contest, &statement, "a", true).expect("re-join");
        assert_eq!(out2.written.len(), 0);
        assert_ne!(out2.kept.len(), 0);
    }

    #[test]
    fn statement_only_skips_main_rs() {
        let (_dir, contest) = temp_contest();
        let mut statement = statement_with_samples(1);
        statement.task = "abc351_ex".to_owned();
        materialize_problem(&contest, &statement, "ex", false).expect("materialize");
        assert!(!contest.dir.join("ex/main.rs").exists());
        assert!(contest.dir.join("ex/problem.json").is_file());
    }

    #[test]
    fn refresh_prunes_samples_beyond_new_count() {
        let (_dir, contest) = temp_contest();
        let case_dir = contest.dir.join("a/cases");
        fs::create_dir_all(&case_dir).expect("mkdir cases");
        // Stale third sample plus a user-added case that must survive.
        fs::write(case_dir.join("sample_3.in"), "old\n").expect("write");
        fs::write(case_dir.join("sample_3.out"), "old\n").expect("write");
        fs::write(case_dir.join("sample_10.in"), "old\n").expect("write");
        fs::write(case_dir.join("extra.in"), "user\n").expect("write");
        // User solution must survive a refresh too.
        fs::write(contest.dir.join("a/main.rs"), "fn main() {}\n").expect("write main");

        refresh_problem(&contest.dir, "a", &statement_with_samples(2)).expect("refresh");

        assert!(!case_dir.join("sample_3.in").exists());
        assert!(!case_dir.join("sample_3.out").exists());
        assert!(!case_dir.join("sample_10.in").exists());
        assert!(case_dir.join("sample_1.in").exists());
        assert!(case_dir.join("sample_2.out").exists());
        assert!(case_dir.join("extra.in").exists());
        assert_eq!(
            fs::read_to_string(contest.dir.join("a/main.rs")).expect("read main"),
            "fn main() {}\n"
        );
        let info: ProblemInfo = crate::json::from_str(
            &fs::read_to_string(contest.dir.join("a/problem.json")).expect("read json"),
        )
        .expect("parse json");
        assert_eq!(info.samples, 2);
    }

    #[cfg(unix)]
    #[test]
    fn refresh_refuses_symlinked_cases_dir() {
        let (_dir, contest) = temp_contest();
        let outside = contest.dir.join("../outside-cases");
        fs::create_dir_all(&outside).expect("mkdir outside");
        let sentinel = outside.join("sentinel.txt");
        fs::write(&sentinel, "do not touch").expect("sentinel");
        fs::create_dir_all(contest.dir.join("a")).expect("mkdir a");
        std::os::unix::fs::symlink(&outside, contest.dir.join("a/cases")).expect("symlink");

        let err = refresh_problem(&contest.dir, "a", &statement_with_samples(1))
            .expect_err("linked cases dir must be refused");
        assert!(err.to_string().contains("symlink"), "{err}");
        assert_eq!(
            fs::read_to_string(&sentinel).expect("sentinel"),
            "do not touch"
        );
        assert!(!outside.join("sample_1.in").exists());
    }

    #[cfg(windows)]
    #[test]
    fn refresh_refuses_junctioned_cases_dir() {
        let (_dir, contest) = temp_contest();
        let outside = contest.dir.join("outside-cases");
        fs::create_dir_all(&outside).expect("mkdir outside");
        let sentinel = outside.join("sentinel.txt");
        fs::write(&sentinel, "do not touch").expect("sentinel");
        fs::create_dir_all(contest.dir.join("a")).expect("mkdir a");
        super::super::boundary::junction_for_test(&contest.dir.join("a").join("cases"), &outside);

        let err = refresh_problem(&contest.dir, "a", &statement_with_samples(1))
            .expect_err("junctioned cases dir must be refused");
        assert!(err.to_string().contains("symlink/junction"), "{err}");
        assert_eq!(
            fs::read_to_string(&sentinel).expect("sentinel"),
            "do not touch"
        );
        assert!(!outside.join("sample_1.in").exists());
    }
}
