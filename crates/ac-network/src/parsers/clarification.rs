//! Clarifications list (`GET /contests/{id}/clarifications`) parser
//! (spike #9 §2). The endpoint is `robots.txt`-disallowed — fetch it
//! on demand only ([`DataKind::Clarifications`]).

use scraper::Selector;

use super::{document, parse_err, text_of};
use crate::error::Error;

/// One Clar row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clarification {
    /// Task the question refers to, when the row links one.
    pub task: Option<String>,
    /// Asker's display name.
    pub user: Option<String>,
    /// Question subject (件名).
    pub subject: String,
    /// Whether the entry is marked public.
    pub public: Option<bool>,
    /// Created/updated timestamps as printed.
    pub created_at: Option<String>,
    /// Updated timestamp as printed, when distinct.
    pub updated_at: Option<String>,
}

/// Parses the clarifications table.
///
/// Column order follows the fixture contract: task, user, subject,
/// public marker, created, updated. Cells are matched tolerantly —
/// links identify the task (`/tasks/{screen}`) and user (`/users/{name}`)
/// cells regardless of position.
///
/// # Errors
///
/// Returns [`Error::Parse`] when no table rows with a subject cell are
/// found.
pub fn parse_clarifications(html: &str) -> Result<Vec<Clarification>, Error> {
    let document = document(html);
    let row_selector =
        Selector::parse("tr").map_err(|err| parse_err("clarifications", err.to_string()))?;
    let cell_selector =
        Selector::parse("td").map_err(|err| parse_err("clarifications", err.to_string()))?;
    let task_link = Selector::parse("a[href*='/tasks/']")
        .map_err(|err| parse_err("clarifications", err.to_string()))?;
    let user_link = Selector::parse("a[href^='/users/']")
        .map_err(|err| parse_err("clarifications", err.to_string()))?;

    let mut clarifications = Vec::new();
    for row in document.select(&row_selector) {
        let cells: Vec<scraper::ElementRef<'_>> = row.select(&cell_selector).collect();
        if cells.len() < 3 {
            continue;
        }
        let texts: Vec<String> = cells.iter().map(|cell| text_of(cell)).collect();

        let task = cells.iter().find_map(|cell| {
            cell.select(&task_link).next().map(|link| {
                link.value()
                    .attr("href")
                    .and_then(|href| href.rsplit('/').next())
                    .unwrap_or_default()
                    .to_owned()
            })
        });
        let user = cells.iter().find_map(|cell| {
            cell.select(&user_link)
                .next()
                .map(|link| text_of(&link))
                .filter(|name| !name.is_empty())
        });

        // Subject: first cell that is neither the task nor user cell and
        // does not look like a timestamp or public marker. Per the
        // fixture contract it is the third cell.
        let subject = texts.get(2).cloned().unwrap_or_default();
        if subject.is_empty() {
            continue;
        }

        let public = texts
            .iter()
            .find_map(|text| match text.to_lowercase().as_str() {
                "yes" | "public" | "公開" => Some(true),
                "no" | "private" | "非公開" => Some(false),
                _ => None,
            });

        let timestamps: Vec<&String> = texts
            .iter()
            .filter(|text| looks_like_timestamp(text))
            .collect();
        clarifications.push(Clarification {
            task: task.filter(|task| !task.is_empty()),
            user,
            subject,
            public,
            created_at: timestamps.first().map(|text| (*text).clone()),
            updated_at: timestamps.get(1).map(|text| (*text).clone()),
        });
    }
    if clarifications.is_empty() {
        return Err(parse_err("clarifications", "no clarification rows found"));
    }
    Ok(clarifications)
}

/// `2024-01-06 21:00:00+0900`-style timestamps contain a date and time.
fn looks_like_timestamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 16
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[13] == b':'
        && bytes[16..].contains(&b':')
}
