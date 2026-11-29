//! User profile page (`GET /users/{user}`) parser (spike #9 §2).
//! Rating details are also available via `history/json`; the profile
//! page is the fallback/complement.
//!
//! Real pages mark the user with an `a.username` link and carry the
//! stats in `table.dl-table` rows (`<th>` label / `<td>` value) — there
//! are no `Label:` colons to scan for.

use scraper::Selector;

use super::{document, first_text, parse_err, text_of};
use crate::error::Error;

/// Profile fields extracted from the user page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserProfile {
    /// Screen name parsed from the request URL.
    pub user: String,
    /// `Rating` row value.
    pub rating: Option<i64>,
    /// `Highest Rating` row value.
    pub highest_rating: Option<i64>,
    /// `Rank` row value (`48th (Top 0.04%)` → `48`).
    pub rank: Option<i64>,
    /// Dan label from the `Highest Rating` row (e.g. `6 Dan`).
    pub dan: Option<String>,
    /// `Rated Matches` count.
    pub rated_matches: Option<i64>,
    /// `Last Competed` row value.
    pub last_competed: Option<String>,
}

/// Parses a user profile page.
///
/// # Errors
///
/// Returns [`Error::Parse`] when the page lacks the profile marker
/// (`a.username` link or a heading) — likely a login wall or markup
/// change.
pub fn parse_user_profile(html: &str, url: &str) -> Result<UserProfile, Error> {
    let user = user_from_url(url)
        .ok_or_else(|| parse_err("user profile", format!("cannot parse user URL {url}")))?;
    let document = document(html);
    let username_selector =
        Selector::parse("a.username").map_err(|err| parse_err("user profile", err.to_string()))?;
    let marked = document.select(&username_selector).next().is_some()
        || first_text(&document, "h1").is_some()
        || first_text(&document, "h2").is_some();
    if !marked {
        return Err(parse_err("user profile", "no profile marker found"));
    }

    let fields = dl_table_fields(&document);
    let highest = fields.get("Highest Rating").map(String::as_str);
    Ok(UserProfile {
        user,
        rating: fields.get("Rating").and_then(|v| parse_number(v)),
        highest_rating: highest.and_then(parse_number),
        rank: fields.get("Rank").and_then(|v| parse_number(v)),
        dan: highest.and_then(extract_dan),
        rated_matches: fields.get("Rated Matches").and_then(|v| parse_number(v)),
        last_competed: fields.get("Last Competed").cloned(),
    })
}

/// `label → value` map from every `table.dl-table` row (`th`/`td`
/// pairs). First occurrence wins when a label repeats.
fn dl_table_fields(document: &scraper::Html) -> std::collections::HashMap<String, String> {
    let row_selector = Selector::parse("table.dl-table tr").expect("static selector");
    let header_selector = Selector::parse("th").expect("static selector");
    let value_selector = Selector::parse("td").expect("static selector");
    let mut fields = std::collections::HashMap::new();
    for row in document.select(&row_selector) {
        let (Some(header), Some(value)) = (
            row.select(&header_selector).next(),
            row.select(&value_selector).next(),
        ) else {
            continue;
        };
        let label = text_of(&header);
        let cell_text = text_of(&value);
        if !label.is_empty() && !cell_text.is_empty() {
            fields.entry(label).or_insert(cell_text);
        }
    }
    fields
}

/// `… 6 Dan …` inside a rating cell → `6 Dan`.
fn extract_dan(value: &str) -> Option<String> {
    let tokens: Vec<&str> = value.split_whitespace().collect();
    for (index, token) in tokens.iter().enumerate() {
        if token.eq_ignore_ascii_case("dan") {
            return index
                .checked_sub(1)
                .and_then(|prev| tokens.get(prev))
                .map(|prev| format!("{prev} {token}"));
        }
    }
    None
}

fn user_from_url(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let path = path.split_once("://").map_or(path, |(_, rest)| {
        rest.split_once('/').map_or("", |(_, path)| path)
    });
    let path = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    };
    let user = path.strip_prefix("/users/")?;
    (!user.is_empty() && !user.contains('/')).then(|| user.to_owned())
}

/// First integer in a label value (`1682` from `1682` or `1682 (Max: ...)`).
fn parse_number(text: &str) -> Option<i64> {
    let digits: String = text
        .chars()
        .skip_while(|c| !c.is_ascii_digit() && *c != '-')
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    digits.parse().ok()
}
