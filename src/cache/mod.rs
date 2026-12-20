//! `.ac/cache/`: local-first TTL cache for external contest data.
//!
//! Two artifacts, both gitignored and written atomically:
//!
//! - `contests.json` — parsed `https://atcoder.jp/contests/` table
//!   (TTL 10 min, 5 s fetch timeout, stale-while-revalidate).
//! - `diffs.json` — compressed `task_id -> difficulty` map extracted
//!   from kenkoooo's `problem-models.json` (TTL 7 days).
//! - `history_<handle>.json` — parsed `users/<handle>/history/json`
//!   rated-contest list (TTL 6 h).
//! - `submissions_<handle>.json` — newest 50 entries from kenkoooo's
//!   `user/submissions` API, last 30 days (TTL 2 min).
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

pub(crate) mod parse;

/// `atcoder.jp/contests/` listing page.
const CONTESTS_URL: &str = "https://atcoder.jp/contests/";
/// kenkoooo problem-models dump (~1.2 MB; we keep ~80 KB of it).
const DIFFS_URL: &str = "https://kenkoooo.com/atcoder/resources/problem-models.json";
/// `atcoder.jp/users/<handle>/history/json` (public, unauthenticated).
const HISTORY_URL: &str = "https://atcoder.jp/users/";
/// kenkoooo v3 user submissions (public, unauthenticated).
const SUBMISSIONS_URL: &str = "https://kenkoooo.com/atcoder/atcoder-api/v3/user/submissions";
/// Hard cap for every cache fetch (spec: 5 s).
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// `contests.json` freshness window.
pub const CONTESTS_TTL_MS: u64 = 10 * 60 * 1000;
/// `diffs.json` freshness window.
pub const DIFFS_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// `history_<handle>.json` freshness window (spec: 6 h).
pub const HISTORY_TTL_MS: u64 = 6 * 60 * 60 * 1000;
/// `submissions_<handle>.json` freshness window (spec: 2 min).
pub const SUBMISSIONS_TTL_MS: u64 = 2 * 60 * 1000;
/// Submissions lookback window fed to the API (`from_second`).
const SUBMISSIONS_LOOKBACK_SECS: u64 = 30 * 24 * 60 * 60;
/// Newest submissions kept in the cache (spec: 50).
const SUBMISSIONS_CAP: usize = 50;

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

/// `.ac/cache/submissions_<handle>.json` entry — one judged run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    /// Submission id (used for the `AtCoder` URL).
    pub id: i64,
    /// Contest slug (`abc351`).
    pub contest: String,
    /// Task screen name (`abc351_a`).
    pub problem: String,
    /// Submission instant, unix seconds.
    pub epoch_second: i64,
    /// Verdict (`AC` / `WA` / `TLE` / ...).
    pub result: String,
    /// Language label from the API.
    pub language: String,
    /// Execution time in milliseconds, when reported.
    pub exec_ms: Option<i64>,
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

/// `history_<handle>.json` path. Handles are restricted to
/// `[A-Za-z0-9_-]` upstream; anything else is replaced defensively.
#[must_use]
pub fn history_file(project: &Project, handle: &str) -> PathBuf {
    cache_dir(project).join(format!("history_{}.json", safe_handle(handle)))
}

/// `submissions_<handle>.json` path (same sanitization as history).
#[must_use]
pub fn submissions_file(project: &Project, handle: &str) -> PathBuf {
    cache_dir(project).join(format!("submissions_{}.json", safe_handle(handle)))
}

