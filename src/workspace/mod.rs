//! Workspace layout: atc root discovery, contest packages, and
//! problem entries (design doc §5).
//!
//! An atc root is either a user-owned **collection** directory or a
//! standalone **contest project**. Contest projects are independent
//! Rust packages (`<root>/<contest>/Cargo.toml` + explicit `[[bin]]`
//! targets); each problem is identified by `<contest>/cases/<label>/`
//! (`problem.json` + sample/user cases) and `<contest>/src/<label>.rs`
//! (the solution source the `[[bin]]` target points at). Scope
//! resolution and selector matching live in [`scope`]; manifest edits
//! in [`manifest`]; problem materialization in [`materialize`].

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{AppError, Result, io};
use crate::state::WorkspaceRoot;

pub mod boundary;
pub mod manifest;
pub mod materialize;
pub mod order;
mod problem;
pub mod scope;

pub use boundary::is_legacy_layout;
pub(crate) use order::compare_case_inputs;
pub use problem::{ProblemInfo, ProblemRef, canonical_problem_url};
pub use scope::{Scope, ScopeKind, find_root, require_root, scope_here};

/// `.atc/.gitignore` content: runtime state that must never be
/// tracked. Written by [`init_project`] and re-applied by runtime
/// code when missing so roots created before an entry was added
/// still keep new runtime files untracked (#768).
pub(crate) const ATC_GITIGNORE: &str = "credentials/\nbridge.json\nbridge.start.lock\nactivities/\nresults/\ncache/\nworkspace.lock\nsubmit/\n";

/// Contest-package `.gitignore` content: only Cargo build output.
pub(crate) const CONTEST_GITIGNORE: &str = "/target\n";

/// Longest accepted problem label after normalization.
const MAX_LABEL_LEN: usize = 32;

/// Result of [`init_project`].
#[derive(Debug)]
pub struct InitOutcome {
    /// Atc root that was initialized.
    pub root: PathBuf,
    /// `true` when files were created; `false` when already present
    /// and left untouched.
    pub created: bool,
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

/// `true` when `path` is a symlink (or junction on Windows). atc
/// never writes through symlinked workspace entries: a link could
/// point outside the collection/contest boundary. Re-exported from
/// [`boundary`], the single implementation.
#[must_use]
pub(crate) fn is_symlink(path: &Path) -> bool {
    boundary::is_link(path)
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
    ///
    /// # Errors
    ///
    /// [`list_problems`] failures: a package whose problems claim
    /// multiple official contests or duplicate `(contest, task)`
    /// identities is a collision, never a guessed subset.
    pub fn problems(&self) -> Result<Vec<ProblemRef>> {
        list_problems(&self.dir)
    }

    /// Official contest id: the `contest` field shared by the
    /// package's `problem.json` files, falling back to the directory
    /// name when the package has no problems yet.
    ///
    /// # Errors
    ///
    /// Mixed-contest packages (see [`list_problems`]).
    pub fn official_contest(&self) -> Result<String> {
        Ok(self
            .problems()?
            .first()
            .map_or_else(|| self.name.clone(), |p| p.info.contest.clone()))
    }
}

/// `true` when `dir` is a contest package: it has a `Cargo.toml` and
/// at least one joined problem — `cases/<label>/problem.json` in the
/// current layout, or a top-level `<label>/problem.json` left by the
/// replaced v2.0.0 layout (design doc §5.3). Counting the previous
/// layout here keeps old packages visible to the index so
/// [`list_problems`] can refuse them with migration guidance instead
/// of silently hiding them. A bare `Cargo.toml` (e.g. a fresh
/// `atc init` root that also happens to be a Rust project) does not
/// qualify.
#[must_use]
pub fn is_contest_package(dir: &Path) -> bool {
    dir.join("Cargo.toml").is_file()
        && (problem_dirs(dir).next().is_some() || !previous_layout_problem_dirs(dir).is_empty())
}

/// `true` when `dir` is a problem case directory: a direct child of
/// a `cases/` directory carrying `problem.json`, not a symlink.
/// Symlinked entries are never treated as workspace content —
/// commands must not read or write through them.
#[must_use]
pub fn is_problem_dir(dir: &Path) -> bool {
    dir.is_dir()
        && !is_symlink(dir)
        && dir
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "cases")
        && dir.join("problem.json").is_file()
}

