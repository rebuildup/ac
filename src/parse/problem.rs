//! Task list (`GET /contests/{id}/tasks`) and problem statement
//! (`GET /contests/{id}/tasks/{task}`) parsers.
//!
//! Real statement pages carry per-language sections under
//! `#task-statement > span.lang > span.lang-{lang}`; samples are `h3`
//! headings (`Sample Input N` / `入力例 N`) followed by `<pre>` blocks.

use scraper::{ElementRef, Selector};

use super::{document, labeled_value, page_lines, parse_err, selector, text_of};
use crate::error::Result;

/// One row of the task list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskSummary {
    /// Task screen name (`abc351_a`).
    pub screen_name: String,
    /// Official problem label from the tasks table's first column
    /// (`A`, `B`, … — raw text, not yet normalized).
    pub label: String,
}

/// Parses the task list table.
///
/// # Errors
///
/// When no `/tasks/{screen}` links are found (markup change or error
/// page).
pub fn parse_task_list(html: &str) -> Result<Vec<TaskSummary>> {
    let document = document(html);
    let row_selector = selector("tr", "task list")?;
    let cell_selector = selector("td", "task list")?;
    let link_selector = selector("a[href*='/tasks/']", "task list")?;

    let mut tasks = Vec::new();
    for row in document.select(&row_selector) {
        // The first cell is the 問題 column: its task link carries the
        // official short label (`A`). The title cell links the same
        // task with a longer text and is not the label source.
        let first_cell = row.select(&cell_selector).next();
        let label_link = first_cell.and_then(|cell| {
            cell.select(&link_selector).find(|link| {
                task_screen_name(link.value().attr("href").unwrap_or_default()).is_some()
            })
        });
        let (label, screen_name) = if let Some(link) = label_link {
            let label = text_of(&link);
            let Some(screen_name) = task_screen_name(link.value().attr("href").unwrap_or_default())
            else {
                continue;
            };
            (label, screen_name)
        } else {
            // The row links a task but the 問題 column carries no
            // label link: keep the screen name with an empty label so
            // `atc join` fails loudly on the missing official
            // identifier instead of silently dropping the problem.
            let Some(link) = row.select(&link_selector).find(|link| {
                task_screen_name(link.value().attr("href").unwrap_or_default()).is_some()
            }) else {
                continue;
            };
            let Some(screen_name) = task_screen_name(link.value().attr("href").unwrap_or_default())
            else {
                continue;
            };
            (String::new(), screen_name)
        };
        tasks.push(TaskSummary { screen_name, label });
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

/// One labeled block inside a localized statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatementSection {
    /// Section heading (`制約`, `Input`, `Output`, …).
    pub title: String,
    /// Section body as whitespace-collapsed plain text.
    pub body_text: String,
}

/// A sample input/output pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sample {
    /// `Sample Input` block contents (verbatim text).
    pub input: String,
    /// Matching `Sample Output` block contents.
    pub output: String,
}

/// Statement for one language.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalizedStatement {
    /// Language tag (`ja`, `en`, …).
    pub lang: String,
    /// Non-sample sections in document order.
    pub sections: Vec<StatementSection>,
    /// Sample pairs in document order.
    pub samples: Vec<Sample>,
}

/// Parsed problem statement page.
#[derive(Clone, Debug, PartialEq)]
pub struct ProblemStatement {
    /// Contest slug.
    pub contest: String,
    /// Task screen name.
    pub task: String,
    /// `Score: N points` when present.
    pub score: Option<i64>,
    /// `Time Limit:` value.
    pub time_limit: Option<String>,
    /// `Memory Limit:` value.
    pub memory_limit: Option<String>,
    /// Per-language statements (typically `ja` and `en`).
    pub statements: Vec<LocalizedStatement>,
}

/// Parses a problem statement page.
///
/// # Errors
///
/// When no statement container or no content is found.
pub fn parse_problem_statement(html: &str, contest: &str, task: &str) -> Result<ProblemStatement> {
    let document = document(html);
    let statements = statement_containers(&document);
    if statements.is_empty() {
        return Err(parse_err(
            "problem statement",
            "no statement container found (#task-statement .lang or [data-lang])",
        ));
    }
    if statements
        .iter()
        .all(|s| s.sections.is_empty() && s.samples.is_empty())
    {
        return Err(parse_err(
            "problem statement",
            "statement containers found but no sections or samples extracted",
        ));
    }
    let text = page_lines(&document);
    Ok(ProblemStatement {
        contest: contest.to_owned(),
        task: task.to_owned(),
        score: extract_score(&text),
        time_limit: extract_limit(&text, "Time Limit", "実行時間制限"),
        memory_limit: extract_limit(&text, "Memory Limit", "メモリ制限"),
        statements,
    })
}

