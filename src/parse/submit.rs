//! Submission-side parsing: the submit form, POST outcome
//! classification, `status/json` verdicts, and the `submissions/me`
//! table used to discover the official submission id.

use scraper::{ElementRef, Selector};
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
#[derive(Clone, Debug)]
pub struct SubmitForm {
    /// `csrf_token` hidden input.
    pub csrf_token: String,
    /// Language options.
    pub languages: Vec<LanguageOption>,
    /// Task screen names the form accepts.
    pub tasks: Vec<String>,
    /// Cloudflare Turnstile sitekey when the POST is challenged.
    pub turnstile_sitekey: Option<String>,
}

/// Parses the submit form from a task page or `/contests/{c}/submit`.
///
/// # Errors
///
/// When no form carrying `csrf_token` is found.
pub fn parse_submit_form(html: &str) -> Result<SubmitForm> {
    let document = document(html);
    let form_selector = selector("form", "submit form")?;
    let csrf_selector = selector("input[name=\"csrf_token\"]", "submit form")?;
    let lang_selector = selector("select[name=\"data.LanguageId\"]", "submit form")?;
    let option_selector = selector("option", "submit form")?;
    let task_select_selector = selector("select[name=\"data.TaskScreenName\"]", "submit form")?;
    let task_input_selector = selector("input[name=\"data.TaskScreenName\"]", "submit form")?;

    for form in document.select(&form_selector) {
        let Some(csrf_token) = form
            .select(&csrf_selector)
            .find_map(|input| input.value().attr("value"))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
        else {
            continue;
        };
        let languages: Vec<LanguageOption> = form
            .select(&lang_selector)
            .flat_map(|select| select.select(&option_selector))
            .filter_map(|option| {
                let id = option.value().attr("value")?.trim().to_owned();
                if id.is_empty() {
                    return None;
                }
                let name = option.text().collect::<String>().trim().to_owned();
                (!name.is_empty()).then_some(LanguageOption { id, name })
            })
            .collect();
        let mut tasks: Vec<String> = form
            .select(&task_select_selector)
            .flat_map(|select| select.select(&option_selector))
            .filter_map(|option| {
                option
                    .value()
                    .attr("value")
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
            })
            .collect();
        tasks.extend(
            form.select(&task_input_selector)
                .filter_map(|input| input.value().attr("value"))
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned),
        );
        tasks.sort();
        tasks.dedup();
        if languages.is_empty() && tasks.is_empty() {
            continue;
        }
        return Ok(SubmitForm {
            csrf_token,
            languages,
            tasks,
            turnstile_sitekey: turnstile_sitekey(&document),
        });
    }
    Err(parse_err("submit form", "no form with csrf_token found"))
}

/// Turnstile sitekey from any `[data-sitekey]` element.
fn turnstile_sitekey(document: &scraper::Html) -> Option<String> {
    let selector = Selector::parse("[data-sitekey]").ok()?;
    document
        .select(&selector)
        .filter_map(|element| element.value().attr("data-sitekey"))
        .map(str::trim)
        .find(|value| !value.is_empty())
        .map(str::to_owned)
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
pub fn classify_post_response(response: &Response) -> PostOutcome {
    if (300..400).contains(&response.status) {
        if let Some(location) = response.location() {
            if location.contains("/submissions/me") {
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
    if (400..500).contains(&response.status) {
        return PostOutcome::Rejected {
            reason: format!("http {}", response.status),
        };
    }
    if let Some(reason) = rejection_reason(response) {
        return PostOutcome::Rejected { reason };
    }
    PostOutcome::Unknown {
        reason: format!("unclassified http {}", response.status),
    }
}

/// `alert-danger` notice text on a re-rendered submit page.
fn rejection_reason(response: &Response) -> Option<String> {
    let html = response.text();
    if !html.contains("alert-danger") {
        return None;
    }
    let document = document(&html);
    let selector = Selector::parse(".alert-danger").ok()?;
    let text = document
        .select(&selector)
        .next()
        .map(|element| {
            element
                .text()
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|text| !text.is_empty());
    Some(
        text.unwrap_or_else(|| {
            format!("atcoder rejected the submission (http {})", response.status)
        }),
    )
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
}

/// Parses the newest-first `submissions/me` table. An empty table
/// (no submissions yet in this contest) yields an empty vec, not an
/// error — only a missing submissions table is a parse failure.
pub fn parse_my_submissions(html: &str) -> Result<Vec<SubmissionRow>> {
    let document = document(html);
    let row_selector = selector("tr", "submissions/me")?;
    let cell_selector = selector("td", "submissions/me")?;
    let detail_link = selector("a[href*='/submissions/']", "submissions/me")?;
    let task_link = selector("a[href*='/tasks/']", "submissions/me")?;

    let mut rows = Vec::new();
    for row in document.select(&row_selector) {
        let cells: Vec<ElementRef<'_>> = row.select(&cell_selector).collect();
        if cells.len() < 7 {
            continue;
        }
        let Some(submission_id) = cells.iter().find_map(|cell| {
            cell.select(&detail_link).next().and_then(|link| {
                submission_id_from_href(link.value().attr("href").unwrap_or_default())
            })
        }) else {
            continue;
        };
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
        rows.push(SubmissionRow {
            submission_id,
            task,
        });
    }
    Ok(rows)
}

fn submission_id_from_href(href: &str) -> Option<String> {
    let path = href.split(['?', '#']).next().unwrap_or(href);
    let id = path.rsplit('/').next()?;
    id.parse::<u64>().ok().map(|_| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_submissions_table_yields_empty_vec() {
        // First-time submitter in a contest: the table renders with
        // headers but no data rows — not a parse failure.
        let html = "<html><body><table><tr><th>id</th></tr><tr><td colspan=\"7\">no data</td></tr></table></body></html>";
        assert!(parse_my_submissions(html).expect("empty table").is_empty());
    }

    #[test]
    fn submissions_row_parses_id_and_task() {
        let html = r#"<table><tr>
            <td><a href="/contests/abc351/submissions/12345">detail</a></td>
            <td></td><td></td><td></td><td></td><td></td>
            <td><a href="/contests/abc351/tasks/abc351_a">A - Problem</a></td>
        </tr></table>"#;
        let rows = parse_my_submissions(html).expect("one row");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].submission_id, "12345");
        assert_eq!(rows[0].task.as_deref(), Some("abc351_a"));
    }
}
