//! Contest list (`GET /contests/`) and detail (`GET /contests/{id}`)
//! parsers (spike #9 §2).

use scraper::Selector;

use super::{document, first_text, labeled_value_line, page_lines, parse_err, text_of};
use crate::error::Error;

/// One row of the contest list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContestSummary {
    /// Contest screen name (`abc351`).
    pub id: String,
    /// Display name (`ABC 351` style).
    pub name: String,
    /// Start time as printed on the page (unparsed text).
    pub starts_at: Option<String>,
    /// Duration as printed (e.g. `120 minutes`).
    pub duration: Option<String>,
    /// Rated range as printed (e.g. `Rated (Div. 1)`); `None` when the
    /// contest is unrated.
    pub rated_range: Option<String>,
}

/// Parses the contest list page. Rows are located by their
/// `/contests/{id}` link; the remaining cells are positional per the
/// fixture contract (start, duration, rated range).
///
/// # Errors
///
/// Returns [`Error::Parse`] when no contest links are found — the page
/// shape changed or an error/login page was served.
pub fn parse_contest_list(html: &str) -> Result<Vec<ContestSummary>, Error> {
    let document = document(html);
    let row_selector =
        Selector::parse("tr").map_err(|err| parse_err("contest list", err.to_string()))?;
    let link_selector = Selector::parse("a[href^='/contests/']")
        .map_err(|err| parse_err("contest list", err.to_string()))?;
    let cell_selector =
        Selector::parse("td").map_err(|err| parse_err("contest list", err.to_string()))?;

    let mut contests = Vec::new();
    for row in document.select(&row_selector) {
        let Some(link) = row.select(&link_selector).next() else {
            continue;
        };
        let href = link.value().attr("href").unwrap_or_default();
        let Some(id) = contest_id_from_path(href) else {
            continue;
        };
        // Cells other than the one containing the contest link, in
        // document order. A lone `-` cell carries no information
        // (unrated/permanent rows) and is dropped.
        let cells: Vec<String> = row
            .select(&cell_selector)
            .filter(|cell| {
                cell.select(&link_selector).next().is_none_or(|other| {
                    contest_id_from_path(other.value().attr("href").unwrap_or_default()).as_deref()
                        != Some(id.as_str())
                })
            })
            .map(|cell| text_of(&cell))
            .filter(|text| !text.is_empty() && text != "-")
            .collect();
        contests.push(ContestSummary {
            id,
            name: text_of(&link),
            starts_at: cells.first().cloned(),
            duration: cells.get(1).cloned(),
            rated_range: cells.get(2).cloned(),
        });
    }
    if contests.is_empty() {
        return Err(parse_err(
            "contest list",
            "no /contests/ links found in table rows",
        ));
    }
    Ok(contests)
}

/// Detail fields of `GET /contests/{id}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContestDetail {
    /// Page heading (contest name).
    pub title: Option<String>,
    /// `Duration:` label value.
    pub duration: Option<String>,
    /// `Rated Range:` label value.
    pub rated_range: Option<String>,
    /// `Penalty:` label value.
    pub penalty: Option<String>,
}

/// Parses the contest detail page.
///
/// # Errors
///
/// Returns [`Error::Parse`] when the page has no recognizable heading —
/// likely a login wall, error page, or markup change.
pub fn parse_contest_detail(html: &str) -> Result<ContestDetail, Error> {
    let document = document(html);
    let title = first_text(&document, "h1").or_else(|| {
        first_text(&document, "title").map(|title| {
            title
                .split(" - AtCoder")
                .next()
                .unwrap_or(title.as_str())
                .trim()
                .to_owned()
        })
    });
    if title.is_none() {
        return Err(parse_err("contest detail", "no heading found"));
    }
    let text = page_lines(&document);
    // Line-start matching keeps `Contest Duration:` (the header's
    // start/end timestamps) from shadowing the statement's
    // `Duration: N minutes`.
    Ok(ContestDetail {
        title,
        duration: labeled_value_line(&text, "Duration"),
        rated_range: labeled_value_line(&text, "Rated Range"),
        penalty: labeled_value_line(&text, "Penalty"),
    })
}

/// Extracts the contest id from a `/contests/{id}` path (single segment).
pub(crate) fn contest_id_from_path(path: &str) -> Option<String> {
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let rest = path.strip_prefix("/contests/")?;
    let id = rest.split('/').next()?;
    (!id.is_empty() && !id.contains('/')).then(|| id.to_owned())
}

