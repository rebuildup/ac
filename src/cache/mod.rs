//! `.ac/cache/`: local-first TTL cache for external contest data.
//!
//! Two artifacts, both gitignored and written atomically:
//!
//! - `contests.json` — parsed `https://atcoder.jp/contests/` table
//!   (TTL 10 min, 5 s fetch timeout, stale-while-revalidate).
//! - `diffs.json` — compressed `task_id -> difficulty` map extracted
//!   from kenkoooo's `problem-models.json` (TTL 7 days).
//!
//! Every loader degrades to `None`/empty on missing or malformed
//! files; every fetcher is a plain synchronous `ureq` call with a
//! hard timeout — failures never block `test`/`submit`.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};
use crate::http::USER_AGENT;
use crate::state::{Project, atomic_write};

mod parse;

/// `atcoder.jp/contests/` listing page.
const CONTESTS_URL: &str = "https://atcoder.jp/contests/";
/// kenkoooo problem-models dump (~1.2 MB; we keep ~80 KB of it).
const DIFFS_URL: &str = "https://kenkoooo.com/atcoder/resources/problem-models.json";
/// Hard cap for every cache fetch (spec: 5 s).
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// `contests.json` freshness window.
pub const CONTESTS_TTL_MS: u64 = 10 * 60 * 1000;
/// `diffs.json` freshness window.
pub const DIFFS_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// One contest row parsed from the contests listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContestInfo {
    /// Contest slug (`abc489`).
    pub id: String,
    /// Display title.
    pub title: String,
    /// Start instant, unix ms (parsed from the JST `fixtime` cell).
    pub start_ms: u64,
    /// End instant, unix ms (`start + duration`).
    pub end_ms: u64,
}

/// Lifecycle phase relative to `now`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContestStatus {
    /// `start <= now < end`.
    Live,
    /// `now < start`.
    Upcoming,
    /// `now >= end`.
    Ended,
}

impl ContestInfo {
    /// Phase of this contest at `now` (unix ms).
    #[must_use]
    pub fn status(&self, now: u64) -> ContestStatus {
        if now < self.start_ms {
            ContestStatus::Upcoming
        } else if now < self.end_ms {
            ContestStatus::Live
        } else {
            ContestStatus::Ended
        }
    }

    /// `true` while the contest is running.
    #[must_use]
    pub fn is_live(&self, now: u64) -> bool {
        self.status(now) == ContestStatus::Live
    }
}

/// `.ac/cache/contests.json` content.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContestsCache {
    /// Write time, unix ms (display/debug only; TTL uses mtime).
    pub fetched_at_ms: u64,
    /// Parsed contests, sorted by start time.
    pub contests: Vec<ContestInfo>,
}

/// `<root>/.ac/cache` directory path.
#[must_use]
pub fn cache_dir(project: &Project) -> PathBuf {
    project.ac_dir().join("cache")
}

/// `contests.json` path.
#[must_use]
pub fn contests_file(project: &Project) -> PathBuf {
    cache_dir(project).join("contests.json")
}

/// `diffs.json` path.
#[must_use]
pub fn diffs_file(project: &Project) -> PathBuf {
    cache_dir(project).join("diffs.json")
}

