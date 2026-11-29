//! HTML/JSON parsing boundary for official `AtCoder` pages.
//!
//! Everything here is a **contract seam**, not a stable API: official
//! markup is parsed tolerantly, every parser returns [`Error::Parse`]
//! with a `what` label on unexpected structure, and fixtures under
//! `tests/fixtures/` pin the expected shapes (spike #9 §7 — markup is
//! non-contractual and may change without notice).
//!
//! Submodules:
//!
//! - [`contest`]: contest list and detail pages.
//! - [`problem`]: task list and problem statement (per-language sections,
//!   samples, score).
//! - [`clarification`]: Clar list table.
//! - [`submission`]: `submissions/me` table and the `status/json`
//!   polling shape (types only — polling policy is #21/#34).
//! - [`json`]: `users/{user}/history/json` and `standings/json` types.
//! - [`profile`]: user profile page.
//! - [`settings`]: `/settings` session page (account link extraction).

pub mod clarification;
pub mod contest;
pub mod json;
pub mod problem;
pub mod profile;
pub mod settings;
pub mod submission;

use scraper::ElementRef;

use crate::error::Error;

/// Parses `html` into a scraper document.
fn document(html: &str) -> scraper::Html {
    scraper::Html::parse_document(html)
}

/// Trimmed concatenated text of an element.
fn text_of(element: &ElementRef<'_>) -> String {
    element
        .text()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Trimmed text of the first element matching `selector`, if any.
fn first_text(document: &scraper::Html, selector: &str) -> Option<String> {
    document
        .select(&scraper::Selector::parse(selector).ok()?)
        .next()
        .map(|element| text_of(&element))
        .filter(|text| !text.is_empty())
}

/// Page text with one line per DOM text node — preserves enough line
/// structure for [`labeled_value`] scans.
fn page_lines(document: &scraper::Html) -> String {
    document
        .root_element()
        .text()
        .collect::<Vec<_>>()
        .join("\n")
}

/// Finds `value` after a `label:` marker in running page text
/// (e.g. `Duration: 120 minutes`). Returns the remainder of that line.
fn labeled_value(text: &str, label: &str) -> Option<String> {
    labeled_value_impl(text, label, false)
}

/// [`labeled_value`] variant requiring `label:` at the start of a
/// text-node line, so e.g. `Contest Duration:` does not satisfy a
/// `Duration:` lookup.
fn labeled_value_line(text: &str, label: &str) -> Option<String> {
    labeled_value_impl(text, label, true)
}

fn labeled_value_impl(text: &str, label: &str, line_start: bool) -> Option<String> {
    let needle = format!("{label}:");
    let start = if line_start {
        // First line whose trimmed content begins with the marker.
        let mut offset = 0usize;
        let mut found = None;
        for line in text.split_inclusive('\n') {
            if line.trim_start().starts_with(&needle) {
                found = Some(offset + line.len() - line.trim_start().len() + needle.len());
                break;
            }
            offset += line.len();
        }
        found?
    } else {
        text.find(&needle)? + needle.len()
    };
    // The value may share the label's text node or sit on the next
    // line; take the first non-empty line after the marker.
    let value = text[start..]
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    Some(value.to_owned())
}

/// Wraps a low-level failure into [`Error::Parse`].
fn parse_err(what: &'static str, detail: impl Into<String>) -> Error {
    Error::Parse {
        what,
        detail: detail.into(),
    }
}
