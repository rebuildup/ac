//! User profile page (`GET /users/{user}`) parser (spike #9 §2).
//! Rating details are also available via `history/json`; the profile
//! page is the fallback/complement.

use super::{document, first_text, labeled_value, page_lines, parse_err};
use crate::error::Error;

/// Profile fields extracted from the user page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserProfile {
    /// Screen name parsed from the request URL.
    pub user: String,
    /// `Rating:` label value.
    pub rating: Option<i64>,
    /// `Highest Rating:` label value.
    pub highest_rating: Option<i64>,
    /// `Rank:` label value.
    pub rank: Option<i64>,
    /// Dan/colour label, when shown.
    pub dan: Option<String>,
    /// `Rated Matches:` count.
    pub rated_matches: Option<i64>,
    /// `Last Competed:` timestamp text.
    pub last_competed: Option<String>,
}

/// Parses a user profile page.
///
/// # Errors
///
/// Returns [`Error::Parse`] when the page lacks a heading — likely a
/// login wall or markup change.
pub fn parse_user_profile(html: &str, url: &str) -> Result<UserProfile, Error> {
    let user = user_from_url(url)
        .ok_or_else(|| parse_err("user profile", format!("cannot parse user URL {url}")))?;
    let document = document(html);
    if first_text(&document, "h1").is_none() && first_text(&document, "h2").is_none() {
        return Err(parse_err("user profile", "no heading found"));
    }
    let text = page_lines(&document);
    Ok(UserProfile {
        user,
        rating: labeled_value(&text, "Rating").and_then(|v| parse_number(&v)),
        highest_rating: labeled_value(&text, "Highest Rating").and_then(|v| parse_number(&v)),
        rank: labeled_value(&text, "Rank").and_then(|v| parse_number(&v)),
        dan: labeled_value(&text, "Dan"),
        rated_matches: labeled_value(&text, "Rated Matches").and_then(|v| parse_number(&v)),
        last_competed: labeled_value(&text, "Last Competed"),
    })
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
