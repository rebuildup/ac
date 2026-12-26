//! Submission-side parsing: the submit form, POST outcome
//! classification, `status/json` verdicts, and the `submissions/me`
//! table used to discover the official submission id.

use scraper::{ElementRef, Html, Selector};
use serde_json::Value;

use super::{document, parse_err, selector};
use crate::error::Result;
use crate::http::Response;

/// One `data.LanguageId` option on the submit form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LanguageOption {
    /// Value posted as `data.LanguageId`.
    pub id: String,
    /// Official display name.
    pub name: String,
}

/// Parsed submit form.
#[derive(Clone)]
pub struct SubmitForm {
    /// `csrf_token` hidden input.
    pub csrf_token: String,
    /// Language options.
    pub languages: Vec<LanguageOption>,
    /// Task screen names the form accepts.
    pub tasks: Vec<String>,
    /// An explicitly bound task on a task-page form.
    pub fixed_task: Option<String>,
    /// Form action from the official response.
    pub action: String,
    /// The official page asks the browser to complete Turnstile.
    pub requires_browser: bool,
}

/// Parses a submit form from a task page or `/contests/{c}/submit`.
///
/// A task page can omit its form. A malformed or ambiguous form
/// returns an error so callers cannot mistake it for an absent form.
pub fn parse_submit_form(html: &str) -> Result<Option<SubmitForm>> {
    let document = document(html);
    let form_selector = selector("form", "submit form")?;
    let csrf_selector = selector("input[name=csrf_token]:not([disabled])", "submit form")?;
    let lang_selector = selector(
        "select[name='data.LanguageId']:not([disabled])",
        "submit form",
    )?;
    let option_selector = selector(
        "option:not([disabled]):not(optgroup[disabled] option)",
        "submit form",
    )?;
    let task_select = selector(
        "select[name='data.TaskScreenName']:not([disabled])",
        "submit form",
    )?;
    let task_input = selector(
        "input[name='data.TaskScreenName']:not([disabled])",
        "submit form",
    )?;
    let mut parsed = None;

    for form in document.select(&form_selector) {
        let mut languages = form.select(&lang_selector);
        let mut task_selects = form.select(&task_select);
        let mut task_inputs = form.select(&task_input);
        let (language, task_options, fixed_task) =
            (languages.next(), task_selects.next(), task_inputs.next());
        if language.is_none() && task_options.is_none() && fixed_task.is_none() {
            continue;
        }
        if parsed.is_some()
            || languages.next().is_some()
            || task_selects.next().is_some()
            || task_inputs.next().is_some()
        {
            return Err(parse_err(
                "submit form",
                "multiple submission forms or controls",
            ));
        }
        let action = form.value().attr("action").unwrap_or_default();
        if !form
            .value()
            .attr("method")
            .is_some_and(|method| method.eq_ignore_ascii_case("post"))
        {
            return Err(parse_err("submit form", "missing POST method"));
        }
        let mut csrf_inputs = form.select(&csrf_selector);
        let csrf_token = csrf_inputs
            .next()
            .and_then(option_value)
            .ok_or_else(|| parse_err("submit form", "missing CSRF control"))?;
        if csrf_inputs.next().is_some() {
            return Err(parse_err("submit form", "multiple CSRF controls"));
        }
        let languages = language
            .into_iter()
            .flat_map(|select| select.select(&option_selector))
            .filter_map(|option| {
                let id = option_value(option)?;
                let name = option
                    .text()
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                Some(LanguageOption { id, name })
            })
            .collect();
        let tasks = task_options
            .into_iter()
            .flat_map(|select| select.select(&option_selector))
            .filter_map(option_value)
            .collect();
        parsed = Some(SubmitForm {
            csrf_token,
            languages,
            tasks,
            fixed_task: fixed_task.map(|input| option_value(input).unwrap_or_default()),
            action: action.to_owned(),
            requires_browser: requires_browser(&document),
        });
    }
    if parsed.is_none() && requires_browser(&document) {
        return Err(parse_err(
            "submit form",
            "page requires browser authentication",
        ));
    }
    Ok(parsed)
}

fn option_value(element: ElementRef<'_>) -> Option<String> {
    element
        .value()
        .attr("value")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// Recognize the widget or its loader without reading any token or sitekey.
fn requires_browser(document: &Html) -> bool {
    Selector::parse(
        "[data-sitekey], .cf-turnstile, [name='cf-turnstile-response'], script[src*='challenges.cloudflare.com/turnstile/']",
    )
    .is_ok_and(|selector| document.select(&selector).next().is_some())
}

/// Outcome of the submit POST.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PostOutcome {
    /// Redirect to the submissions page — accepted.
    Accepted {
        /// `Location` header when present.
        location: Option<String>,
    },
    /// Provable non-acceptance (4xx or re-rendered form with an
    /// `alert-danger` notice).
    Rejected {
        /// Human-readable reason.
        reason: String,
    },
    /// Ambiguous outcome; the submission may or may not exist.
    Unknown {
        /// Human-readable reason.
        reason: String,
    },
}

