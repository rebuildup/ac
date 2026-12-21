//! Workspace layout: ac root discovery, contest packages, and
//! problem directories (design doc §5).
//!
//! An ac root is either a user-owned **collection** directory or a
//! standalone **contest project**. Contest projects are independent
//! Rust packages (`<root>/<contest>/Cargo.toml` + explicit `[[bin]]`
//! targets); each problem is one directory `<contest>/<label>/` with
//! `main.rs`, `cases/`, and `problem.json`. Scope resolution and
//! selector matching live in [`scope`]; manifest edits in
//! [`manifest`]; problem materialization in [`materialize`].

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result, io};
use crate::state::WorkspaceRoot;

pub mod manifest;
pub mod materialize;
pub mod scope;

pub use scope::{Scope, ScopeKind, find_root, require_root, scope_here};

/// `.ac/.gitignore` content: runtime state that must never be
/// tracked. Written by [`init_project`] and re-applied by runtime
/// code when missing so roots created before an entry was added
/// still keep new runtime files untracked (#768).
pub(crate) const ACI_GITIGNORE: &str =
    "credentials/\nbridge.json\nactivities/\nresults/\ncache/\nworkspace.lock\nsubmit/\n";

/// Contest-package `.gitignore` content: only Cargo build output.
pub(crate) const CONTEST_GITIGNORE: &str = "/target\n";

/// Longest accepted problem label after normalization.
const MAX_LABEL_LEN: usize = 32;

/// Result of [`init_project`].
#[derive(Debug)]
pub struct InitOutcome {
    /// Ac root that was initialized.
    pub root: PathBuf,
    /// `true` when files were created; `false` when already present
    /// and left untouched.
    pub created: bool,
}

/// `<label>/problem.json`: the problem's portable official identity
/// and constraints (design doc §5.1). Written by `ac join`, refreshed
/// by `ac get`; never required to build or run the package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProblemInfo {
    /// Official `AtCoder` contest id.
    pub contest: String,
    /// Official task screen name (`abc350_a`).
    pub task: String,
    /// Canonical statement URL.
    pub url: String,
    /// Execution time limit text (e.g. `2000 ms`), when parsed.
    #[serde(default)]
    pub time_limit: Option<String>,
    /// Memory limit text, when parsed.
    #[serde(default)]
    pub memory_limit: Option<String>,
    /// Point score from the statement, when scored.
    #[serde(default)]
    pub score: Option<i64>,
    /// Number of materialized sample cases.
    #[serde(default)]
    pub samples: usize,
}

impl ProblemInfo {
    /// Validates the persisted official identity: `contest`/`task`
    /// must be safe single path components and `url` must equal the
    /// canonical URL derived from them. A `problem.json` that fails
    /// validation never becomes a [`ProblemRef`], so result files,
    /// manifests, and submit locks can never be steered outside the
    /// workspace by tampered metadata.
    ///
    /// # Errors
    ///
    /// [`AppError::usage`] naming the offending field.
    pub fn validate(&self) -> Result<()> {
        for (name, value) in [("contest", &self.contest), ("task", &self.task)] {
            if !is_safe_component(value) {
                return Err(AppError::usage(format!(
                    "problem.json {name} `{value}` is not a safe path component"
                )));
            }
        }
        let canonical = canonical_problem_url(&self.contest, &self.task);
        if self.url != canonical {
            return Err(AppError::usage(format!(
                "problem.json url `{}` is not the canonical {canonical}",
                self.url
            )));
        }
        Ok(())
    }
}

/// Canonical `AtCoder` statement URL for an official `(contest,
/// task)` pair — the single derivation point for `problem.json`'s
/// `url` field.
#[must_use]
pub fn canonical_problem_url(contest: &str, task: &str) -> String {
    format!("https://atcoder.jp/contests/{contest}/tasks/{task}")
}

/// `true` when `value` is a single safe path component: non-empty,
/// bounded, ASCII alphanumerics plus `_`/`-` only. Official `AtCoder`
/// ids fit this shape (hyphens included); `/`, `\`, `.`, whitespace,
/// and control characters are rejected, which also makes `..`
/// traversal impossible.
#[must_use]
pub fn is_safe_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `true` when `path` is a symlink (or junction on Windows). ac
/// never writes through symlinked workspace entries: a link could
/// point outside the collection/contest boundary.
pub(crate) fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// A joined problem discovered on disk: `<contest>/<label>/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProblemRef {
    /// Problem directory (`<contest>/<label>`).
    pub dir: PathBuf,
    /// Directory label (normalized official identifier).
    pub label: String,
    /// Official identity and constraints from `problem.json`.
    pub info: ProblemInfo,
}

