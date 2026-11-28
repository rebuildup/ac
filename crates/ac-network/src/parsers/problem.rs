//! Task list (`GET /contests/{id}/tasks`) and problem statement
//! (`GET /contests/{id}/tasks/{task}`) parsers (spike #9 §2).
//!
//! Statement pages carry per-language sections marked `data-lang` and
//! samples as `h3` + `pre` pairs; score appears as `Score: N points`.
//! Math may be KaTeX-rendered — sections keep both text and raw HTML so
//! downstream renderers can choose (spike #9 §7).

use scraper::node::Node;
use scraper::{ElementRef, Selector};

use super::{document, parse_err, text_of};
use crate::error::Error;

/// One row of the task list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskSummary {
    /// Task screen name (`abc351_a`).
    pub screen_name: String,
    /// Display name.
    pub name: String,
    /// Time limit as printed (e.g. `2 sec`).
    pub time_limit: Option<String>,
    /// Memory limit as printed (e.g. `1024 MB`).
    pub memory_limit: Option<String>,
}

/// Parses the task list table.
///
/// # Errors
///
/// Returns [`Error::Parse`] when no `/tasks/{screen}` links are found.
pub fn parse_task_list(html: &str) -> Result<Vec<TaskSummary>, Error> {
    let document = document(html);
    let row_selector =
        Selector::parse("tr").map_err(|err| parse_err("task list", err.to_string()))?;
    let link_selector = Selector::parse("a[href*='/tasks/']")
        .map_err(|err| parse_err("task list", err.to_string()))?;
    let cell_selector =
        Selector::parse("td").map_err(|err| parse_err("task list", err.to_string()))?;

    let mut tasks = Vec::new();
    for row in document.select(&row_selector) {
        let Some(link) = row
            .select(&link_selector)
            .find(|link| task_screen_name(link.value().attr("href").unwrap_or_default()).is_some())
        else {
            continue;
        };
        let Some(screen_name) = task_screen_name(link.value().attr("href").unwrap_or_default())
        else {
            continue;
        };
        let cells: Vec<String> = row
            .select(&cell_selector)
            .filter(|cell| {
                cell.select(&link_selector).next().is_none_or(|other| {
                    task_screen_name(other.value().attr("href").unwrap_or_default()).as_deref()
                        != Some(screen_name.as_str())
                })
            })
            .map(|cell| text_of(&cell))
            .filter(|text| !text.is_empty())
            .collect();
        tasks.push(TaskSummary {
            screen_name,
            name: text_of(&link),
            time_limit: cells.first().cloned(),
            memory_limit: cells.get(1).cloned(),
        });
    }
    if tasks.is_empty() {
        return Err(parse_err(
            "task list",
            "no /tasks/ links found in table rows",
        ));
    }
    Ok(tasks)
}

/// Extracts the task screen name from a `/contests/{c}/tasks/{task}` href.
fn task_screen_name(href: &str) -> Option<String> {
    let path = href.split(['?', '#']).next().unwrap_or(href);
    let rest = path.strip_prefix("/contests/")?;
    let mut segments = rest.split('/');
    let _contest = segments.next()?;
    if segments.next()? != "tasks" {
        return None;
    }
    let task = segments.next()?;
    (!task.is_empty() && segments.next().is_none()).then(|| task.to_owned())
}

/// One labeled block inside a localized statement (`h3` title + body).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatementSection {
    /// Section heading (`制約`, `Input`, `Output`, …).
    pub title: String,
    /// Section body as plain text (whitespace-collapsed).
    pub body_text: String,
    /// Section body as raw HTML, for renderers that need markup
    /// (`KaTeX`, lists, code blocks).
    pub body_html: String,
}

/// A sample pair extracted from `Sample Input` / `Sample Output` blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sample {
    /// `Sample Input` block contents (verbatim text).
    pub input: String,
    /// Matching `Sample Output` block contents.
    pub output: String,
}

/// Statement for one language (`data-lang="ja"` / `"en"` / …).
#[derive(Clone, Debug, PartialEq)]
pub struct LocalizedStatement {
    /// Language tag from `data-lang`.
    pub lang: String,
    /// Non-sample sections in document order.
    pub sections: Vec<StatementSection>,
    /// Input/output sample pairs in document order.
    pub samples: Vec<Sample>,
}

/// Parsed problem statement page.
#[derive(Clone, Debug, PartialEq)]
pub struct ProblemStatement {
    /// Contest id.
    pub contest: String,
    /// Task screen name.
    pub task: String,
    /// `Score: N points` when present (ABC-style); `None` for contests
    /// without a point display (e.g. AHC continuous score, spike #9 §7).
    pub score: Option<i64>,
    /// `Time Limit:` label value.
    pub time_limit: Option<String>,
    /// `Memory Limit:` label value.
    pub memory_limit: Option<String>,
    /// Per-language statements; typically `ja` and `en`.
    pub statements: Vec<LocalizedStatement>,
}