/// Loads `contests.json`; `None` on missing/malformed content.
#[must_use]
pub fn load_contests(project: &Project) -> Option<ContestsCache> {
    let text = fs::read_to_string(contests_file(project)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Loads `diffs.json` as `task_id -> difficulty`; empty on any error.
#[must_use]
pub fn load_diffs(project: &Project) -> BTreeMap<String, i32> {
    let Ok(text) = fs::read_to_string(diffs_file(project)) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

/// `true` when `contests.json` is missing or older than [`CONTESTS_TTL_MS`].
#[must_use]
pub fn contests_stale(project: &Project) -> bool {
    file_stale(&contests_file(project), CONTESTS_TTL_MS)
}

/// `true` when `diffs.json` is missing or older than [`DIFFS_TTL_MS`].
#[must_use]
pub fn diffs_stale(project: &Project) -> bool {
    file_stale(&diffs_file(project), DIFFS_TTL_MS)
}

/// Pure staleness decision on `(mtime_ms, now)` for tests.
#[must_use]
pub fn stale_at(mtime_ms: Option<u64>, now: u64, ttl_ms: u64) -> bool {
    match mtime_ms {
        None => true,
        Some(mtime) => now.saturating_sub(mtime) > ttl_ms,
    }
}

fn file_stale(path: &std::path::Path, ttl_ms: u64) -> bool {
    let mtime = fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    stale_at(mtime, crate::activity::now_ms(), ttl_ms)
}

/// Fetches `atcoder.jp/contests/`, parses it, and atomically writes
/// `contests.json`. An empty parse is treated as failure so a
/// challenge/error page never clobbers a good cache.
///
/// # Errors
///
/// Transport failures or an empty/unparseable listing.
pub fn refresh_contests(project: &Project) -> Result<()> {
    let html = fetch_text(CONTESTS_URL)?;
    let contests = parse::parse_contests_page(&html);
    if contests.is_empty() {
        return Err(AppError::env(
            "contests listing parsed to zero entries".to_owned(),
        ));
    }
    let cache = ContestsCache {
        fetched_at_ms: crate::activity::now_ms(),
        contests,
    };
    let bytes = serde_json::to_vec(&cache)
        .map_err(|e| AppError::env(format!("cannot serialize contests.json: {e}")))?;
    atomic_write(&contests_file(project), &bytes, false)
}

/// Fetches `problem-models.json`, compresses it to `task -> diff`,
/// and atomically writes `diffs.json`.
///
/// # Errors
///
/// Transport failures or an empty extraction.
pub fn refresh_diffs(project: &Project) -> Result<()> {
    let text = fetch_text(DIFFS_URL)?;
    let diffs = parse::compress_diffs(&text);
    if diffs.is_empty() {
        return Err(AppError::env(
            "problem-models extraction produced zero entries".to_owned(),
        ));
    }
    let bytes = serde_json::to_vec(&diffs)
        .map_err(|e| AppError::env(format!("cannot serialize diffs.json: {e}")))?;
    atomic_write(&diffs_file(project), &bytes, false)
}

/// Synchronous GET with the shared 5 s cap. No cookies are sent —
/// both endpoints are public and the session credential must never
/// leave `atcoder.jp`.
fn fetch_text(url: &str) -> Result<String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(FETCH_TIMEOUT)
        .user_agent(USER_AGENT)
        .build();
    let response = agent
        .get(url)
        .call()
        .map_err(|e| AppError::env(format!("cache fetch {url} failed: {e}")))?;
    if response.status() != 200 {
        return Err(AppError::env(format!(
            "cache fetch {url} returned http {}",
            response.status()
        )));
    }
    response
        .into_string()
        .map_err(|e| AppError::env(format!("cannot read cache fetch {url}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_at_ttl_boundaries() {
        let now = 1_000_000;
        assert!(stale_at(None, now, 100));
        assert!(!stale_at(Some(now - 50), now, 100));
        assert!(stale_at(Some(now - 101), now, 100));
        assert!(!stale_at(Some(now + 10), now, 100)); // clock skew: fresh
    }

    #[test]
    fn diffs_roundtrip_compact() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ac = dir.path().join(".ac");
        fs::create_dir_all(&ac).expect("mkdir");
        let project = Project {
            root: dir.path().to_path_buf(),
            ac_dir: ac,
        };
        assert!(diffs_stale(&project));
        let path = diffs_file(&project);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir cache");
        fs::write(&path, r#"{"abc001_a":312}"#).expect("write");
        let diffs = load_diffs(&project);
        assert_eq!(diffs.get("abc001_a"), Some(&312));
        assert!(!diffs_stale(&project));
    }
}