impl ProblemRef {
    /// Official contest id.
    #[must_use]
    pub fn contest(&self) -> &str {
        &self.info.contest
    }

    /// Official task screen name.
    #[must_use]
    pub fn task(&self) -> &str {
        &self.info.task
    }

    /// Canonical identity key `contest/task`: collision-free across
    /// contests and the key `.ac/results/`, activities, and caches
    /// use for this problem (design doc §5.4).
    #[must_use]
    pub fn key(&self) -> String {
        format!("{}/{}", self.info.contest, self.info.task)
    }

    /// Canonical statement URL.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.info.url
    }

    /// `<contest>/<label>` display form, unambiguous across contests.
    #[must_use]
    pub fn display(&self) -> String {
        format!("{}/{}", self.info.contest, self.label)
    }

    /// `main.rs` path of this problem.
    #[must_use]
    pub fn main_rs(&self) -> PathBuf {
        self.dir.join("main.rs")
    }

    /// `cases/` directory of this problem.
    #[must_use]
    pub fn cases_dir(&self) -> PathBuf {
        self.dir.join("cases")
    }
}

/// A contest package directory: a standalone Rust package holding
/// one directory per problem.
#[derive(Clone, Debug)]
pub struct ContestProject {
    /// Package directory (`<root>/<contest>` or the standalone root).
    pub dir: PathBuf,
    /// Directory name (the contest id for collection-created
    /// packages; possibly a renamed copy for standalone projects).
    pub name: String,
}

impl ContestProject {
    /// `Cargo.toml` path.
    #[must_use]
    pub fn manifest(&self) -> PathBuf {
        self.dir.join("Cargo.toml")
    }

    /// Joined problems in this package, sorted by label.
    #[must_use]
    pub fn problems(&self) -> Vec<ProblemRef> {
        list_problems(&self.dir)
    }

    /// Official contest id: the `contest` field shared by the
    /// package's `problem.json` files, falling back to the directory
    /// name when the package has no problems yet.
    #[must_use]
    pub fn official_contest(&self) -> String {
        self.problems()
            .first()
            .map_or_else(|| self.name.clone(), |p| p.info.contest.clone())
    }
}

/// `true` when `dir` is a contest package: it has a `Cargo.toml` and
/// at least one child directory carrying `problem.json` (design doc
/// §5.3). A bare `Cargo.toml` (e.g. a fresh `ac init` root that also
/// happens to be a Rust project) does not qualify.
#[must_use]
pub fn is_contest_package(dir: &Path) -> bool {
    dir.join("Cargo.toml").is_file() && problem_dirs(dir).next().is_some()
}

/// `true` when `dir` is a problem directory (`problem.json` present,
/// not a symlink). Symlinked entries are never treated as workspace
/// content — commands must not read or write through them.
#[must_use]
pub fn is_problem_dir(dir: &Path) -> bool {
    dir.is_dir() && !is_symlink(dir) && dir.join("problem.json").is_file()
}

/// Immediate child directories of `dir` that are problem dirs.
fn problem_dirs(dir: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_problem_dir(p))
}

/// Immediate child directories of `dir` that are contest packages.
fn contest_dirs(dir: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && !is_symlink(p) && is_contest_package(p))
}

/// Reads `<dir>/problem.json` into a validated [`ProblemRef`] whose
/// `dir` and `label` come from the filesystem.
///
/// # Errors
///
/// I/O or JSON failures, unsafe directory names, and metadata that
/// fails [`ProblemInfo::validate`] — callers scanning a workspace
/// skip such entries (derived state; `ac join`/`ac get` repair them),
/// while scope resolution surfaces the error instead of silently
/// escalating to the parent contest.
pub fn read_problem(dir: &Path) -> Result<ProblemRef> {
    let info: ProblemInfo = crate::json::from_str(
        &fs::read_to_string(dir.join("problem.json"))
            .map_err(|e| io(&dir.join("problem.json"), e))?,
    )
    .map_err(|e| AppError::usage(format!("invalid problem.json in {}: {e}", dir.display())))?;
    info.validate()?;
    let label = dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|name| is_safe_component(name))
        .ok_or_else(|| {
            AppError::usage(format!(
                "problem directory `{}` does not have a safe name",
                dir.display()
            ))
        })?;
    Ok(ProblemRef {
        dir: dir.to_path_buf(),
        label: label.to_owned(),
        info,
    })
}

