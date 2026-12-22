//! Scope resolution: which contest/problems the current directory
//! refers to, and how a user-supplied selector maps onto them
//! (design doc §5.3).
//!
//! The boundary is the nearest ancestor owning `.ac/` (the ac root —
//! a collection directory or a standalone contest project) plus the
//! contest packages and problem directories below it. CLI and TUI
//! share [`scope_here`]; neither has a fallback or alias rule of its
//! own.

use std::path::Path;

use crate::error::{AppError, Result};
use crate::state::{AC_DIR_NAME, WorkspaceRoot};

use super::{
    ContestProject, ProblemRef, is_contest_package, is_problem_dir, is_symlink, read_problem,
};

/// What the current directory resolves to inside an ac root.
#[derive(Clone, Debug)]
pub struct Scope {
    /// The ac root (`.ac/` owner) found from the cwd.
    pub root: WorkspaceRoot,
    /// Resolved scope kind.
    pub kind: ScopeKind,
}

/// Scope kinds, from widest to narrowest.
#[derive(Clone, Debug)]
pub enum ScopeKind {
    /// The ac root itself or a non-package subdirectory of a
    /// collection: commands apply across every contest package.
    Collection,
    /// Inside a contest package but outside any problem directory
    /// (includes a standalone contest root).
    Contest(ContestProject),
    /// Inside a problem directory `<contest>/<label>`.
    Problem {
        /// Owning contest package.
        contest: ContestProject,
        /// The problem this directory belongs to.
        problem: ProblemRef,
    },
}

/// Finds the nearest ancestor of `cwd` (inclusive) owning `.ac/`.
#[must_use]
pub fn find_root(cwd: &Path) -> Option<WorkspaceRoot> {
    for ancestor in cwd.ancestors() {
        let ac_dir = ancestor.join(AC_DIR_NAME);
        if ac_dir.is_dir() {
            return Some(WorkspaceRoot {
                root: ancestor.to_path_buf(),
                ac_dir,
            });
        }
    }
    None
}

/// [`find_root`] for the process cwd; errors outside any ac root.
///
/// # Errors
///
/// [`AppError::usage`] when no ancestor owns `.ac/`.
pub fn require_root() -> Result<WorkspaceRoot> {
    let cwd = std::env::current_dir()
        .map_err(|e| AppError::env(format!("cannot determine current directory: {e}")))?;
    find_root(&cwd).ok_or_else(|| {
        AppError::usage(format!(
            "not inside an ac workspace ({}); run `ac init` first",
            cwd.display()
        ))
    })
}

/// Resolves the scope of `cwd` inside `root` (design doc §5.3).
///
/// - Standalone root (the root is itself a contest package): the
///   root directory is [`ScopeKind::Contest`]; a child problem
///   directory resolves to [`ScopeKind::Problem`].
/// - Collection root: a child contest package is
///   [`ScopeKind::Contest`], `<contest>/<label>` is
///   [`ScopeKind::Problem`], anything else is
///   [`ScopeKind::Collection`].
///
/// A directory that *is* a problem directory (`problem.json`
/// present) but whose metadata fails validation — or claims a
/// contest different from its package's — is an error, never a
/// silent fall-back to the wider contest scope.
///
/// # Errors
///
/// Invalid problem metadata or contest mismatch.
pub fn resolve_scope(root: &WorkspaceRoot, cwd: &Path) -> Result<Scope> {
    let kind = if is_contest_package(&root.root) {
        resolve_standalone(root, cwd)?
    } else {
        resolve_collection(root, cwd)?
    };
    Ok(Scope {
        root: root.clone(),
        kind,
    })
}

/// [`resolve_scope`] for the process cwd inside `root`.
///
/// # Errors
///
/// I/O failures reading the current directory, invalid problem
/// metadata, contest mismatch.
pub fn scope_here(root: &WorkspaceRoot) -> Result<Scope> {
    let cwd = std::env::current_dir()
        .map_err(|e| AppError::env(format!("cannot determine current directory: {e}")))?;
    resolve_scope(root, &cwd)
}

