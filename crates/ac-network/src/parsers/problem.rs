//! Task list (`GET /contests/{id}/tasks`) and problem statement
//! (`GET /contests/{id}/tasks/{task}`) parsers (spike #9 §2).
//!
//! Real statement pages carry per-language sections under
//! `#task-statement > span.lang > span.lang-{lang}` (`data-lang`
//! attributes appear only on the language-flag icons); samples are
//! `h3` + `pre` pairs (`Sample Input N`/`入力例 N` style headings);
//! score appears as `Score: N points` / `配点 : N 点`. Math may be
//! KaTeX-rendered — sections keep both text and raw HTML so downstream
//! renderers can choose (spike #9 §7).

use ac_services::ProblemRef;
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
        // Real rows carry two links to the same task — the assignment
        // letter (`A`) and the display name; prefer the longer text.
        let Some(link) = row
            .select(&link_selector)
            .filter(|link| {
                task_screen_name(link.value().attr("href").unwrap_or_default()).is_some()
            })
            .max_by_key(|link| text_of(link).len())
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
    /// Block-level text lines in document order: one entry per
    /// paragraph/list item/`<br>`-separated run, with math containers
    /// resolved to their TeX `annotation` when present. `<pre>` blocks
    /// contribute their verbatim text (internal newlines kept) as a
    /// single entry. Used by constraint/input-format extraction (#26).
    pub body_lines: Vec<String>,
    /// Verbatim text of every `<pre>` block in the section, in order.
    pub pre_texts: Vec<String>,
}

/// A sample pair extracted from `Sample Input` / `Sample Output` blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sample {
    /// `Sample Input` block contents (verbatim text).
    pub input: String,
    /// Matching `Sample Output` block contents.
    pub output: String,
}

/// Statement for one language (`lang-ja` / `lang-en` / `data-lang`).
#[derive(Clone, Debug, PartialEq)]
pub struct LocalizedStatement {
    /// Language tag (`ja`, `en`, …).
    pub lang: String,
    /// Non-sample sections in document order.
    pub sections: Vec<StatementSection>,
    /// Input/output sample pairs in document order.
    pub samples: Vec<Sample>,
}

/// Parsed problem statement page.
#[derive(Clone, Debug, PartialEq)]
pub struct ProblemStatement {
    /// Official contest and task identity.
    pub problem_ref: ProblemRef,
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
/// Statement containers are the per-language spans under
/// `#task-statement > span.lang` (real markup, class `lang-{lang}`);
/// `[data-lang]` containers are accepted as a fallback. Inside each,
/// `h3` headings delimit sections and `pre` blocks following sample
/// headings become [`Sample`] pairs.
///
/// # Errors
///
/// Returns [`Error::Parse`] when no statement container is found, or
/// when every container yields no sections and no samples — the
/// latter indicates a markup change rather than a legitimately empty
/// statement.
pub fn parse_problem_statement(html: &str, url: &str) -> Result<ProblemStatement, Error> {
    let (contest, task) = task_from_url(url)
        .ok_or_else(|| parse_err("problem statement", format!("cannot parse task URL {url}")))?;
    let problem_ref = ProblemRef::new(contest, task)
        .map_err(|err| parse_err("problem statement", err.to_string()))?;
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
        .all(|statement| statement.sections.is_empty() && statement.samples.is_empty())
    {
        return Err(parse_err(
            "problem statement",
            "statement containers found but no sections or samples extracted",
        ));
    }

    let text = super::page_lines(&document);
    Ok(ProblemStatement {
        problem_ref,
        score: extract_score(&text),
        time_limit: extract_limit(&text, "Time Limit", "実行時間制限"),
        memory_limit: extract_limit(&text, "Memory Limit", "メモリ制限"),
        statements,
    })
}

/// All localized statement containers on the page: the real
/// `#task-statement > span.lang > span.lang-{lang}` structure first,
/// then `[data-lang]` containers as a fallback.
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
    if let Ok(lang_selector) = Selector::parse("[data-lang]") {
        statements = document
            .select(&lang_selector)
            .filter_map(|container| {
                let lang = container
                    .value()
                    .attr("data-lang")
                    .unwrap_or_default()
                    .to_owned();
                (!lang.is_empty()).then(|| parse_localized(&container, lang))
            })
            .collect();
    }
    statements
}