/// Facts extracted from `GET /contests/{id}/rules` for session setup
/// (issue #23). The rules page is prose + tables; this parser pulls only
/// the signals the session layer needs — division offerings and the
/// long-term format hint — and leaves interpretation to `ac-session`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RulesPageInfo {
    /// Division labels found verbatim on the page (e.g. `With AI`,
    /// `Human Only`), in first-seen order.
    pub divisions: Vec<String>,
    /// The page describes a long-term (multi-day) contest format.
    pub long_term: bool,
}

/// Parses the contest rules page into [`RulesPageInfo`].
///
/// Division detection is literal substring matching on the page text —
/// the rules document remains the authority and ambiguous pages simply
/// yield an empty `divisions` list (the session layer surfaces that as
/// "division unknown" rather than guessing).
///
/// # Errors
///
/// Returns [`Error::Parse`] when the page has no recognizable heading.
pub fn parse_rules_page(html: &str) -> Result<RulesPageInfo, Error> {
    let document = document(html);
    if first_text(&document, "h1").is_none() && first_text(&document, "title").is_none() {
        return Err(parse_err("contest rules", "no heading found"));
    }
    let text = page_lines(&document);
    let mut divisions = Vec::new();
    for label in ["With AI", "Human Only"] {
        if text.contains(label) && !divisions.iter().any(|d| d == label) {
            divisions.push(label.to_owned());
        }
    }
    let lower = text.to_lowercase();
    Ok(RulesPageInfo {
        divisions,
        long_term: lower.contains("long-term") || text.contains("長期"),
    })
}

/// Extracts the `csrf_token` value embedded in a page — the hidden
/// `input[name="csrf_token"]` first, then the `csrfToken` JS variable
/// `AtCoder` emits for its forms (used by the register POST, spike #7).
#[must_use]
pub fn extract_csrf_token(html: &str) -> Option<String> {
    let document = document(html);
    if let Ok(selector) = Selector::parse("input[name=\"csrf_token\"]") {
        if let Some(input) = document.select(&selector).next() {
            if let Some(value) = input.value().attr("value") {
                if !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
    }
    // Fallback: `var csrfToken = "...";` / `csrfToken = '...'` in scripts.
    for quote in ['"', '\''] {
        let needle = format!("csrfToken = {quote}");
        if let Some(start) = html.find(&needle) {
            let rest = &html[start + needle.len()..];
            if let Some(end) = rest.find(quote) {
                let token = &rest[..end];
                if !token.is_empty() {
                    return Some(token.to_owned());
                }
            }
        }
    }
    None
}

/// Convenience for callers combining list + detail fetches.
#[must_use]
pub fn contest_page_url(id: &str) -> String {
    format!("{}/contests/{id}", crate::session::ATCODER_BASE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contest_id_from_path_variants() {
        assert_eq!(
            contest_id_from_path("/contests/abc351").as_deref(),
            Some("abc351")
        );
        assert_eq!(
            contest_id_from_path("/contests/abc351/tasks").as_deref(),
            Some("abc351")
        );
        assert_eq!(contest_id_from_path("/users/x").as_deref(), None);
        assert_eq!(contest_id_from_path("/contests/").as_deref(), None);
    }

    #[test]
    fn rules_page_extracts_divisions_and_long_term() {
        let html = r"<html><head><title>Rules - AtCoder</title></head><body>
            <h1>AHC 001 Rules</h1>
            <p>This is a long-term contest. Division: With AI / Human Only.</p>
        </body></html>";
        let info = parse_rules_page(html).expect("parse");
        assert_eq!(info.divisions, vec!["With AI", "Human Only"]);
        assert!(info.long_term);
    }

    #[test]
    fn rules_page_without_signals_is_empty() {
        let html = "<html><body><h1>ABC 351 Rules</h1><p>120 minutes.</p></body></html>";
        let info = parse_rules_page(html).expect("parse");
        assert_eq!(info.divisions.len(), 0);
        assert!(!info.long_term);
    }

    #[test]
    fn csrf_token_prefers_hidden_input() {
        let html = r#"<html><body>
            <input type="hidden" name="csrf_token" value="tok-123">
            <script>var csrfToken = "other";</script>
        </body></html>"#;
        assert_eq!(extract_csrf_token(html).as_deref(), Some("tok-123"));
    }

    #[test]
    fn csrf_token_falls_back_to_js_variable() {
        let html = r"<html><body><script>var csrfToken = 'js-tok';</script></body></html>";
        assert_eq!(extract_csrf_token(html).as_deref(), Some("js-tok"));
        assert_eq!(extract_csrf_token("<html></html>"), None);
    }
}
