//! Tolerant parsers for official `AtCoder` pages (contract seam).
//!
//! Official markup is non-contractual: every parser is best-effort and
//! returns [`AppError::env`] with a `what` label on unexpected
//! structure. Submodules: [`problem`] (task list + statements),
//! [`submit`] (submit form, post classification, status JSON), and
//! [`site`] (CSRF, account link, submissions table).

pub mod problem;
pub mod site;
pub mod submit;

use scraper::{ElementRef, Html, Selector};

use crate::error::{AppError, Result};

/// Parses `html` into a document.
fn document(html: &str) -> Html {
    Html::parse_document(html)
}

/// Trimmed, whitespace-collapsed text of an element.
fn text_of(element: &ElementRef<'_>) -> String {
    element
        .text()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Page text with one line per DOM text node.
fn page_lines(document: &Html) -> String {
    document
        .root_element()
        .text()
        .collect::<Vec<_>>()
        .join("\n")
}

/// Finds `value` after a `label:` marker in running page text.
fn labeled_value(text: &str, label: &str) -> Option<String> {
    let needle = format!("{label}:");
    let start = text.find(&needle)? + needle.len();
    text[start..]
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// Selector parse helper; static selectors never fail in practice.
fn selector(pattern: &str, what: &str) -> Result<Selector> {
    Selector::parse(pattern)
        .map_err(|err| AppError::env(format!("internal selector error parsing {what}: {err}")))
}

/// Wraps a low-level failure into an environment parse error.
fn parse_err(what: &str, detail: impl Into<String>) -> AppError {
    AppError::env(format!("cannot parse {what}: {}", detail.into()))
}
