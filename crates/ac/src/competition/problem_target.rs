//! Problem-first positional target parsing and workspace lookup.
//!
//! The problem-centric surface accepts three forms without requiring a
//! working-directory change: a bare label inside a workspace (`c`), a
//! contest-qualified pair (`abc486 c`), and official task names/URLs
//! (`abc486_c`, `https://atcoder.jp/contests/abc486/tasks/abc486_c`).

use crate::workspace::WorkspaceMeta;

/// Parsed positional problem reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProblemReference {
    /// Resolve entirely from `--session`, `--file`, and cwd hints.
    Context,
    /// A problem label or directory name inside the inferred session.
    Local(String),
    /// A contest-qualified problem reference usable from any cwd.
    Qualified {
        /// Contest slug (`abc486`).
        contest: String,
        /// Short problem label (`c`).
        label: String,
        /// Official task screen name when known (`abc486_c`).
        task: String,
    },
}

impl ProblemReference {
    /// Selector passed to backends: canonical task screen name when
    /// known, otherwise the local label/dir name.
    #[must_use]
    pub fn selector(&self) -> Option<String> {
        match self {
            Self::Context => None,
            Self::Local(label) => Some(label.clone()),
            Self::Qualified { task, .. } => Some(task.clone()),
        }
    }

    /// Explicit contest slug carried by the positional form.
    #[must_use]
    pub fn contest(&self) -> Option<&str> {
        match self {
            Self::Qualified { contest, .. } => Some(contest),
            Self::Context | Self::Local(_) => None,
        }
    }

    /// Short problem label when one is available.
    #[must_use]
    pub fn label(&self) -> Option<&str> {
        match self {
            Self::Context => None,
            Self::Local(label) | Self::Qualified { label, .. } => Some(label),
        }
    }

    /// The canonical domain [`ProblemRef`](ac_services::ProblemRef) for a
    /// qualified reference. `Context`/`Local` forms have no official
    /// identity and yield `None` — callers must not fabricate one.
    #[must_use]
    pub fn problem_ref(&self) -> Option<ac_services::ProblemRef> {
        match self {
            Self::Qualified { contest, task, .. } => {
                ac_services::ProblemRef::new(contest.clone(), task.clone()).ok()
            }
            Self::Context | Self::Local(_) => None,
        }
    }
}

/// Parses zero to two positional problem tokens.
///
/// # Errors
///
/// Returns a user-facing message when a task URL cannot be parsed, a
/// qualified pair disagrees with itself, or too many tokens are present.
pub fn parse_problem_args(args: &[String]) -> Result<ProblemReference, String> {
    match args {
        [] => Ok(ProblemReference::Context),
        [one] => parse_single_reference(one),
        [contest, problem] => parse_qualified_reference(contest, problem),
        _ => Err("too many problem arguments; use `abc486 c` or a single problem label".to_owned()),
    }
}

fn parse_single_reference(raw: &str) -> Result<ProblemReference, String> {
    let value = raw.trim();
    if value.is_empty() {
        return Err("empty problem argument".to_owned());
    }
    if looks_like_atcoder_url(value) {
        let (contest, task) = parse_task_url(value)
            .ok_or_else(|| format!("cannot derive a contest/task pair from `{raw}`"))?;
        return Ok(qualified(contest, task));
    }
    if let Some((contest, task)) = split_screen_task(value) {
        return Ok(qualified(contest.to_owned(), task.to_owned()));
    }
    Ok(ProblemReference::Local(normalize_label(value)))
}

fn parse_qualified_reference(contest: &str, problem: &str) -> Result<ProblemReference, String> {
    let contest = contest_slug(contest)
        .ok_or_else(|| format!("cannot derive a contest slug from `{contest}`"))?;
    let parsed = parse_single_reference(problem)?;
    match parsed {
        ProblemReference::Local(label) => {
            let task = format!("{contest}_{label}");
            Ok(ProblemReference::Qualified {
                contest,
                label,
                task,
            })
        }
        ProblemReference::Qualified {
            contest: embedded,
            label,
            task,
        } if embedded == contest => Ok(ProblemReference::Qualified {
            contest,
            label,
            task,
        }),
        ProblemReference::Qualified { .. } => Err(format!(
            "problem `{problem}` belongs to a different contest than `{contest}`"
        )),
        ProblemReference::Context => unreachable!("single token never parses as context"),
    }
}

fn qualified(contest: String, task: String) -> ProblemReference {
    let label = task
        .rsplit('_')
        .next()
        .map(normalize_label)
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| task.clone());
    ProblemReference::Qualified {
        contest,
        label,
        task,
    }
}

fn looks_like_atcoder_url(value: &str) -> bool {
    value.contains("://") || value.contains("atcoder.jp/")
}

fn parse_task_url(raw: &str) -> Option<(String, String)> {
    let without_scheme = raw.split("://").nth(1).unwrap_or(raw);
    let path = without_scheme.split(['?', '#']).next()?;
    let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let contest_index = segments.windows(2).position(|pair| pair[0] == "contests")?;
    let contest = segments.get(contest_index + 1)?.to_string();
    let task_index = segments.windows(2).position(|pair| pair[0] == "tasks")?;
    let task = segments.get(task_index + 1)?.to_string();
    if contest.is_empty() || task.is_empty() {
        return None;
    }
    Some((contest, task))
}

