//! Sync-orchestration tests: freshness TTL, stale fallback, bundled
//! floor, and failure preservation — all against a mock [`Fetch`],
//! no network.

use std::fs;
use std::sync::Mutex;

use super::*;
use crate::state::WorkspaceRoot;

const REAL_RULES: &str = include_str!("../../../tests/fixtures/rustenv/rules-links.html");
const REAL_LIST_URL: &str =
    "https://img.atcoder.jp/file/language-update/2025-10/language-list.html";
const REAL_TOML_URL: &str =
    "https://img.atcoder.jp/file/language-update/2025-10/088-1-82-0_rustc.toml";
const REAL_TOML: &str = include_str!("../../../tests/fixtures/rustenv/official-rustc.toml");
const REAL_LOCK_URL: &str = "https://raw.githubusercontent.com/rust-lang-ja/atcoder-proposal/7a724cdf84202ce3bef84527676e2c398bca7b6e/Cargo.lock";
const REAL_LOCK: &str = include_str!("../../../tests/fixtures/rustenv/official-Cargo.lock");
const REAL_LIST: &str =
    include_str!("../../../tests/fixtures/rustenv/language-list.html");
const CONTESTS_PAGE: &str = include_str!("../../../tests/fixtures/atcoder-contests.html");

const NOW: u64 = 1_800_000_000_000;

/// Scripted fetcher: routes by URL shape, plus an optional global
/// failure and a call log.
struct MockFetch {
    fail: Option<String>,
    calls: Mutex<Vec<String>>,
}

