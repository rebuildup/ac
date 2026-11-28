//! Tool archive discovery and download (H-01, spike #11 §1, spike #9 §2).
//!
//! Official tool ZIPs are linked from each contest task page as
//! `https://img.atcoder.jp/<contest>/<random>.zip` (plus a
//! `<random>_windows.zip` prebuilt variant). This module scans task-page
//! HTML for those links and fetches bytes through the injectable
//! [`ToolFetcher`] seam — production wiring adapts
//! `ac_network::Transport`, tests use fixtures.

use crate::toolset::Error;

/// Fetches remote bytes for toolset acquisition.
///
/// Implementations must not log response headers; URLs carry no
/// credentials. One `get` per call keeps the seam trivially mockable.
pub trait ToolFetcher: Send + Sync {
    /// Downloads the full body of `url`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Fetch`] or [`Error::HttpStatus`] on failure.
    fn get(&self, url: &str) -> Result<Vec<u8>, Error>;
}

/// Task page URL for `(contest, task)` on `atcoder.jp`.
#[must_use]
pub fn task_page_url(contest: &str, task: &str) -> String {
    format!("https://atcoder.jp/contests/{contest}/tasks/{task}")
}

/// One official tool archive link found on a task page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolArchiveLink {
    /// Absolute archive URL.
    pub url: String,
    /// `true` for the `_windows.zip` prebuilt-binary variant, which is
    /// recorded but not built on unix (Windows support is Phase 2,
    /// ADR-0006).
    pub windows: bool,
}

/// Host that serves official tool archives (spike #11 §1).
const ARCHIVE_HOST: &str = "img.atcoder.jp";

/// Scans task-page HTML for official tool archive URLs.
///
/// The scan is a plain substring search for `img.atcoder.jp` URLs ending
/// in `.zip`; it tolerates `href`/`src` attributes and surrounding
/// markup without requiring an HTML parser in the domain crate.
#[must_use]
pub fn find_tool_archives(html: &str) -> Vec<ToolArchiveLink> {
    let mut links = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find(ARCHIVE_HOST) {
        // Expand left to the scheme (`https://` or protocol-relative `//`).
        let before = &rest[..pos];
        let scheme_start = before
            .rfind("https://")
            .or_else(|| before.rfind("http://"))
            .filter(|idx| {
                // Only accept the scheme when nothing but whitespace or a
                // quote separates it from the host.
                before[*idx + "https://".len()..pos]
                    .chars()
                    .all(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '('))
            });
        let start = match scheme_start {
            Some(idx) => idx,
            None => {
                // Protocol-relative `//img.atcoder.jp/...`.
                let proto = before
                    .rfind("//")
                    .filter(|idx| before[*idx + 2..pos].is_empty());
                match proto {
                    Some(idx) => {
                        // Keep an explicit `https:` prefix when present;
                        // otherwise the `//host` token is normalized below.
                        if before[..idx].ends_with("https:") {
                            idx - "https:".len()
                        } else {
                            idx
                        }
                    }
                    None => {
                        rest = &rest[pos + ARCHIVE_HOST.len()..];
                        continue;
                    }
                }
            }
        };
        // Expand right to the end of the URL token.
        let after_host = &rest[pos..];
        let end = after_host
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | '>' | '`'))
            .unwrap_or(after_host.len());
        let token = &rest[start..pos + end];
        let token = token.split(['?', '#']).next().unwrap_or(token);
        if token.ends_with(".zip") {
            let url = if token.starts_with("https://") {
                token.to_owned()
            } else {
                format!("https:{token}")
            };
            let windows = url.ends_with("_windows.zip");
            if !links.iter().any(|link: &ToolArchiveLink| link.url == url) {
                links.push(ToolArchiveLink { url, windows });
            }
        }
        rest = &rest[pos + ARCHIVE_HOST.len()..];
    }
    links
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_zip_links_and_windows_variant() {
        let html = r#"
            <a href="https://img.atcoder.jp/ahc074/AdcJXWH4.zip">tools</a>
            <a href="https://img.atcoder.jp/ahc074/AdcJXWH4_windows.zip">win</a>
            <img src="https://example.com/not-a-tool.zip">
        "#;
        let links = find_tool_archives(html);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].url, "https://img.atcoder.jp/ahc074/AdcJXWH4.zip");
        assert!(!links[0].windows);
        assert!(links[1].windows);
    }

    #[test]
    fn handles_protocol_relative_and_quoted_urls() {
        let html = r#"<a href='//img.atcoder.jp/x/y.zip'>t</a>"#;
        let links = find_tool_archives(html);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].url, "https://img.atcoder.jp/x/y.zip");
    }

    #[test]
    fn ignores_non_zip_and_dedupes() {
        let html = r#"
            https://img.atcoder.jp/a/b.png
            https://img.atcoder.jp/a/b.zip https://img.atcoder.jp/a/b.zip
        "#;
        let links = find_tool_archives(html);
        assert_eq!(links.len(), 1);
    }

    #[test]
    fn task_page_url_shape() {
        assert_eq!(
            task_page_url("ahc074", "ahc074_a"),
            "https://atcoder.jp/contests/ahc074/tasks/ahc074_a"
        );
    }
}
