//! Workspace layout: `ac init` scaffolding and case-file utilities.
//!
//! The layout is the single-package structure of design doc §5:
//! root `Cargo.toml` + `src/bin/<slug>.rs` per problem +
//! `cases/<slug>/` per problem + `.ac/` state. Nothing outside the
//! project directory is touched. Problem materialization lives in
//! [`materialize`].

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result, io};

pub mod materialize;

/// `.ac/.gitignore` content: runtime state that must never be
/// tracked. Written by [`init_project`] and re-applied by runtime
/// code when missing so workspaces created before an entry was
/// added still keep new runtime files untracked (#768).
pub(crate) const ACI_GITIGNORE: &str =
    "credentials/\nbridge.json\nactivities/\nresults/\ncache/\nstate.lock\nsubmit/\n";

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
    (".ac/.gitignore", ACI_GITIGNORE),
    (".ac/state.json", "{\n  \"problems\": {}\n}\n"),
];

/// Rust template written to `src/bin/<slug>.rs` on join (never
/// overwrites an existing file).
pub(crate) const BIN_TEMPLATE: &str = "use std::io::{self, Read};\n\nfn main() {\n    let mut input = String::new();\n    io::stdin().read_to_string(&mut input).unwrap();\n    // TODO: read the problem input and solve it.\n}\n";

/// Result of [`init_project`].
#[derive(Debug)]
pub struct InitOutcome {
    /// Project root that was initialized.
    pub root: PathBuf,
    /// `true` when files were created; `false` when already present
    /// and left untouched.
    pub created: bool,
}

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