/// Filename-safe handle (`[A-Za-z0-9_-]` kept, rest → `_`).
fn safe_handle(handle: &str) -> String {
    handle
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Loads `contests.json`; `None` on missing/malformed content.
#[must_use]
pub fn load_contests(project: &Project) -> Option<ContestsCache> {
    let text = fs::read_to_string(contests_file(project)).ok()?;
    crate::json::from_str(&text).ok()
}

/// Loads `diffs.json` as `task_id -> difficulty`; empty on any error.
#[must_use]
pub fn load_diffs(project: &Project) -> BTreeMap<String, i32> {
    let Ok(text) = fs::read_to_string(diffs_file(project)) else {
        return BTreeMap::new();
    };
    crate::json::from_str(&text).unwrap_or_default()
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

/// Loads `history_<handle>.json` (raw `history/json` payload) as
/// rated contests; `None` on missing/malformed/empty content.
#[must_use]
pub fn load_history(project: &Project, handle: &str) -> Option<Vec<crate::rating::RatedContest>> {
    let text = fs::read_to_string(history_file(project, handle)).ok()?;
    let history = crate::rating::parse_history(&text);
    (!history.is_empty()).then_some(history)
}

/// Loads `submissions_<handle>.json`; empty on any error.
#[must_use]
pub fn load_submissions(project: &Project, handle: &str) -> Vec<Submission> {
    let Ok(text) = fs::read_to_string(submissions_file(project, handle)) else {
        return Vec::new();
    };
    crate::json::from_str(&text).unwrap_or_default()
}

/// `true` when `history_<handle>.json` is missing or older than
/// [`HISTORY_TTL_MS`].
#[must_use]
pub fn history_stale(project: &Project, handle: &str) -> bool {
    file_stale(&history_file(project, handle), HISTORY_TTL_MS)
}

/// `true` when `submissions_<handle>.json` is missing or older than
/// [`SUBMISSIONS_TTL_MS`].
#[must_use]
pub fn submissions_stale(project: &Project, handle: &str) -> bool {
    file_stale(&submissions_file(project, handle), SUBMISSIONS_TTL_MS)
}

/// Fetches `users/<handle>/history/json`, parses it, and writes
/// `history_<handle>.json`. An empty rated list is a failure so a
/// bad response never clobbers a good cache.
///
/// # Errors
///
/// Transport failures or an empty/unparseable history.
pub fn refresh_history(project: &Project, handle: &str) -> Result<()> {
    let url = format!("{HISTORY_URL}{handle}/history/json");
    let json = fetch_text(&url)?;
    if crate::rating::parse_history(&json).is_empty() {
        return Err(AppError::env(format!(
            "history for `{handle}` parsed to zero rated contests"
        )));
    }
    // Store the raw payload: parsing happens on load, so schema
    // additions upstream never strand an old cache file.
    atomic_write(&history_file(project, handle), json.as_bytes(), false)
}

/// Fetches the last-30-day submissions for `handle`, keeps the
/// newest [`SUBMISSIONS_CAP`], and writes `submissions_<handle>.json`.
/// An empty result still writes (a quiet account is valid data).
///
/// # Errors
///
/// Transport or serialization failures.
pub fn refresh_submissions(project: &Project, handle: &str) -> Result<()> {
    let now_s = crate::activity::now_ms() / 1000;
    let from = now_s.saturating_sub(SUBMISSIONS_LOOKBACK_SECS);
    let url = format!("{SUBMISSIONS_URL}?user={handle}&from_second={from}");
    let json = fetch_text(&url)?;
    let mut submissions = parse::parse_submissions(&json);
    submissions.truncate(SUBMISSIONS_CAP);
    let bytes = serde_json::to_vec(&submissions)
        .map_err(|e| AppError::env(format!("cannot serialize submissions cache: {e}")))?;
    atomic_write(&submissions_file(project, handle), &bytes, false)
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

    fn temp_project() -> (tempfile::TempDir, Project) {
        let dir = tempfile::tempdir().expect("tempdir");
        let ac_dir = dir.path().join(".ac");
        fs::create_dir_all(ac_dir.join("cache")).expect("mkdir cache");
        let project = Project {
            root: dir.path().to_path_buf(),
            ac_dir,
        };
        (dir, project)
    }

    #[test]
    fn history_cache_roundtrip_and_ttl() {
        let (_dir, project) = temp_project();
        assert!(history_stale(&project, "me"));
        // Raw history/json payload is stored verbatim and parsed on
        // load; malformed content degrades to `None`.
        let raw = r#"[{"ContestScreenName":"abc001.contest.atcoder.jp","ContestName":"ABC 001","EndTime":"2024-01-07T21:00:00+09:00","Place":10,"OldRating":0,"NewRating":800,"Performance":2000,"IsRated":true}]"#;
        fs::write(history_file(&project, "me"), raw).expect("write");
        assert!(!history_stale(&project, "me"));
        let history = load_history(&project, "me").expect("history");
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].contest, "abc001");
        assert_eq!(history[0].new_rating, 800);
        fs::write(history_file(&project, "me"), "not json").expect("write");
        assert!(load_history(&project, "me").is_none());
    }

    #[test]
    fn submissions_cache_roundtrip_and_ttl() {
        let (_dir, project) = temp_project();
        assert!(submissions_stale(&project, "me"));
        let subs = vec![Submission {
            id: 1,
            contest: "abc001".to_owned(),
            problem: "abc001_a".to_owned(),
            epoch_second: 1_700_000_000,
            result: "AC".to_owned(),
            language: "Rust".to_owned(),
            exec_ms: Some(12),
        }];
        let bytes = serde_json::to_vec(&subs).expect("serialize");
        fs::write(submissions_file(&project, "me"), bytes).expect("write");
        assert!(!submissions_stale(&project, "me"));
        assert_eq!(load_submissions(&project, "me"), subs);
        fs::write(submissions_file(&project, "me"), "{").expect("write");
        assert_eq!(load_submissions(&project, "me").len(), 0);
        // Handles are sanitized into the filename.
        assert_ne!(history_file(&project, "a/b"), history_file(&project, "ab"));
    }
}