/// `lang-ja` / `lang-en` class token → `ja` / `en`.
fn lang_from_class(class: &str) -> Option<&str> {
    class
        .split_whitespace()
        .find_map(|token| token.strip_prefix("lang-"))
        .filter(|lang| !lang.is_empty())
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

/// `Score: N points` / `配点 : N 点` → `N`. Tolerates whitespace
/// around the colon and rejects lookalikes whose value is not numeric.
/// Real pages print the score inside the per-language statement spans,
/// so both the English and Japanese markers are tried.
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

/// Time/memory limit label → value. Real pages localize the header
/// line (`Time Limit:`/`実行時間制限:`, `Memory Limit:`/`メモリ制限:`)
/// and print paired limits as `X / Y`, so the value is cut at `/`.
fn extract_limit(text: &str, english: &str, japanese: &str) -> Option<String> {
    let value =
        super::labeled_value(text, english).or_else(|| super::labeled_value(text, japanese))?;
    let value = value.split('/').next().unwrap_or(&value).trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// Walks one language container: `h3` headings delimit sections;
/// sample headings + `pre` sequences form samples.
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
        let body = collect_section_body(heading, next_heading, &pre_selector);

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
            body_html: body.html,
            body_lines: body.lines,
            pre_texts: body.pres,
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
    // Japanese statements number samples as `入力例 N` / `出力例 N`.
    match kind {
        "input" => title.contains("入力例"),
        "output" => title.contains("出力例"),
        _ => false,
    }
}

/// Everything [`collect_section_body`] extracts from one section.
struct SectionBody {
    /// Whitespace-collapsed text (legacy [`StatementSection::body_text`]).
    text: String,
    /// Concatenated element HTML (legacy [`StatementSection::body_html`]).
    html: String,
    /// First `<pre>` text, for sample pairing.
    first_pre: Option<String>,
    /// Block-level lines (see [`StatementSection::body_lines`]).
    lines: Vec<String>,
    /// All `<pre>` texts verbatim (see [`StatementSection::pre_texts`]).
    pres: Vec<String>,
}

/// Collects the siblings between `heading` and `next_heading` (by node
/// id): collapsed text, raw HTML, first `pre` text, block-level lines,
/// and every `pre` text.
fn collect_section_body(
    heading: &ElementRef<'_>,
    next_heading: Option<ego_tree::NodeId>,
    pre_selector: &Selector,
) -> SectionBody {
    let mut text_parts = Vec::new();
    let mut html_parts = Vec::new();
    let mut pres = Vec::new();
    let mut sink = LineSink::default();
    let mut current = heading.next_sibling();
    while let Some(node) = current {
        if next_heading.is_some_and(|id| node.id() == id) {
            break;
        }
        match node.value() {
            Node::Text(text) => {
                text_parts.push(text.to_string());
                sink.push_text(text);
            }
            Node::Element(_) => {
                if let Some(element) = ElementRef::wrap(node) {
                    text_parts.push(element.text().collect::<String>());
                    html_parts.push(element.html());
                    for pre in pre_texts_in(&element, pre_selector) {
                        pres.push(pre);
                    }
                    walk_lines(&element, &mut sink);
                }
            }
            _ => {}
        }
        current = node.next_sibling();
    }
    sink.flush();
    let first_pre = pres.first().cloned();
    SectionBody {
        text: text_parts
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        html: html_parts.join(""),
        first_pre,
        lines: sink.lines,
        pres,
    }
}

/// Every `pre` inside `element` (the element itself counts when it is a
/// `pre`), as trimmed text, in document order.
fn pre_texts_in(element: &ElementRef<'_>, pre_selector: &Selector) -> Vec<String> {
    if pre_selector.matches(element) {
        return vec![element.text().collect::<String>().trim_end().to_owned()];
    }
    element
        .select(pre_selector)
        .map(|pre| pre.text().collect::<String>().trim_end().to_owned())
        .collect()
}

/// Accumulates [`StatementSection::body_lines`]: text nodes append to
/// the pending line; block-level tags, `<br>`, and `<pre>` flush it.
#[derive(Default)]
struct LineSink {
    lines: Vec<String>,
    current: String,
}

impl LineSink {
    /// Emits the pending line (whitespace-collapsed) when non-empty.
    fn flush(&mut self) {
        let line = self
            .current
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        self.current.clear();
        if !line.is_empty() {
            self.lines.push(line);
        }
    }

    fn push_text(&mut self, text: &str) {
        self.current.push_str(text);
    }

    /// Emits a `<pre>` block verbatim (internal newlines preserved).
    fn push_pre(&mut self, element: &ElementRef<'_>) {
        self.flush();
        let text = element.text().collect::<String>();
        let text = text.strip_prefix('\n').unwrap_or(&text);
        let text = text.trim_end();
        if !text.trim().is_empty() {
            self.lines.push(text.to_owned());
        }
    }
}

/// `true` for tags that terminate the current extracted line.
fn is_line_break(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "br"
            | "dd"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hr"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "ul"
    )
}

/// `true` for non-content containers.
fn is_skipped(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "noscript" | "template" | "svg")
}

/// `true` for MathJax/KaTeX containers whose rendered text is unreliable;
/// the TeX `annotation` child is the canonical extraction source (#26).
fn is_math_element(element: &ElementRef<'_>) -> bool {
    if matches!(
        element.value().name(),
        "math" | "mjx-container" | "semantics"
    ) {
        return true;
    }
    element.value().attr("class").is_some_and(|class| {
        class
            .split_whitespace()
            .any(|c| c == "katex" || c.starts_with("MathJax"))
    })
}

/// TeX source inside a math element's `annotation`, preferring
/// `application/x-tex`-style encodings.
fn annotation_text(element: &ElementRef<'_>) -> Option<String> {
    let selector = Selector::parse("annotation").expect("static selector");
    let mut fallback = None;
    for annotation in element.select(&selector) {
        let text = annotation.text().collect::<String>();
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let encoding = annotation
            .value()
            .attr("encoding")
            .unwrap_or_default()
            .to_ascii_lowercase();
        if encoding.contains("tex") {
            return Some(text.to_owned());
        }
        fallback.get_or_insert_with(|| text.to_owned());
    }
    fallback
}

/// Recursively appends `element`'s contribution to `sink`.
fn walk_lines(element: &ElementRef<'_>, sink: &mut LineSink) {
    let name = element.value().name();
    if is_skipped(name) {
        return;
    }
    if is_math_element(element) {
        if let Some(tex) = annotation_text(element) {
            sink.push_text(&tex);
        }
        return;
    }
    if name == "pre" {
        sink.push_pre(element);
        return;
    }
    let breaks = is_line_break(name);
    if breaks {
        sink.flush();
    }
    for child in element.children() {
        match child.value() {
            Node::Text(text) => sink.push_text(text),
            Node::Element(_) => {
                if let Some(child_element) = ElementRef::wrap(child) {
                    walk_lines(&child_element, sink);
                }
            }
            _ => {}
        }
    }
    if breaks {
        sink.flush();
    }
}
