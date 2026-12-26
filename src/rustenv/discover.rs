//! Official-definition discovery: contest rules → dated language
//! list → install-script TOML → official `Cargo.lock`, each hop
//! fetched through the bounded allowlisted [`Fetch`] and parsed into
//! the verified [`OfficialRustEnv`].
//!
//! There is no permanent official index: the dated `language-update`
//! directory rotates with each judge update, so discovery always
//! starts from a *contest rules page* — either the target contest's
//! own (join context) or the most recent contest in the public
//! listing. [`discover_from_toml_url`] is the explicit-URL recovery
//! path when discovery itself cannot reach the list.

use crate::error::{AppError, Result};
use crate::http::ATCODER_BASE;

use super::fetch::Fetch;
use super::lock;
use super::model::{OfficialRustEnv, SyncSources};
use super::parse::{self, ParsedOfficial};

/// `https://atcoder.jp/contests/` — public listing used to pick the
/// reference contest when no target contest is known.
const CONTESTS_URL: &str = "https://atcoder.jp/contests/";

/// A fully discovered and verified official environment plus its
/// provenance.
pub struct Discovery {
    /// Verified environment (lock attached).
    pub env: OfficialRustEnv,
    /// Where each document came from.
    pub sources: SyncSources,
}

/// Discovers the current official Rust environment.
///
/// `contest` anchors discovery at that contest's rules page; `None`
/// picks the most recently started contest from the public listing.
///
/// # Errors
///
/// Fetch failures, missing/ambiguous official links, parse or
/// cross-validation failures — every one fail-closed.
pub fn discover(fetch: &dyn Fetch, contest: Option<&str>) -> Result<Discovery> {
    let (rules_url, contest_id) = if let Some(id) = contest {
        (
            format!("{ATCODER_BASE}/contests/{id}/rules"),
            Some(id.to_owned()),
        )
    } else {
        let id = reference_contest(fetch)?;
        (format!("{ATCODER_BASE}/contests/{id}/rules"), Some(id))
    };
    let rules_html = fetch_text(fetch, &rules_url)?;
    let list_urls = parse::parse_rules_language_list_urls(&rules_html);
    let language_list_url = list_urls.first().cloned().ok_or_else(|| {
        AppError::usage(format!(
            "{rules_url} links no dated language-update list; the official layout may have changed"
        ))
    })?;
    if list_urls.len() > 1 {
        // Multiple dated lists would be ambiguous — refuse rather
        // than guess which judge update applies.
        return Err(AppError::usage(format!(
            "{rules_url} links {} dated language lists; refusing to guess",
            list_urls.len()
        )));
    }
    discover_via_language_list(
        fetch,
        &language_list_url,
        SyncSources {
            contest: contest_id,
            rules_url: Some(rules_url),
            language_list_url: None,
            install_toml_url: String::new(),
            lock_url: String::new(),
        },
    )
}

/// Recovery path: the caller supplies the install-script TOML URL
/// directly (e.g. from the official language list page by hand).
/// Rules/list provenance is recorded as absent.
///
/// # Errors
///
/// Same fail-closed contract as [`discover`].
pub fn discover_from_toml_url(fetch: &dyn Fetch, toml_url: &str) -> Result<Discovery> {
    discover_toml(
        fetch,
        toml_url,
        SyncSources {
            contest: None,
            rules_url: None,
            language_list_url: None,
            install_toml_url: toml_url.to_owned(),
            lock_url: String::new(),
        },
        None,
    )
}

/// Fetches the language-list page at `url`, extracts the Rust
/// section's install TOML, then runs [`discover_toml`].
fn discover_via_language_list(
    fetch: &dyn Fetch,
    url: &str,
    mut sources: SyncSources,
) -> Result<Discovery> {
    let html = fetch_text(fetch, url)?;
    let (toml_url, display) = parse::parse_language_list_rust(&html).ok_or_else(|| {
        AppError::usage(format!(
            "{url} has no Rust install-script link; the official layout may have changed"
        ))
    })?;
    sources.language_list_url = Some(url.to_owned());
    discover_toml(fetch, &toml_url, sources, Some(display))
}

/// Fetches the install TOML at `toml_url`, verifies it, then fetches
/// and attaches the official lock. `list_display` is the language
/// list's Rust section title when discovery came through the list —
/// cross-checked against the TOML's own version claim.
fn discover_toml(
    fetch: &dyn Fetch,
    toml_url: &str,
    mut sources: SyncSources,
    list_display: Option<String>,
) -> Result<Discovery> {
    toml_url.clone_into(&mut sources.install_toml_url);

    let toml_text = fetch_text(fetch, toml_url)?;
    let parsed: ParsedOfficial = parse::parse_official_toml(&toml_text)?;
    // Cross-check the language-list section display against the
    // TOML's own `display`/`rust_version` — two official surfaces
    // disagreeing is a contradiction, not a match.
    if let Some(display) = list_display {
        let list_version = display
            .rsplit("rustc ")
            .next()
            .map(|v| {
                let end = v
                    .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                    .unwrap_or(v.len());
                &v[..end]
            })
            .filter(|v| !v.is_empty());
        if let Some(v) = list_version {
            if v != parsed.env.rustc_version {
                return Err(AppError::usage(format!(
                    "official sources contradict: language list shows rustc {v} but the install TOML pins {}",
                    parsed.env.rustc_version
                )));
            }
        }
    }

    let lock_bytes = fetch.get(&parsed.lock_url)?;
    let lock_text = String::from_utf8(lock_bytes).map_err(|_| {
        AppError::env(format!(
            "official Cargo.lock at {} is not UTF-8",
            parsed.lock_url
        ))
    })?;
    sources.lock_url.clone_from(&parsed.lock_url);
    let env = lock::attach_lock(parsed, &lock_text)?;
    Ok(Discovery { env, sources })
}

/// Picks the reference contest for workspace-level discovery: the
/// most recently started entry in the public contests listing.
fn reference_contest(fetch: &dyn Fetch) -> Result<String> {
    let html = fetch_text(fetch, CONTESTS_URL)?;
    let contests = crate::cache::parse::parse_contests_page(&html);
    contests
        .iter()
        .max_by_key(|c| c.start_ms)
        .map(|c| c.id.clone())
        .ok_or_else(|| {
            AppError::env(
                "contests listing parsed to zero entries; cannot pick a reference contest"
                    .to_owned(),
            )
        })
}

fn fetch_text(fetch: &dyn Fetch, url: &str) -> Result<String> {
    let bytes = fetch.get(url)?;
    String::from_utf8(bytes).map_err(|_| AppError::env(format!("{url} is not UTF-8")))
}