/// All problem directories directly under `contest_dir`, sorted by
/// label. Entries with missing or invalid `problem.json` are
/// skipped.
///
/// A contest package is single-contest: the label-first valid
/// problem defines the package's official contest, and entries whose
/// `problem.json` claims a different contest are foreign — excluded
/// here and rejected by scope resolution rather than executed under
/// the wrong identity.
#[must_use]
pub fn list_problems(contest_dir: &Path) -> Vec<ProblemRef> {
    let mut problems: Vec<ProblemRef> = problem_dirs(contest_dir)
        .filter_map(|dir| read_problem(&dir).ok())
        .collect();
    problems.sort_by(|a, b| a.label.cmp(&b.label));
    if let Some(first) = problems.first() {
        let contest = first.info.contest.clone();
        problems.retain(|p| p.info.contest == contest);
    }
    problems
}

/// Every contest package under a collection `root`, sorted by
/// directory name. For a standalone contest root this is the root
/// itself.
#[must_use]
pub fn list_contests(root: &WorkspaceRoot) -> Vec<ContestProject> {
    if is_contest_package(&root.root) {
        return vec![ContestProject {
            dir: root.root.clone(),
            name: root.root.file_name().map_or_else(
                || root.root.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            ),
        }];
    }
    let mut contests: Vec<ContestProject> = contest_dirs(&root.root)
        .filter_map(|dir| {
            Some(ContestProject {
                name: dir.file_name()?.to_str()?.to_owned(),
                dir,
            })
        })
        .collect();
    contests.sort_by(|a, b| a.name.cmp(&b.name));
    contests
}

/// Every joined problem visible from `root`, in contest-then-label
/// order. This is the derived problem index that replaced
/// `state.json` (design doc §5.4).
#[must_use]
pub fn list_all_problems(root: &WorkspaceRoot) -> Vec<ProblemRef> {
    list_contests(root)
        .iter()
        .flat_map(ContestProject::problems)
        .collect()
}

/// Normalizes an official problem label into a directory name:
/// lowercase, `[a-z0-9-]` kept, every other character folded to `-`,
/// runs of `-` collapsed, leading/trailing `-` removed (design doc
/// §5.1).
///
/// # Errors
///
/// [`AppError::usage`] when the result is empty or too long.
pub fn normalize_label(raw: &str) -> Result<String> {
    let mut out = String::new();
    for c in raw.trim().chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        return Err(AppError::usage(format!(
            "cannot derive a problem directory name from label `{raw}`"
        )));
    }
    if out.len() > MAX_LABEL_LEN {
        return Err(AppError::usage(format!(
            "problem label `{raw}` normalizes to `{out}` which exceeds {MAX_LABEL_LEN} characters"
        )));
    }
    Ok(out)
}

/// `ac init [dir]`: creates `.ac/` auxiliary state at `dir`. No
/// `Cargo.toml`, `src/`, or `cases/` is generated — contest packages
/// are created by `ac join` (design doc §5.5).
///
/// Fails when an ancestor of `dir` already owns `.ac/` (the directory
/// is inside an existing ac workspace). Initializing the same
/// directory twice is idempotent.
///
/// # Errors
///
/// Existing ancestor workspace, or I/O failures.
pub fn init_project(dir: &Path) -> Result<InitOutcome> {
    let root = dir.to_path_buf();
    if root.join(crate::state::AC_DIR_NAME).exists() {
        return Ok(InitOutcome {
            root,
            created: false,
        });
    }
    for ancestor in root.ancestors().skip(1) {
        if ancestor.join(crate::state::AC_DIR_NAME).is_dir() {
            return Err(AppError::usage(format!(
                "{} is inside an existing ac workspace at {}; run `ac init` at the collection root instead",
                root.display(),
                ancestor.display()
            )));
        }
    }
    fs::create_dir_all(&root).map_err(|e| io(&root, e))?;
    let ac_dir = root.join(crate::state::AC_DIR_NAME);
    fs::create_dir_all(&ac_dir).map_err(|e| io(&ac_dir, e))?;
    let gitignore = ac_dir.join(".gitignore");
    if !gitignore.exists() {
        fs::write(&gitignore, ACI_GITIGNORE).map_err(|e| io(&gitignore, e))?;
    }
    Ok(InitOutcome {
        root,
        created: true,
    })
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
mod tests;
