//! Submission-related parsing: the `submissions/me` HTML table and the
//! `status/json` polling shape (spike #8 §4, spike #9 §2).
//!
//! Both endpoints are login-required and `robots.txt`-disallowed —
//! [`DataKind::MySubmissions`] / [`DataKind::SubmissionStatusJson`]. The
//! status JSON is the official frontend's own polling endpoint; its
//! structure is internal and unguaranteed, so only the documented shape
//! is modeled and unknown fields are ignored.

use scraper::Selector;
use serde::Deserialize;

use super::{document, parse_err, text_of};
use crate::error::Error;

/// One row of `GET /contests/{c}/submissions/me` (spike #8 §4.1 column
/// order).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmissionRow {
    /// Submission time as printed (`%Y-%m-%d %H:%M:%S%z`-ish text).
    pub submitted_at: String,
    /// Problem display name.
    pub problem: String,
    /// Task screen name extracted from the problem link, when present.
    pub task: Option<String>,
    /// Language display name.
    pub language: String,
    /// Score cell (AHC contests show points here; `-` otherwise).
    pub score: Option<String>,
    /// Code size cell (`N Byte`).
    pub code_size: Option<String>,
    /// Judge status text (`AC`, `WA`, `N/M AC`, …).
    pub status: String,
    /// Execution time cell (`N ms`).
    pub elapsed: Option<String>,
    /// Memory cell (`N KB`).
    pub memory: Option<String>,
    /// Official submission id from the detail link, when present.
    pub submission_id: Option<String>,
}

/// Parses the `submissions/me` table (newest first).
///
/// # Errors
///
/// Returns [`Error::Parse`] when no rows with a detail link are found —
/// typical causes are the login wall or a markup change.
pub fn parse_my_submissions(html: &str) -> Result<Vec<SubmissionRow>, Error> {
    let document = document(html);
    let row_selector =
        Selector::parse("tr").map_err(|err| parse_err("submissions/me", err.to_string()))?;
    let cell_selector =
        Selector::parse("td").map_err(|err| parse_err("submissions/me", err.to_string()))?;
    let detail_link = Selector::parse("a[href*='/submissions/']")
        .map_err(|err| parse_err("submissions/me", err.to_string()))?;
    let task_link = Selector::parse("a[href*='/tasks/']")
        .map_err(|err| parse_err("submissions/me", err.to_string()))?;

    let mut rows = Vec::new();
    for row in document.select(&row_selector) {
        let cells: Vec<scraper::ElementRef<'_>> = row.select(&cell_selector).collect();
        if cells.len() < 7 {
            continue;
        }
        let detail = cells.iter().find_map(|cell| {
            cell.select(&detail_link).next().and_then(|link| {
                submission_id_from_href(link.value().attr("href").unwrap_or_default())
            })
        });
        let Some(submission_id) = detail else {
            continue;
        };
        let texts: Vec<String> = cells.iter().map(|cell| text_of(cell)).collect();
        let task = cells.iter().find_map(|cell| {
            cell.select(&task_link).next().and_then(|link| {
                link.value()
                    .attr("href")
                    .and_then(|href| href.rsplit('/').next())
                    .map(str::to_owned)
            })
        });
        rows.push(SubmissionRow {
            submitted_at: texts.first().cloned().unwrap_or_default(),
            problem: texts.get(1).cloned().unwrap_or_default(),
            task,
            language: texts.get(3).cloned().unwrap_or_default(),
            score: non_empty(texts.get(4)),
            code_size: non_empty(texts.get(5)),
            status: texts.get(6).cloned().unwrap_or_default(),
            elapsed: non_empty(texts.get(7)),
            memory: non_empty(texts.get(8)),
            submission_id: Some(submission_id),
        });
    }
    if rows.is_empty() {
        return Err(parse_err(
            "submissions/me",
            "no submission rows found (login wall or markup change?)",
        ));
    }
    Ok(rows)
}

fn non_empty(value: Option<&String>) -> Option<String> {
    value
        .filter(|text| !text.is_empty() && *text != "-")
        .cloned()
}

/// Submission id from `/contests/{c}/submissions/{id}` hrefs.
fn submission_id_from_href(href: &str) -> Option<String> {
    let path = href.split(['?', '#']).next().unwrap_or(href);
    let id = path.rsplit('/').next()?;
    id.parse::<u64>().ok().map(|_| id.to_owned())
}

/// `GET /contests/{c}/submissions/me/status/json` response (spike #8
/// §4.2). `Interval` is the server-suggested poll delay; `null` means
/// judging finished.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct SubmissionStatusResponse {
    /// Suggested poll interval in milliseconds; `None` when all watched
    /// submissions reached a final state.
    #[serde(rename = "Interval", default)]
    pub interval_ms: Option<u64>,
    /// Per-submission status keyed by submission id.
    #[serde(rename = "Result", default)]
    pub results: std::collections::HashMap<String, SubmissionStatusEntry>,
}

/// One entry of [`SubmissionStatusResponse::results`].
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct SubmissionStatusEntry {
    /// Status payload: `N/M AC` progress string while judging, or a
    /// `[verdict, "X ms Y KB"]` pair once final (spike #8 §4.2). Kept as
    /// raw JSON because the official frontend owns this shape.
    #[serde(rename = "Html", default)]
    pub html: serde_json::Value,
    /// Score text for score-based contests, when present.
    #[serde(rename = "Score", default)]
    pub score: Option<String>,
}

/// Parses a `status/json` body.
///
/// # Errors
///
/// Returns [`Error::Parse`] on malformed JSON.
pub fn parse_submission_status(json: &str) -> Result<SubmissionStatusResponse, Error> {
    serde_json::from_str(json).map_err(|err| Error::Parse {
        what: "submission status json",
        detail: err.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submission_id_from_href_variants() {
        assert_eq!(
            submission_id_from_href("/contests/abc001/submissions/12345").as_deref(),
            Some("12345")
        );
        assert_eq!(
            submission_id_from_href("/contests/abc001/tasks/x").as_deref(),
            None
        );
    }
}