/// Immediate children of `<dir>/cases/` that are problem case
/// directories. A linked `cases/` directory is skipped entirely —
/// its entries would resolve outside the package.
fn problem_dirs(dir: &Path) -> impl Iterator<Item = PathBuf> {
    let cases = dir.join("cases");
    if is_symlink(&cases) {
        return Vec::new().into_iter();
    }
    fs::read_dir(cases)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_problem_dir(p))
        .collect::<Vec<_>>()
        .into_iter()
}

/// Direct children of `dir` shaped like a problem in the replaced
/// v2.0.0 layout — `<label>/` holding `problem.json` plus `main.rs`
/// or `cases/` — i.e. problem directories at package top level
/// instead of under `cases/`. These are *detected, never migrated*:
/// commands refuse them with migration guidance (design doc §5.5).
#[must_use]
pub(crate) fn previous_layout_problem_dirs(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && !is_symlink(p)
                && p.join("problem.json").is_file()
                && (p.join("main.rs").is_file() || p.join("cases").is_dir())
        })
        .collect()
}

/// The first package-shaped directory under `root` (the root itself
/// for a standalone project, else a child carrying `Cargo.toml`)
/// that still holds [`previous_layout_problem_dirs`], if any.
#[must_use]
pub fn previous_layout_package(root: &WorkspaceRoot) -> Option<PathBuf> {
    let stale = |dir: &Path| {
        dir.join("Cargo.toml").is_file() && !previous_layout_problem_dirs(dir).is_empty()
    };
    if stale(&root.root) {
        return Some(root.root.clone());
    }
    contest_dirs(&root.root).find(|dir| stale(dir))
}

/// Shared refusal for workspaces still carrying the replaced v2.0.0
/// problem layout — before any side effect, with the concrete
/// migration path (design doc §5.5).
pub(crate) fn previous_layout_error(dir: &Path) -> AppError {
    AppError::usage(format!(
        "{} still uses the replaced v2.0.0 layout (`<label>/main.rs`, `<label>/cases/`, `<label>/problem.json` at package top level); back the package up first, then migrate each problem to `src/<label>.rs` + `cases/<label>/` and point `[[bin]]` paths at `src/<label>.rs` — deleting the package loses solutions and custom cases",
        dir.display()
    ))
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

/// Reads `cases/<label>/problem.json` into a validated [`ProblemRef`]
/// whose `package` and `label` come from the filesystem: the package
/// is the `cases/` directory's parent.
///
/// # Errors
///
/// I/O or JSON failures, unsafe directory names, and metadata that
/// fails [`ProblemInfo::validate`] — callers scanning a workspace
/// skip such entries (derived state; `atc join`/`atc get` repair them),
/// while scope resolution surfaces the error instead of silently
/// escalating to the parent contest.
pub fn read_problem(dir: &Path) -> Result<ProblemRef> {
    let package = dir
        .parent()
        .and_then(Path::parent)
        .map_or_else(|| dir.to_path_buf(), Path::to_path_buf);
    // `problem.json` and every directory component down to the
    // package must be real entries — a linked metadata file would
    // let outside content pose as official problem identity.
    boundary::reject_linked_components(&package, &dir.join("problem.json"))?;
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
        package,
        label: label.to_owned(),
        info,
    })
}