/// Reads the problem a problem directory resolves to, enforcing the
/// package's single-contest invariant.
fn problem_in_scope(contest: &ContestProject, problem_dir: &Path) -> Result<ProblemRef> {
    let problem = read_problem(problem_dir).map_err(|e| {
        AppError::usage(format!(
            "invalid problem directory `{}`: {e}",
            problem_dir.display()
        ))
    })?;
    let official = contest.official_contest()?;
    if problem.info.contest != official {
        return Err(AppError::usage(format!(
            "problem `{}` in {} claims contest `{}` but its package is `{official}`",
            problem.label,
            problem_dir.display(),
            problem.info.contest
        )));
    }
    Ok(problem)
}

/// Standalone contest root: `root` is the package; first-level
/// problem directories resolve to [`ScopeKind::Problem`].
fn resolve_standalone(root: &WorkspaceRoot, cwd: &Path) -> Result<ScopeKind> {
    let contest = ContestProject {
        dir: root.root.clone(),
        name: dir_name(&root.root),
    };
    let Some(rel) = cwd.strip_prefix(&root.root).ok() else {
        return Ok(ScopeKind::Contest(contest));
    };
    let mut components = rel.components();
    let Some(first) = components.next().and_then(|c| c.as_os_str().to_str()) else {
        return Ok(ScopeKind::Contest(contest));
    };
    // `.ac/` and other non-problem children stay at contest scope.
    let problem_dir = root.root.join(first);
    if is_problem_dir(&problem_dir) {
        let problem = problem_in_scope(&contest, &problem_dir)?;
        return Ok(ScopeKind::Problem { contest, problem });
    }
    Ok(ScopeKind::Contest(contest))
}

/// Collection root: first-level contest packages, second-level
/// problem directories.
fn resolve_collection(root: &WorkspaceRoot, cwd: &Path) -> Result<ScopeKind> {
    let Some(rel) = cwd.strip_prefix(&root.root).ok() else {
        return Ok(ScopeKind::Collection);
    };
    let mut components = rel.components().filter_map(|c| c.as_os_str().to_str());
    let Some(first) = components.next() else {
        return Ok(ScopeKind::Collection);
    };
    let contest_dir = root.root.join(first);
    // A symlinked contest directory is never a package: commands
    // must not write through it outside the collection boundary.
    if is_symlink(&contest_dir) || !is_contest_package(&contest_dir) {
        return Ok(ScopeKind::Collection);
    }
    let contest = ContestProject {
        dir: contest_dir,
        name: first.to_owned(),
    };
    let Some(second) = components.next() else {
        return Ok(ScopeKind::Contest(contest));
    };
    let problem_dir = contest.dir.join(second);
    if is_problem_dir(&problem_dir) {
        let problem = problem_in_scope(&contest, &problem_dir)?;
        return Ok(ScopeKind::Problem { contest, problem });
    }
    Ok(ScopeKind::Contest(contest))
}