fn statement_containers(document: &scraper::Html) -> Vec<LocalizedStatement> {
    let span_selector =
        Selector::parse("#task-statement > span.lang > span").expect("static selector");
    let mut statements: Vec<LocalizedStatement> = document
        .select(&span_selector)
        .filter_map(|span| {
            let lang = span
                .value()
                .attr("class")
                .and_then(lang_from_class)
                .map(str::to_owned)?;
            Some(parse_localized(&span, lang))
        })
        .collect();
    if !statements.is_empty() {
        return statements;
    }
    // Fallback: single-language pages carry the statement directly in
    // `#task-statement` (`.part` blocks with `h3` + `section`).
    if let Ok(task_selector) = Selector::parse("#task-statement") {
        if let Some(container) = document.select(&task_selector).next() {
            statements.push(parse_localized(&container, "und".to_owned()));
        }
    }
    statements
}

fn lang_from_class(class: &str) -> Option<&str> {
    class
        .split_whitespace()
        .find_map(|token| token.strip_prefix("lang-"))
        .filter(|lang| !lang.is_empty())
}

fn parse_localized(container: &ElementRef<'_>, lang: String) -> LocalizedStatement {
    let h3_selector = Selector::parse("h3").expect("static selector");
    let pre_selector = Selector::parse("pre").expect("static selector");
    let headings: Vec<ElementRef<'_>> = container.select(&h3_selector).collect();
    let mut sections = Vec::new();
    let mut samples = Vec::new();
    let mut pending_input: Option<String> = None;

    for (index, heading) in headings.iter().enumerate() {
        let next_heading = headings.get(index + 1).copied();
        let title = text_of(heading);
        let body = collect_section_body(heading, next_heading.as_ref(), &pre_selector);
        if is_sample_heading(&title, "input") {
            pending_input = body.first_pre;
            continue;
        }
        if is_sample_heading(&title, "output") {
            if let (Some(input), Some(output)) = (pending_input.take(), body.first_pre) {
                samples.push(Sample { input, output });
            }
            continue;
        }
        sections.push(StatementSection {
            title,
            body_text: body.text,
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
    if lower.contains("sample") && lower.contains(kind) {
        return true;
    }
    match kind {
        "input" => title.contains("入力例"),
        "output" => title.contains("出力例"),
        _ => false,
    }
}

struct SectionBody {
    text: String,
    first_pre: Option<String>,
}

fn collect_section_body(
    heading: &ElementRef<'_>,
    next_heading: Option<&ElementRef<'_>>,
    pre_selector: &Selector,
) -> SectionBody {
    let mut text_parts = Vec::new();
    let mut first_pre = None;
    let mut current = heading.next_sibling();
    while let Some(node) = current {
        if next_heading.is_some_and(|next| node.id() == next.id()) {
            break;
        }
        match node.value() {
            scraper::node::Node::Text(text) => text_parts.push(text.to_string()),
            scraper::node::Node::Element(_) => {
                if let Some(element) = ElementRef::wrap(node) {
                    text_parts.push(element.text().collect::<String>());
                    if first_pre.is_none() {
                        first_pre = first_pre_text(&element, pre_selector);
                    }
                }
            }
            _ => {}
        }
        current = node.next_sibling();
    }
    SectionBody {
        text: text_parts
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        first_pre,
    }
}

fn first_pre_text(element: &ElementRef<'_>, pre_selector: &Selector) -> Option<String> {
    if pre_selector.matches(element) {
        return Some(element.text().collect::<String>().trim_end().to_owned());
    }
    element
        .select(pre_selector)
        .next()
        .map(|pre| pre.text().collect::<String>().trim_end().to_owned())
}

fn extract_score(text: &str) -> Option<i64> {
    ["Score", "配点"].iter().find_map(|marker| {
        for (index, _) in text.match_indices(*marker) {
            let rest = text[index + marker.len()..].trim_start();
            let Some(rest) = rest.strip_prefix(':') else {
                continue;
            };
            let rest = rest.trim_start();
            let digit_len = rest
                .chars()
                .take_while(char::is_ascii_digit)
                .map(char::len_utf8)
                .sum::<usize>();
            if digit_len == 0 {
                continue;
            }
            let (digits, after) = rest.split_at(digit_len);
            let after = after.trim_start();
            if after.is_empty() || after.starts_with("point") || after.starts_with('点') {
                return digits.parse().ok();
            }
        }
        None
    })
}

fn extract_limit(text: &str, english: &str, japanese: &str) -> Option<String> {
    let value = labeled_value(text, english).or_else(|| labeled_value(text, japanese))?;
    let value = value.split('/').next().unwrap_or(&value).trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// Selects the statement to display: requested `lang`, else `ja`,
/// else the first available.
#[must_use]
pub fn select_statement<'a>(
    statement: &'a ProblemStatement,
    lang: Option<&str>,
) -> Option<&'a LocalizedStatement> {
    if let Some(lang) = lang {
        return statement
            .statements
            .iter()
            .find(|s| s.lang.eq_ignore_ascii_case(lang));
    }
    statement
        .statements
        .iter()
        .find(|s| s.lang.eq_ignore_ascii_case("ja"))
        .or_else(|| statement.statements.first())
}