/// All joined problems under `contest_dir` (`cases/<label>/`),
/// sorted by label. Entries with missing or invalid `problem.json`
/// are skipped.
///
/// A contest package is single-contest and single-identity: every
/// valid problem must claim the *same* official contest, and no two
/// directories may claim the same `(contest, task)`. Either violation
/// is a collision error — atc never guesses which identity a corrupt
/// package "really" has, drops foreign entries silently, or rewrites
/// metadata to force coherence.
///
/// Top-level `<label>/` problem directories left by the replaced
/// v2.0.0 layout are refused outright with migration guidance — atc
/// never mixes the two layouts inside one package.
///
/// # Errors
///
/// [`AppError::usage`] describing the collision or the stale layout.
pub fn list_problems(contest_dir: &Path) -> Result<Vec<ProblemRef>> {
    if !previous_layout_problem_dirs(contest_dir).is_empty() {
        return Err(previous_layout_error(contest_dir));
    }
    let mut problems: Vec<ProblemRef> = problem_dirs(contest_dir)
        .filter_map(|dir| read_problem(&dir).ok())
        .collect();
    problems.sort_by(|a, b| a.label.cmp(&b.label));
    let mut contests = std::collections::BTreeSet::new();
    for problem in &problems {
        contests.insert(problem.info.contest.as_str());
    }
    if contests.len() > 1 {
        return Err(AppError::usage(format!(
            "contest package `{}` contains problems from multiple contests ({}); refusing to guess a package identity — remove or fix the foreign problem directories",
            contest_dir.display(),
            contests.into_iter().collect::<Vec<_>>().join(", ")
        )));
    }
    let mut claimed = std::collections::BTreeMap::new();
    for problem in &problems {
        let key = (problem.info.contest.as_str(), problem.info.task.as_str());
        if let Some(other) = claimed.insert(key, problem.label.as_str()) {
            return Err(AppError::usage(format!(
                "contest package `{}` has problem directories `{other}` and `{}` both claiming {}/{}; refusing to pick one",
                contest_dir.display(),
                problem.label,
                problem.info.contest,
                problem.info.task
            )));
        }
    }
    Ok(problems)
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
///
/// # Errors
///
/// [`list_problems`] failures, plus a collection-level collision:
/// two contest packages claiming the same official `(contest, task)`
/// identity (e.g. a copied package) is ambiguous and refused rather
/// than deduplicated by guess.
pub fn list_all_problems(root: &WorkspaceRoot) -> Result<Vec<ProblemRef>> {
    let mut all = Vec::new();
    let mut claimed = std::collections::BTreeMap::new();
    for contest in list_contests(root) {
        for problem in contest.problems()? {
            let key = problem.key();
            if let Some(other) = claimed.insert(key.clone(), problem.package.clone()) {
                return Err(AppError::usage(format!(
                    "problems `{}` and `{}` both claim {key}; refusing to pick one",
                    other.display(),
                    problem.package.display()
                )));
            }
            all.push(problem);
        }
    }
    Ok(all)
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

/// `atc init [dir]`: creates `.atc/` auxiliary state at `dir`. No
/// `Cargo.toml`, `src/`, or `cases/` is generated — contest packages
/// are created by `atc join` (design doc §5.5).
///
/// Fails when an ancestor of `dir` already owns `.atc/` (the directory
/// is inside an existing atc workspace). Initializing the same
/// directory twice is idempotent.
///
/// # Errors
///
/// Existing ancestor workspace, or I/O failures.
pub fn init_project(dir: &Path) -> Result<InitOutcome> {
    let root = dir.to_path_buf();
    if root.join(crate::state::ATC_DIR_NAME).exists() {
        return Ok(InitOutcome {
            root,
            created: false,
        });
    }
    for ancestor in root.ancestors().skip(1) {
        if ancestor.join(crate::state::ATC_DIR_NAME).is_dir() {
            return Err(AppError::usage(format!(
                "{} is inside an existing atc workspace at {}; run `atc init` at the collection root instead",
                root.display(),
                ancestor.display()
            )));
        }
    }
    fs::create_dir_all(&root).map_err(|e| io(&root, e))?;
    let atc_dir = root.join(crate::state::ATC_DIR_NAME);
    // `.atc` (or an ancestor component below `root`) must not be a
    // link — `atc init` would otherwise write runtime state outside
    // the directory the user pointed at.
    let gitignore = atc_dir.join(".gitignore");
    boundary::reject_symlinked_components(&root, &gitignore)?;
    fs::create_dir_all(&atc_dir).map_err(|e| io(&atc_dir, e))?;
    if !gitignore.exists() {
        fs::write(&gitignore, ATC_GITIGNORE).map_err(|e| io(&gitignore, e))?;
    }
    Ok(InitOutcome {
        root,
        created: true,
    })
}

#[cfg(test)]
mod tests;
