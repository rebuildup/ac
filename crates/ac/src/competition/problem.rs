//! Problem-side helpers shared by the daemon handlers and the CLI
//! (#24): canonical task URLs, task lookup by screen name or workspace
//! label, workspace directory mapping, and plain-text renderings of a
//! parsed [`ProblemStatement`] for display and clipboard export.
//!
//! The daemon owns fetching and provenance; this module only shapes
//! already-parsed data, so it stays platform-independent and unit
//! testable without a gateway.

use std::fmt::Write as _;

use ac_network::parsers::problem::{LocalizedStatement, ProblemStatement, TaskSummary};
use ac_network::session::ATCODER_BASE;

use crate::workspace::WorkspaceMeta;

/// Canonical statement URL for `task` in `contest`.
#[must_use]
pub fn task_url(contest: &str, task: &str) -> String {
    format!("{ATCODER_BASE}/contests/{contest}/tasks/{task}")
}

/// Selects the localized statement to display: the requested `lang`
/// when present, else `ja` (the primary `AtCoder` language), else the
/// first available language.
#[must_use]
pub fn select_statement<'a>(
    statement: &'a ProblemStatement,
    lang: Option<&str>,
) -> Option<&'a LocalizedStatement> {
    if let Some(lang) = lang {
        if let Some(found) = statement
            .statements
            .iter()
            .find(|s| s.lang.eq_ignore_ascii_case(lang))
        {
            return Some(found);
        }
        return None;
    }
    statement
        .statements
        .iter()
        .find(|s| s.lang.eq_ignore_ascii_case("ja"))
        .or_else(|| statement.statements.first())
}

/// Finds the task a user-facing problem id refers to. Accepts the task
/// screen name (`abc351_a`), the derived workspace label (`a`), or a
/// directory name recorded in `.ac/workspace.json`.
#[must_use]
pub fn find_task<'a>(
    tasks: &'a [TaskSummary],
    meta: Option<&WorkspaceMeta>,
    problem: &str,
) -> Option<&'a TaskSummary> {
    let problem = problem.trim();
    tasks
        .iter()
        .find(|task| task.screen_name == problem)
        .or_else(|| {
            tasks
                .iter()
                .find(|task| crate::workspace::dir_name_for(&task.screen_name) == problem)
        })
        .or_else(|| {
            let screen = meta?
                .tasks
                .iter()
                .find(|(_, dir)| dir.as_str() == problem)
                .map(|(screen, _)| screen.as_str())?;
            tasks.iter().find(|task| task.screen_name == screen)
        })
}

/// Workspace directory name for a task screen name, from
/// `.ac/workspace.json`; `None` when the workspace metadata is absent
/// or does not know the task.
#[must_use]
pub fn dir_for_task(meta: Option<&WorkspaceMeta>, task: &str) -> Option<String> {
    meta?.tasks.get(task).cloned()
}

/// Plain-text rendering of one localized statement: section headings
/// and bodies in document order, then numbered sample pairs. Math and
/// images degrade to their text content — the source URL remains the
/// path for rich rendering (UC-05 delegates figures to the browser).
#[must_use]
pub fn statement_text(localized: &LocalizedStatement) -> String {
    let mut out = String::new();
    for section in &localized.sections {
        out.push_str(section.title.trim());
        out.push('\n');
        out.push_str(section.body_text.trim());
        out.push_str("\n\n");
    }
    out.push_str(&samples_text(localized));
    out.trim_end().to_owned() + "\n"
}

/// Plain-text rendering of only the sample pairs.
#[must_use]
pub fn samples_text(localized: &LocalizedStatement) -> String {
    let mut out = String::new();
    for (index, sample) in localized.samples.iter().enumerate() {
        let n = index + 1;
        let _ = write!(
            out,
            "Sample Input {n}\n```\n{}\n```\n\nSample Output {n}\n```\n{}\n```\n\n",
            sample.input.trim_end(),
            sample.output.trim_end()
        );
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_network::parsers::problem::{Sample, StatementSection};

    fn localized(lang: &str) -> LocalizedStatement {
        LocalizedStatement {
            lang: lang.to_owned(),
            sections: vec![StatementSection {
                title: "Problem Statement".to_owned(),
                body_text: "Add two numbers.".to_owned(),
                body_html: "<p>Add two numbers.</p>".to_owned(),
                body_lines: vec!["Add two numbers.".to_owned()],
                pre_texts: vec![],
            }],
            samples: vec![Sample {
                input: "1 2\n".to_owned(),
                output: "3\n".to_owned(),
            }],
        }
    }

    #[test]
    fn select_prefers_requested_then_ja_then_first() {
        let statement = ProblemStatement {
            problem_ref: ac_services::ProblemRef::new("abc351", "abc351_a").expect("valid"),
            score: Some(100),
            time_limit: None,
            memory_limit: None,
            statements: vec![localized("en"), localized("ja")],
        };
        assert_eq!(
            select_statement(&statement, Some("EN")).map(|s| s.lang.as_str()),
            Some("en")
        );
        assert_eq!(
            select_statement(&statement, None).map(|s| s.lang.as_str()),
            Some("ja")
        );
        assert_eq!(select_statement(&statement, Some("fr")), None);
    }

    #[test]
    fn statement_text_contains_sections_and_samples() {
        let text = statement_text(&localized("ja"));
        assert!(text.contains("Problem Statement\nAdd two numbers."));
        assert!(text.contains("Sample Input 1\n```\n1 2\n```"));
        assert!(text.contains("Sample Output 1\n```\n3\n```"));
        assert!(samples_text(&localized("ja")).contains("Sample Input 1"));
    }

    #[test]
    fn find_task_accepts_screen_name_and_dir_label() {
        let tasks = vec![
            TaskSummary {
                screen_name: "abc351_a".to_owned(),
                name: "A".to_owned(),
                time_limit: None,
                memory_limit: None,
            },
            TaskSummary {
                screen_name: "abc351_b".to_owned(),
                name: "B".to_owned(),
                time_limit: None,
                memory_limit: None,
            },
        ];
        assert_eq!(
            find_task(&tasks, None, "abc351_b").map(|t| t.name.as_str()),
            Some("B")
        );
        assert_eq!(
            find_task(&tasks, None, "a").map(|t| t.name.as_str()),
            Some("A")
        );
        assert!(find_task(&tasks, None, "zzz").is_none());
    }
}