impl MockFetch {
    fn official() -> Self {
        Self {
            fail: None,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }
}

impl Fetch for MockFetch {
    fn get(&self, url: &str) -> Result<Vec<u8>> {
        self.calls.lock().expect("calls").push(url.to_owned());
        if let Some(err) = &self.fail {
            return Err(AppError::env(err.clone()));
        }
        // Route by shape so any reference contest's rules page works.
        let body = if url == "https://atcoder.jp/contests/" {
            CONTESTS_PAGE.as_bytes().to_vec()
        } else if url.ends_with("/rules") {
            REAL_RULES.as_bytes().to_vec()
        } else if url == REAL_LIST_URL {
            REAL_LIST.as_bytes().to_vec()
        } else if url == REAL_TOML_URL {
            REAL_TOML.as_bytes().to_vec()
        } else if url == REAL_LOCK_URL {
            REAL_LOCK.as_bytes().to_vec()
        } else {
            return Err(AppError::env(format!("mock: no page for {url}")));
        };
        Ok(body)
    }
}

fn temp_root() -> (tempfile::TempDir, WorkspaceRoot) {
    let dir = tempfile::tempdir().expect("tempdir");
    let atc_dir = dir.path().join(".atc");
    fs::create_dir_all(&atc_dir).expect("mkdir .atc");
    let root = dir.path().to_path_buf();
    (dir, WorkspaceRoot { root, atc_dir })
}

#[test]
fn sync_now_discovers_and_persists_verified_snapshot() {
    let (_dir, root) = temp_root();
    let fetch = MockFetch::official();
    let snapshot = sync_now_at(&root, &fetch, Some("abc489"), NOW).expect("sync");
    assert_eq!(snapshot.env.rustc_version, "1.89.0");
    assert_eq!(snapshot.env.deps.len(), 68);
    assert_eq!(snapshot.verified_at_ms, NOW);
    assert!(load_snapshot(&root).is_some());
    // Discovery chain: rules → list → toml → lock (contest given,
    // so no contests-listing fetch).
    let calls = fetch.calls();
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert!(calls[0].ends_with("/contests/abc489/rules"));
}

#[test]
fn fresh_cache_is_reused_without_fetching() {
    let (_dir, root) = temp_root();
    let fetch = MockFetch::official();
    sync_now_at(&root, &fetch, Some("abc489"), NOW).expect("sync");
    let calls_after_sync = fetch.calls().len();
    let effective = current_at(&root, &fetch, NOW + FRESH_TTL_MS).expect("current");
    assert!(matches!(effective.provenance, EnvProvenance::Fresh));
    assert_eq!(
        fetch.calls().len(),
        calls_after_sync,
        "fresh cache must not fetch"
    );
}

#[test]
fn expired_cache_refreshes_on_success() {
    let (_dir, root) = temp_root();
    let fetch = MockFetch::official();
    sync_now_at(&root, &fetch, Some("abc489"), NOW).expect("sync");
    let later = NOW + FRESH_TTL_MS + 1;
    let effective = current_at(&root, &fetch, later).expect("current");
    assert!(matches!(effective.provenance, EnvProvenance::Fresh));
    let snapshot = load_snapshot(&root).expect("snapshot");
    assert_eq!(snapshot.verified_at_ms, later);
}

#[test]
fn expired_cache_with_failed_refresh_falls_back_to_stale() {
    let (_dir, root) = temp_root();
    let mut fetch = MockFetch::official();
    sync_now_at(&root, &fetch, Some("abc489"), NOW).expect("sync");
    fetch.fail = Some("network down".to_owned());
    let later = NOW + FRESH_TTL_MS + 1;
    let effective = current_at(&root, &fetch, later).expect("current");
    match effective.provenance {
        EnvProvenance::Stale { age_ms, error } => {
            assert_eq!(age_ms, FRESH_TTL_MS + 1);
            assert!(error.unwrap_or_default().contains("network down"));
        }
        other => panic!("expected stale, got {other:?}"),
    }
    // Verified payload preserved; failed attempt recorded separately.
    let snapshot = load_snapshot(&root).expect("snapshot");
    assert_eq!(snapshot.env.rustc_version, "1.89.0");
    assert_eq!(snapshot.verified_at_ms, NOW);
    let attempt = snapshot.last_attempt.expect("attempt recorded");
    assert!(!attempt.ok);
    assert!(attempt.error.unwrap_or_default().contains("network down"));
}

#[test]
fn no_cache_with_failed_fetch_uses_bundled_floor() {
    let (_dir, root) = temp_root();
    let mut fetch = MockFetch::official();
    fetch.fail = Some("offline".to_owned());
    let effective = current_at(&root, &fetch, NOW).expect("current");
    match effective.provenance {
        EnvProvenance::Bundled { verified_at_ms } => {
            assert!(verified_at_ms > 0);
        }
        other => panic!("expected bundled, got {other:?}"),
    }
    assert!(effective.last_error.unwrap_or_default().contains("offline"));
    // Bundled floor is real verified data, not a stub.
    assert_eq!(effective.env.rustc_version, "1.89.0");
    assert_eq!(effective.env.deps.len(), 68);
}

#[test]
fn sync_failure_preserves_previous_verified_payload() {
    let (_dir, root) = temp_root();
    let mut fetch = MockFetch::official();
    sync_now_at(&root, &fetch, Some("abc489"), NOW).expect("sync");
    let before = load_snapshot(&root).expect("before").env;
    fetch.fail = Some("official layout changed".to_owned());
    let err = sync_now_at(&root, &fetch, Some("abc489"), NOW + 1000).expect_err("sync must fail");
    assert!(err.to_string().contains("official layout changed"));
    let after = load_snapshot(&root).expect("after");
    assert_eq!(after.env, before, "verified payload must be preserved");
    assert!(!after.last_attempt.expect("attempt").ok);
}

#[test]
fn sync_from_toml_url_skips_discovery_chain() {
    let (_dir, root) = temp_root();
    let fetch = MockFetch::official();
    let snapshot = sync_from_toml_url(&root, &fetch, REAL_TOML_URL).expect("explicit sync");
    assert_eq!(snapshot.sources.rules_url, None);
    assert_eq!(snapshot.sources.language_list_url, None);
    assert_eq!(snapshot.sources.install_toml_url, REAL_TOML_URL);
    // Only TOML + lock fetches — no rules/list/contests hops.
    assert_eq!(fetch.calls().len(), 2, "{:?}", fetch.calls());
}