fn dir_name(dir: &Path) -> String {
    dir.file_name().map_or_else(
        || dir.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// Problems a scoped `test`/`get`-style command operates on.
///
/// `selector: None` applies the scope default: the problem itself in
/// problem scope, every problem of the contest in contest scope, and
/// every joined problem in collection scope. An explicit selector is
/// resolved by [`resolve_selector`].
///
/// # Errors
///
/// Unknown or ambiguous selectors, empty workspaces.
pub fn select_problems(scope: &Scope, selector: Option<&str>) -> Result<Vec<ProblemRef>> {
    let Some(selector) = selector else {
        return default_problems(scope);
    };
    resolve_selector(scope, selector.trim())
}

/// The single problem a `submit`-style command targets: the scope
/// default narrowed to exactly one problem.
///
/// # Errors
///
/// Ambiguous or unknown targets; [`AppError::usage`] when the scope
/// default does not identify exactly one problem.
pub fn select_problem(scope: &Scope, selector: Option<&str>) -> Result<ProblemRef> {
    let problems = select_problems(scope, selector)?;
    match problems.as_slice() {
        [only] => Ok(only.clone()),
        _ => Err(AppError::usage(format!(
            "specify a problem ({} candidates)",
            problems.len()
        ))),
    }
}

/// Scope default with no selector.
fn default_problems(scope: &Scope) -> Result<Vec<ProblemRef>> {
    let problems = match &scope.kind {
        ScopeKind::Collection => identity_groups(&scope.root)?
            .into_iter()
            .flat_map(|(_, problems)| problems)
            .collect(),
        ScopeKind::Contest(contest) => identity_groups(&scope.root)?
            .into_iter()
            .filter(|(c, _)| c.dir == contest.dir)
            .flat_map(|(_, problems)| problems)
            .collect(),
        // The problem itself is already validated; running the
        // collection index first keeps the "no two solutions share a
        // result key" invariant enforced on every entry path.
        ScopeKind::Problem { problem, .. } => {
            identity_groups(&scope.root)?;
            vec![problem.clone()]
        }
    };
    if problems.is_empty() {
        return Err(AppError::usage(
            "no joined problems; run `ac join <contest-or-task>` first",
        ));
    }
    Ok(problems)
}

/// The collection-wide validated identity index grouped by package
/// directory — the single deduplicated view shared by scope
/// resolution, selectors, and `ac join`.
/// [`super::list_all_problems`] refuses duplicate `(contest, task)`
/// claims, so no two problems in one collection can ever share a
/// `results/`/`submit/` key.
fn identity_groups(root: &WorkspaceRoot) -> Result<Vec<(ContestProject, Vec<ProblemRef>)>> {
    let mut groups: Vec<(ContestProject, Vec<ProblemRef>)> = Vec::new();
    for problem in super::list_all_problems(root)? {
        let package_dir = problem.dir.parent().unwrap_or(&problem.dir).to_path_buf();
        if let Some((_, problems)) = groups
            .iter_mut()
            .find(|(contest, _)| contest.dir == package_dir)
        {
            problems.push(problem);
        } else {
            let name = dir_name(&package_dir);
            groups.push((
                ContestProject {
                    dir: package_dir,
                    name,
                },
                vec![problem],
            ));
        }
    }
    Ok(groups)
}

/// Problems visible to selector resolution for `scope`.
fn universe(scope: &Scope) -> Result<Vec<(ContestProject, Vec<ProblemRef>)>> {
    let groups = identity_groups(&scope.root)?;
    Ok(match &scope.kind {
        ScopeKind::Collection => groups,
        ScopeKind::Contest(contest) | ScopeKind::Problem { contest, .. } => groups
            .into_iter()
            .filter(|(c, _)| c.dir == contest.dir)
            .collect(),
    })
}

/// Resolves `selector` against the scope's problem universe.
///
/// Forms, in order:
///
/// 1. `contest/label` — package directory + problem directory.
/// 2. `contest/task` — the compound official identity
///    ([`ProblemRef::key`]); also resolves renamed standalone
///    packages whose directory name differs from the contest id.
/// 3. Official task id (`abc350_a`) — exact `problem.json` match.
/// 4. Contest package name — every problem of that contest.
/// 5. Bare label — unique match within the universe; several contests
///    offering the same label is an ambiguity error, never a guess.
fn resolve_selector(scope: &Scope, selector: &str) -> Result<Vec<ProblemRef>> {
    if selector.is_empty() {
        return Err(AppError::usage("empty problem selector"));
    }
    let contests = universe(scope)?;
    if contests.iter().all(|(_, p)| p.is_empty()) {
        return Err(AppError::usage(
            "no joined problems; run `ac join <contest-or-task>` first",
        ));
    }

    if selector.contains('/') {
        return resolve_slash_selector(&contests, selector);
    }

    // Official task id: globally unique, matched verbatim.
    let task_matches: Vec<ProblemRef> = contests
        .iter()
        .flat_map(|(_, problems)| problems.iter().cloned())
        .filter(|p| p.info.task == selector)
        .collect();
    match task_matches.len() {
        1 => return Ok(task_matches),
        n if n > 1 => {
            return Err(ambiguous(selector, &task_matches));
        }
        _ => {}
    }

    // Contest package name → all of its problems. Names are unique
    // directory entries, so at most one package can match.
    if let Some((_, problems)) = contests.iter().find(|(c, _)| c.name == selector) {
        return Ok(problems.clone());
    }

    // Bare label.
    let label_matches: Vec<ProblemRef> = contests
        .iter()
        .flat_map(|(_, problems)| problems.iter().cloned())
        .filter(|p| p.label == selector)
        .collect();
    match label_matches.as_slice() {
        [] => Err(AppError::usage(format!(
            "unknown problem `{selector}`; joined: {}",
            joined_list(&contests)
        ))),
        [only] => Ok(vec![only.clone()]),
        _ => Err(ambiguous(selector, &label_matches)),
    }
}

/// `/`-containing selectors: `<contest-dir>/<label>` (filesystem
/// form) first, then `<contest>/<task>` (official identity key).
/// The path form wins when both could match — it is the documented
/// directory spelling; the key form additionally covers packages
/// whose directory was renamed away from the official contest id.
fn resolve_slash_selector(
    contests: &[(ContestProject, Vec<ProblemRef>)],
    selector: &str,
) -> Result<Vec<ProblemRef>> {
    let (contest, label) = selector.split_once('/').unwrap_or((selector, ""));
    match resolve_path_selector(contests, contest, label, selector) {
        Ok(problems) => Ok(problems),
        Err(path_err) => {
            let key_matches: Vec<ProblemRef> = contests
                .iter()
                .flat_map(|(_, problems)| problems.iter().cloned())
                .filter(|p| p.key() == selector)
                .collect();
            match key_matches.as_slice() {
                [] => Err(path_err),
                [only] => Ok(vec![only.clone()]),
                _ => Err(ambiguous(selector, &key_matches)),
            }
        }
    }
}

/// `contest/label` resolution: the contest part must name a package
/// inside the scope's universe.
fn resolve_path_selector(
    contests: &[(ContestProject, Vec<ProblemRef>)],
    contest: &str,
    label: &str,
    selector: &str,
) -> Result<Vec<ProblemRef>> {
    if contest.is_empty() || label.is_empty() || label.contains('/') {
        return Err(AppError::usage(format!(
            "malformed problem selector `{selector}`; use `<contest>/<label>` or a task id"
        )));
    }
    let Some((_, problems)) = contests.iter().find(|(c, _)| c.name == contest) else {
        return Err(AppError::usage(format!(
            "no contest package `{contest}` in this workspace"
        )));
    };
    match problems.iter().find(|p| p.label == label) {
        Some(problem) => Ok(vec![problem.clone()]),
        None => Err(AppError::usage(format!(
            "no problem `{label}` in contest `{contest}`"
        ))),
    }
}

/// Ambiguity error listing the candidate `contest/label` forms.
fn ambiguous(selector: &str, candidates: &[ProblemRef]) -> AppError {
    let list = if candidates.is_empty() {
        String::new()
    } else {
        format!(
            ": {}",
            candidates
                .iter()
                .map(ProblemRef::display)
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    AppError::usage(format!("ambiguous problem `{selector}`{list}"))
}

/// Joined problems as `contest/label` for error messages.
fn joined_list(contests: &[(ContestProject, Vec<ProblemRef>)]) -> String {
    let joined: Vec<String> = contests
        .iter()
        .flat_map(|(c, problems)| {
            problems
                .iter()
                .map(|p| format!("{}/{label}", c.name, label = p.label))
                .collect::<Vec<_>>()
        })
        .collect();
    if joined.is_empty() {
        "none".to_owned()
    } else {
        joined.join(", ")
    }
}

#[cfg(test)]
mod tests;