/// Classifies the submit POST response.
#[must_use]
pub fn classify_post_response(response: &Response, contest: &str) -> PostOutcome {
    if (300..400).contains(&response.status) {
        if let Some(location) = response
            .location()
            .filter(|_| matches!(response.status, 302 | 303))
        {
            let path = location
                .strip_prefix("https://atcoder.jp")
                .unwrap_or(location);
            let path = path.split(['?', '#']).next().unwrap_or_default();
            if path == format!("/contests/{contest}/submissions/me") {
                return PostOutcome::Accepted {
                    location: Some(location.to_owned()),
                };
            }
        }
        return PostOutcome::Unknown {
            reason: format!(
                "redirect without submissions/me target (http {})",
                response.status
            ),
        };
    }
    if matches!(
        response.status,
        400 | 401 | 403 | 404 | 405 | 413 | 415 | 422 | 429
    ) {
        return PostOutcome::Rejected {
            reason: format!("http {}", response.status),
        };
    }
    if response.status == 200
        && Selector::parse(".alert-danger").is_ok_and(|selector| {
            document(&response.text())
                .select(&selector)
                .next()
                .is_some()
        })
    {
        return PostOutcome::Rejected {
            reason: "the submission form displayed an error".to_owned(),
        };
    }
    PostOutcome::Unknown {
        reason: format!("unclassified http {}", response.status),
    }
}

/// Judge verdict codes that end result tracking.
const FINAL_CODES: &[&str] = &[
    "AC", "WA", "TLE", "MLE", "RE", "CE", "IE", "OLE", "QLE", "CLE",
];
/// Codes that mean still judging.
const JUDGING_CODES: &[&str] = &["WJ", "WR"];

/// Classification of one `status/json` `Html` payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusClass {
    /// Terminal verdict code (`AC`, `WA`, …).
    Final(String),
    /// Still judging.
    Judging,
    /// Unrecognized payload; keep polling.
    Unknown,
}

/// Classifies a raw `status/json` `html` value.
#[must_use]
pub fn classify_status_html(html: &Value) -> StatusClass {
    match html {
        Value::Array(items) => items
            .first()
            .and_then(Value::as_str)
            .map_or(StatusClass::Unknown, classify_status_text),
        Value::String(text) => classify_status_text(text),
        _ => StatusClass::Unknown,
    }
}

fn classify_status_text(text: &str) -> StatusClass {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return StatusClass::Unknown;
    }
    if trimmed.contains('<') {
        return classify_status_html_fragment(trimmed);
    }
    if looks_like_progress(trimmed) || JUDGING_CODES.contains(&trimmed) {
        return StatusClass::Judging;
    }
    if FINAL_CODES.contains(&trimmed) {
        return StatusClass::Final(trimmed.to_owned());
    }
    StatusClass::Unknown
}

/// Verdict extraction from the live HTML-fragment shape
/// (`<span title="Wrong Answer">WA</span>` + timing cells).
fn classify_status_html_fragment(html: &str) -> StatusClass {
    for candidate in [html_attr(html, "title"), span_inner_text(html)]
        .into_iter()
        .flatten()
    {
        if let Some(code) = verdict_name_to_code(&candidate) {
            return classify_status_text(&code);
        }
        let class = classify_status_text(&candidate);
        if !matches!(class, StatusClass::Unknown) {
            return class;
        }
    }
    StatusClass::Unknown
}

/// `title="..."` of the first tag carrying one.
fn html_attr(html: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let at = html.find(&needle)? + needle.len();
    let rest = &html[at..];
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let end = rest[1..].find(quote)? + 1;
    Some(rest[1..end].to_owned())
}