fn split_screen_task(value: &str) -> Option<(&str, &str)> {
    let (contest, label) = value.rsplit_once('_')?;
    if contest.is_empty() || label.is_empty() || contest.contains('/') || label.contains('/') {
        return None;
    }
    // AtCoder contest slugs are lowercase alphanumeric; this check keeps
    // labels containing `_` local instead of inventing a contest slug.
    if !contest
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        return None;
    }
    Some((contest, value))
}

fn contest_slug(raw: &str) -> Option<String> {
    let value = raw.trim();
    if !looks_like_atcoder_url(value) {
        return (!value.is_empty()).then(|| value.to_ascii_lowercase());
    }
    let without_scheme = value.split("://").nth(1).unwrap_or(value);
    let path = without_scheme.split(['?', '#']).next()?;
    let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    segments
        .windows(2)
        .find(|pair| pair[0] == "contests")
        .map(|pair| pair[1].to_ascii_lowercase())
        .filter(|slug| !slug.is_empty())
}

fn normalize_label(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

/// Finds the workspace entry selected by `selector`. Selectors match an
/// official task screen name, a generated directory name, or a short
/// task label in a case-insensitive manner. Single-package workspaces
/// (#522) additionally accept the unit's source path — `src/<unit>.rs`,
/// `src/bin/<unit>.rs`, `<unit>.rs` (from `src/` cwd), or an absolute
/// spelling of either — since units have no per-problem directory.
#[must_use]
pub fn workspace_entry(meta: &WorkspaceMeta, selector: &str) -> Option<(String, String)> {
    let needle = selector.trim().to_ascii_lowercase();
    let source_stem = (meta.layout == crate::workspace::WorkspaceLayout::SinglePackage)
        .then(|| unit_source_stem(&needle))
        .flatten();
    meta.tasks.iter().find_map(|(task, dir)| {
        let screen = task.to_ascii_lowercase();
        let label = screen.rsplit('_').next().unwrap_or(&screen);
        let dir_name = dir.to_ascii_lowercase();
        (needle == screen
            || needle == label
            || needle == dir_name
            || source_stem.as_deref() == Some(dir_name.as_str()))
        .then(|| (task.clone(), dir.clone()))
    })
}

/// Reduces a source-path selector to the unit stem it names: the single
/// path component after the last `src`/`bin` component of a `.rs` path.
/// `src/a.rs`, `src/bin/a.rs`, `./src/a.rs`, and `a.rs` all yield `a`;
/// anything else yields `None`.
fn unit_source_stem(selector: &str) -> Option<String> {
    let stem = selector.strip_suffix(".rs")?;
    let stem = stem.strip_prefix("./").unwrap_or(stem);
    let mut parts: Vec<&str> = stem.split('/').collect();
    if let Some(pos) = parts
        .iter()
        .rposition(|part| *part == "src" || *part == "bin")
    {
        parts = parts.split_off(pos + 1);
    }
    (parts.len() == 1).then(|| parts[0].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_positional_problem_forms() {
        assert_eq!(parse_problem_args(&[]).unwrap(), ProblemReference::Context);
        assert_eq!(
            parse_problem_args(&["c".to_owned()]).unwrap(),
            ProblemReference::Local("c".to_owned())
        );
        assert_eq!(
            parse_problem_args(&["abc486_c".to_owned()]).unwrap(),
            ProblemReference::Qualified {
                contest: "abc486".to_owned(),
                label: "c".to_owned(),
                task: "abc486_c".to_owned(),
            }
        );
        assert_eq!(
            parse_problem_args(&["abc486".to_owned(), "c".to_owned()]).unwrap(),
            ProblemReference::Qualified {
                contest: "abc486".to_owned(),
                label: "c".to_owned(),
                task: "abc486_c".to_owned(),
            }
        );
        let url = "https://atcoder.jp/contests/abc486/tasks/abc486_c?lang=ja";
        assert_eq!(
            parse_problem_args(&[url.to_owned()]).unwrap(),
            ProblemReference::Qualified {
                contest: "abc486".to_owned(),
                label: "c".to_owned(),
                task: "abc486_c".to_owned(),
            }
        );
    }

    #[test]
    fn qualified_reference_yields_domain_problem_ref() {
        let qualified = parse_problem_args(&["abc486".to_owned(), "c".to_owned()]).unwrap();
        let problem = qualified.problem_ref().expect("official");
        assert_eq!(problem.contest(), "abc486");
        assert_eq!(problem.task(), "abc486_c");
        // Local/context forms carry no official identity to fabricate.
        assert!(
            parse_problem_args(&["c".to_owned()])
                .unwrap()
                .problem_ref()
                .is_none()
        );
        assert!(parse_problem_args(&[]).unwrap().problem_ref().is_none());
    }

    #[test]
    fn rejects_conflicting_or_excess_references() {
        assert!(parse_problem_args(&["abc486".to_owned(), "abc487_a".to_owned()]).is_err());
        assert!(
            parse_problem_args(&["abc486".to_owned(), "a".to_owned(), "extra".to_owned(),])
                .is_err()
        );
        assert!(parse_problem_args(&["https://atcoder.jp/contests/abc486".to_owned()]).is_err());
    }
}
