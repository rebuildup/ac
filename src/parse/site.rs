//! Small site-wide parsers: CSRF token, account handle, contest
//! registration signal.

use scraper::Selector;

use super::{document, parse_err, selector, text_of};
use crate::error::Result;

/// Extracts the CSRF token: hidden `input[name="csrf_token"]` first,
/// then the `csrfToken` JS variable `AtCoder` emits.
#[must_use]
pub fn extract_csrf_token(html: &str) -> Option<String> {
    let document = document(html);
    if let Ok(input_selector) = Selector::parse("input[name=\"csrf_token\"]") {
        if let Some(input) = document.select(&input_selector).next() {
            if let Some(value) = input.value().attr("value") {
                if !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
    }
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

/// `true` when the contest page offers `/contests/{slug}/register`.
#[must_use]
pub fn registerable(html: &str, contest: &str) -> bool {
    html.contains(&format!("/contests/{contest}/register"))
}

/// Extracts the signed-in account handle: the name segment of the
/// first `/users/{name}` link on `/settings`.
#[must_use]
pub fn account_from_settings(html: &str) -> Option<String> {
    let document = document(html);
    let selector = Selector::parse("a[href*='/users/']").ok()?;
    document.select(&selector).find_map(|element| {
        let href = element.value().attr("href")?;
        account_from_href(href)
    })
}

fn account_from_href(href: &str) -> Option<String> {
    let rest = href.split("/users/").nth(1)?;
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    (!name.is_empty()).then_some(name)
}

/// Heading text of the page (`h1`, falling back to `<title>`).
#[must_use]
pub fn page_title(html: &str) -> Option<String> {
    let document = document(html);
    if let Ok(h1) = selector("h1", "page title") {
        if let Some(text) = document.select(&h1).next().map(|e| text_of(&e)) {
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    if let Ok(title_selector) = selector("title", "page title") {
        return document
            .select(&title_selector)
            .next()
            .map(|e| text_of(&e))
            .filter(|t| !t.is_empty())
            .map(|t| {
                t.split(" - AtCoder")
                    .next()
                    .unwrap_or(t.as_str())
                    .trim()
                    .to_owned()
            });
    }
    None
}

/// Error wrapper kept for callers that parse contest detail pages.
#[allow(dead_code)]
pub fn require_title(html: &str, what: &str) -> Result<String> {
    page_title(html).ok_or_else(|| parse_err(what, "no heading found"))
}
