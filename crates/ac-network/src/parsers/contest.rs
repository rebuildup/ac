//! Contest list (`GET /contests/`) and detail (`GET /contests/{id}`)
//! parsers (spike #9 §2).

use scraper::Selector;

use super::{document, first_text, labeled_value, page_lines, parse_err, text_of};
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
        // document order.
        let cells: Vec<String> = row
            .select(&cell_selector)
            .filter(|cell| {
                cell.select(&link_selector).next().is_none_or(|other| {
                    contest_id_from_path(other.value().attr("href").unwrap_or_default()).as_deref()
                        != Some(id.as_str())
                })
            })
            .map(|cell| text_of(&cell))
            .filter(|text| !text.is_empty())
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
    Ok(ContestDetail {
        title,
        duration: labeled_value(&text, "Duration"),
        rated_range: labeled_value(&text, "Rated Range"),
        penalty: labeled_value(&text, "Penalty"),
    })
}

/// Extracts the contest id from a `/contests/{id}` path (single segment).
pub(crate) fn contest_id_from_path(path: &str) -> Option<String> {
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let rest = path.strip_prefix("/contests/")?;
    let id = rest.split('/').next()?;
    (!id.is_empty() && !id.contains('/')).then(|| id.to_owned())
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
}
