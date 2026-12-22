//! Join target parsing and official-label derivation.
//!
//! Split from `join.rs` for the 500-line cap; the commit phase
//! stays in the parent module.

use crate::error::{AppError, Result};
use crate::workspace::normalize_label;

/// Parsed join target.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Target {
    /// Whole contest (`abc351`).
    Contest(String),
    /// Single problem (`abc351_a`, problem URL).
    Problem { contest: String, task: String },
}

/// Directory label for a task: the official table label
/// (`A` → `a`, `Ex` → `ex`). The official label is required — a
/// screen-name suffix guess (`abc351_ex` → `ex`) could silently
/// collide with a different task's directory, so a missing or
/// unnormalizable label is an explicit error instead.
pub(super) fn label_for(screen_name: &str, official: &str) -> Result<String> {
    let raw = official.trim();
    if raw.is_empty() {
        return Err(AppError::usage(format!(
            "task `{screen_name}` has no official label in the contest task table"
        )));
    }
    normalize_label(raw).map_err(|e| {
        AppError::usage(format!(
            "task `{screen_name}` has an unusable official label `{raw}`: {e}"
        ))
    })
}

pub(super) fn parse_target(target: &str) -> Result<Target> {
    let trimmed = target.trim();
    if trimmed.contains("://") {
        return parse_url(trimmed);
    }
    if let Some((contest, _)) = trimmed.rsplit_once('_') {
        if valid_slug(contest) && !contest.is_empty() {
            return Ok(Target::Problem {
                contest: contest.to_owned(),
                task: trimmed.to_owned(),
            });
        }
    }
    if valid_slug(trimmed) {
        return Ok(Target::Contest(trimmed.to_owned()));
    }
    Err(AppError::usage(format!(
        "cannot parse join target `{trimmed}`; use a contest id (`abc351`), a task (`abc351_a`), or a problem URL"
    )))
}

pub(super) fn parse_url(url: &str) -> Result<Target> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = authority.split([':', '?', '#']).next().unwrap_or(authority);
    if host != "atcoder.jp" && host != "www.atcoder.jp" {
        return Err(AppError::usage(format!(
            "unsupported join URL host `{host}`; expected atcoder.jp"
        )));
    }
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match segments.as_slice() {
        ["contests", contest] if valid_slug(contest) => Ok(Target::Contest((*contest).to_owned())),
        ["contests", contest, "tasks", task] if valid_slug(contest) && valid_slug(task) => {
            Ok(Target::Problem {
                contest: (*contest).to_owned(),
                task: (*task).to_owned(),
            })
        }
        _ => Err(AppError::usage(format!(
            "unsupported URL `{url}`; expected https://atcoder.jp/contests/<contest> or https://atcoder.jp/contests/<contest>/tasks/<task>"
        ))),
    }
}

pub(super) fn valid_slug(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contest_url_joins_whole_contest() {
        assert_eq!(
            parse_target("https://atcoder.jp/contests/abc351").expect("contest url"),
            Target::Contest("abc351".to_owned())
        );
        assert_eq!(
            parse_target("https://atcoder.jp/contests/abc351/").expect("trailing slash"),
            Target::Contest("abc351".to_owned())
        );
    }

    #[test]
    fn task_url_ignores_query_and_fragment() {
        assert_eq!(
            parse_target("https://atcoder.jp/contests/abc351/tasks/abc351_a?lang=ja#foo")
                .expect("task url"),
            Target::Problem {
                contest: "abc351".to_owned(),
                task: "abc351_a".to_owned(),
            }
        );
    }

    #[test]
    fn foreign_host_is_rejected() {
        assert!(parse_target("https://example.com/contests/abc351/tasks/abc351_a").is_err());
    }

    #[test]
    fn deep_and_malformed_paths_are_rejected() {
        assert!(parse_target("https://atcoder.jp/contests/abc351/submissions").is_err());
        assert!(parse_target("https://atcoder.jp/").is_err());
    }

    #[test]
    fn label_comes_from_official_table_label() {
        assert_eq!(label_for("abc351_a", "A").expect("label"), "a");
        assert_eq!(label_for("abc351_ex", "Ex").expect("label"), "ex");
        assert_eq!(label_for("tenka1-1_c", "C").expect("label"), "c");
    }

    #[test]
    fn label_rejects_missing_or_unnormalizable_official_label() {
        assert!(label_for("abc351_a", "").is_err());
        assert!(label_for("abc351_a", "   ").is_err());
        assert!(label_for("abc351_a", "..").is_err());
    }
}