/// Parses a problem statement page.
///
/// Statement containers are elements carrying a `data-lang` attribute;
/// inside each, `h3` headings delimit sections and `pre` blocks following
/// `Sample Input`/`Sample Output` headings become [`Sample`] pairs.
///
/// # Errors
///
/// Returns [`Error::Parse`] when no `data-lang` statement container or no
/// recognizable task URL is found.
pub fn parse_problem_statement(html: &str, url: &str) -> Result<ProblemStatement, Error> {
    let (contest, task) = task_from_url(url)
        .ok_or_else(|| parse_err("problem statement", format!("cannot parse task URL {url}")))?;
    let document = document(html);

    let lang_selector = Selector::parse("[data-lang]")
        .map_err(|err| parse_err("problem statement", err.to_string()))?;
    let mut statements = Vec::new();
    for container in document.select(&lang_selector) {
        let lang = container
            .value()
            .attr("data-lang")
            .unwrap_or_default()
            .to_owned();
        if lang.is_empty() {
            continue;
        }
        statements.push(parse_localized(&container, lang));
    }
    if statements.is_empty() {
        return Err(parse_err(
            "problem statement",
            "no [data-lang] statement container found",
        ));
    }

    let text = super::page_lines(&document);
    Ok(ProblemStatement {
        contest,
        task,
        score: extract_score(&text),
        time_limit: super::labeled_value(&text, "Time Limit"),
        memory_limit: super::labeled_value(&text, "Memory Limit"),
        statements,
    })
}

/// `(contest, task)` from `/contests/{c}/tasks/{t}` URLs (absolute or
/// path-only).
pub(crate) fn task_from_url(url: &str) -> Option<(String, String)> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let path = path.split_once("://").map_or(path, |(_, rest)| {
        rest.split_once('/').map_or("", |(_, path)| path)
    });
    let path = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    };
    let rest = path.strip_prefix("/contests/")?;
    let mut segments = rest.split('/');
    let contest = segments.next()?;
    if segments.next()? != "tasks" {
        return None;
    }
    let task = segments.next()?;
    (segments.next().is_none() && !contest.is_empty() && !task.is_empty())
        .then(|| (contest.to_owned(), task.to_owned()))
}

/// `Score: N points` → `N`. Tolerates `Score: 200` without the unit and
/// rejects lookalikes whose value is not numeric.
fn extract_score(text: &str) -> Option<i64> {
    let start = text.find("Score:")? + "Score:".len();
    let rest = text[start..].trim_start();
    let digit_len = rest
        .chars()
        .take_while(char::is_ascii_digit)
        .map(char::len_utf8)
        .sum::<usize>();
    if digit_len == 0 {
        return None;
    }
    let (digits, after) = rest.split_at(digit_len);
    let after = after.trim_start();
    if !(after.is_empty() || after.starts_with("point")) {
        return None;
    }
    digits.parse().ok()
}

/// Walks one `[data-lang]` container: `h3` headings delimit sections;
/// `Sample Input`/`Sample Output` + `pre` sequences form samples.
fn parse_localized(container: &ElementRef<'_>, lang: String) -> LocalizedStatement {
    let h3_selector = Selector::parse("h3").expect("static selector");
    let pre_selector = Selector::parse("pre").expect("static selector");

    let headings: Vec<ElementRef<'_>> = container.select(&h3_selector).collect();
    let mut sections = Vec::new();
    let mut samples = Vec::new();
    let mut pending_input: Option<String> = None;

    for (index, heading) in headings.iter().enumerate() {
        let next_heading = headings.get(index + 1).map(|next| next.id());
        let title = text_of(heading);
        let (body_text, body_html, pre_text) =
            collect_section_body(heading, next_heading, &pre_selector);

        if is_sample_heading(&title, "input") {
            pending_input = pre_text;
            continue;
        }
        if is_sample_heading(&title, "output") {
            if let (Some(input), Some(output)) = (pending_input.take(), pre_text) {
                samples.push(Sample { input, output });
            }
            continue;
        }
        sections.push(StatementSection {
            title,
            body_text,
            body_html,
        });
    }

    LocalizedStatement {
        lang,
        sections,
        samples,
    }
}

fn is_sample_heading(title: &str, kind: &str) -> bool {
    let lower = title.to_lowercase();
    lower.contains("sample") && lower.contains(kind)
}

/// Collects the siblings between `heading` and `next_heading` (by node
/// id), returning collapsed text, raw HTML, and the first `pre` text.
fn collect_section_body(
    heading: &ElementRef<'_>,
    next_heading: Option<ego_tree::NodeId>,
    pre_selector: &Selector,
) -> (String, String, Option<String>) {
    let mut text_parts = Vec::new();
    let mut html_parts = Vec::new();
    let mut pre_text = None;
    let mut current = heading.next_sibling();
    while let Some(node) = current {
        if next_heading.is_some_and(|id| node.id() == id) {
            break;
        }
        match node.value() {
            Node::Text(text) => {
                text_parts.push(text.to_string());
            }
            Node::Element(_) => {
                if let Some(element) = ElementRef::wrap(node) {
                    text_parts.push(element.text().collect::<String>());
                    html_parts.push(element.html());
                    if pre_text.is_none() {
                        pre_text = first_pre_text(&element, pre_selector);
                    }
                }
            }
            _ => {}
        }
        current = node.next_sibling();
    }
    let body_text = text_parts
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (body_text, html_parts.join(""), pre_text)
}

/// First `pre` inside `element` (the element itself counts when it is a
/// `pre`), as trimmed text.
fn first_pre_text(element: &ElementRef<'_>, pre_selector: &Selector) -> Option<String> {
    let pre = if pre_selector.matches(element) {
        Some(*element)
    } else {
        element.select(pre_selector).next()
    }?;
    Some(pre.text().collect::<String>().trim_end().to_owned())
}