/// Inner text of the first `<span>`.
fn span_inner_text(html: &str) -> Option<String> {
    let start = html.find("<span")?;
    let open_end = html[start..].find('>')? + start;
    let close = html[open_end + 1..].find("</span>")? + open_end + 1;
    let text = html[open_end + 1..close].trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Maps tooltip names to short verdict codes.
fn verdict_name_to_code(name: &str) -> Option<String> {
    let code = match name.trim() {
        "Accepted" => "AC",
        "Wrong Answer" => "WA",
        "Time Limit Exceeded" => "TLE",
        "Memory Limit Exceeded" => "MLE",
        "Runtime Error" => "RE",
        "Compile Error" => "CE",
        "Internal Error" => "IE",
        "Output Limit Exceeded" => "OLE",
        "Judging" => "WJ",
        _ => return None,
    };
    Some(code.to_owned())
}

fn looks_like_progress(text: &str) -> bool {
    let Some((done, total)) = text.split_once('/') else {
        return false;
    };
    !done.trim().is_empty()
        && done.trim().chars().all(|c| c.is_ascii_digit())
        && total
            .trim()
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
}

/// One row of `GET /contests/{c}/submissions/me`.
#[derive(Clone, Debug)]
pub struct SubmissionRow {
    /// Official submission id.
    pub submission_id: String,
    /// Task screen name from the problem link.
    pub task: Option<String>,
    /// Language cell text on the known 10-column layout; `None` when
    /// the row does not match that layout.
    pub language: Option<String>,
    /// `N Byte` code-size cell on the known 10-column layout.
    pub code_size: Option<u64>,
}

/// Column count of the current `submissions/me` layout
/// (time, problem, user, language, score, code size, status, elapsed,
/// memory, detail link). Language/code-size metadata is only read
/// positionally when the row matches this count — a layout change
/// must degrade to "unknown", never to a wrong value.
const KNOWN_COLUMNS: usize = 10;

/// Parses the newest-first `submissions/me` table.
///
/// This feeds the pre-POST baseline, so it fails closed: a genuine
/// empty table yields an empty vec, but a missing/unrecognizable
/// table or a malformed data row is an error. Callers must abort
/// before `POST`ing rather than track against a corrupt baseline
/// (#768). Unauthenticated requests never reach this parser — the
/// transport layer already rejects `/login` redirects.
pub fn parse_my_submissions(html: &str) -> Result<Vec<SubmissionRow>> {
    let document = document(html);
    let Some(table) = submissions_table(&document) else {
        return Err(parse_err(
            "submissions/me",
            "no submissions table found (missing table or unexpected page)",
        ));
    };
    let row_selector = selector("tr", "submissions/me")?;
    let cell_selector = selector("td", "submissions/me")?;
    let detail_link = selector("a[href*='/submissions/']", "submissions/me")?;
    let task_link = selector("a[href*='/tasks/']", "submissions/me")?;

    let mut rows = Vec::new();
    for row in table.select(&row_selector) {
        let cells: Vec<ElementRef<'_>> = row.select(&cell_selector).collect();
        if cells.is_empty() {
            continue;
        }
        // Single-cell colspan rows are the table's empty-state
        // placeholder, not data.
        if cells.len() == 1 && cells[0].value().attr("colspan").is_some() {
            continue;
        }
        let mut detail_ids = cells.iter().flat_map(|cell| {
            cell.select(&detail_link).filter_map(|link| {
                submission_id_from_href(link.value().attr("href").unwrap_or_default())
            })
        });
        let Some(submission_id) = detail_ids.next() else {
            return Err(parse_err(
                "submissions/me",
                "malformed row: data row without a submission detail link",
            ));
        };
        if detail_ids.next().is_some() {
            return Err(parse_err(
                "submissions/me",
                "malformed row: multiple submission detail links",
            ));
        }
        let task = cells.iter().find_map(|cell| {
            cell.select(&task_link).next().and_then(|link| {
                link.value()
                    .attr("href")
                    .and_then(|href| href.split(['?', '#']).next())
                    .and_then(|path| path.rsplit('/').next())
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
            })
        });
        let (language, code_size) = if cells.len() == KNOWN_COLUMNS {
            (cell_text(&cells[3]), code_size(&cells[5]))
        } else {
            (None, None)
        };
        rows.push(SubmissionRow {
            submission_id,
            task,
            language,
            code_size,
        });
    }
    Ok(rows)
}

/// Locates the submissions table: a table already listing submission
/// detail links is unambiguous; otherwise the `.panel-submission`
/// panel or a header row naming problem/result columns identifies
/// the (possibly empty) table. Anything else means the page is not
/// a usable `submissions/me` response.
fn submissions_table(document: &Html) -> Option<ElementRef<'_>> {
    let table_selector = selector("table", "submissions/me").ok()?;
    let detail_link = selector("a[href*='/submissions/']", "submissions/me").ok()?;
    for table in document.select(&table_selector) {
        if table.select(&detail_link).next().is_some() {
            return Some(table);
        }
    }
    // Empty table: no detail links anywhere, so fall back to the
    // submissions panel container, then to header shape.
    let panel_selector = selector("div.panel-submission table", "submissions/me").ok()?;
    document
        .select(&panel_selector)
        .next()
        .or_else(|| header_table(document))
}

/// Fallback for markup drift: a table whose header names the
/// problem and result columns is the submissions table even with no
/// data rows.
fn header_table(document: &Html) -> Option<ElementRef<'_>> {
    let table_selector = selector("table", "submissions/me").ok()?;
    let header_selector = selector("th", "submissions/me").ok()?;
    document.select(&table_selector).find(|table| {
        let header = table
            .select(&header_selector)
            .map(|th| th.text().collect::<String>().to_lowercase())
            .collect::<Vec<_>>()
            .join(" ");
        header.contains("problem") && (header.contains("result") || header.contains("status"))
    })
}

/// Trimmed text of a table cell, `None` when empty.
fn cell_text(cell: &ElementRef<'_>) -> Option<String> {
    let text = super::text_of(cell);
    (!text.is_empty()).then_some(text)
}

/// `N Byte` → `N`; anything else is `None` (unknown, never wrong).
fn code_size(cell: &ElementRef<'_>) -> Option<u64> {
    let text = super::text_of(cell);
    text.strip_suffix("Byte")?
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|size| *size > 0)
}

fn submission_id_from_href(href: &str) -> Option<String> {
    let path = href.split(['?', '#']).next().unwrap_or(href);
    let id = path.rsplit('/').next()?;
    id.parse::<u64>().ok().map(|_| id.to_owned())
}

#[cfg(test)]
mod tests;
