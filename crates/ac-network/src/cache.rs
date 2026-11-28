//! Shared fetch cache backed by `cache_entries` (C-01, C-03, C-11).
//!
//! [`SharedCache`] stores response bodies as files under a caller-chosen
//! directory and records provenance — source URL, fetch time, content
//! hash, TTL — in the `cache_entries` table via
//! [`ac_services::repos::CacheRepo`]. Payloads are re-fetchable, so the
//! database stays small (file-SoT discipline, ADR-0005).
//!
//! Offline reads return the cached payload with `fresh = false` once the
//! TTL has lapsed; expired entries are kept (not deleted) so offline
//! access still works — retention sweeping is [`CacheRepo::delete_expired`]'s
//! job, invoked by higher layers.

use std::path::PathBuf;

use ac_services::repos::CacheEntry;
use ac_services::store::Store;
use sha2::{Digest, Sha256};

use crate::error::Error;
use crate::policy::DataKind;

/// A cache lookup result: payload plus provenance and freshness.
#[derive(Clone, Debug)]
pub struct CachedResponse {
    /// Response body bytes.
    pub body: Vec<u8>,
    /// Source URL recorded at fetch time.
    pub url: String,
    /// Fetch time, unix milliseconds.
    pub fetched_at: i64,
    /// SHA-256 of `body`, hex.
    pub content_hash: String,
    /// `true` while the entry is within its TTL.
    pub fresh: bool,
}

/// Cache backend used by [`crate::session::Client::fetch`].
///
/// Abstracted so tests can substitute an in-memory implementation and so
/// the client does not depend on `Store` lifetimes.
pub trait ResponseCache {
    /// Looks up `key`; `fresh` distinguishes live entries from stale ones.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] or [`Error::Io`] on backend failure.
    fn lookup(&self, key: &str) -> Result<Option<CachedResponse>, Error>;

    /// Stores `body` under `key` with the TTL of `kind`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] or [`Error::Io`] on backend failure.
    fn store(&self, key: &str, url: &str, kind: DataKind, body: &[u8]) -> Result<(), Error>;
}

/// [`ResponseCache`] over the shared [`Store`] plus a payload directory.
///
/// `dir` should live under the data directory (e.g.
/// `<data-dir>/files/cache`); it is created on first write.
pub struct SharedCache<'a> {
    store: &'a Store,
    dir: PathBuf,
}

impl<'a> SharedCache<'a> {
    /// Creates a cache writing payloads into `dir`.
    #[must_use]
    pub fn new(store: &'a Store, dir: impl Into<PathBuf>) -> Self {
        Self {
            store,
            dir: dir.into(),
        }
    }

    /// Payload path for `key`: content-addressed by the key hash so keys
    /// of any shape map to a safe filename.
    fn payload_path(&self, key: &str) -> PathBuf {
        let name = hex_lower(Sha256::digest(key.as_bytes()));
        self.dir.join(format!("{name}.body"))
    }
}

impl ResponseCache for SharedCache<'_> {
    fn lookup(&self, key: &str) -> Result<Option<CachedResponse>, Error> {
        let Some(entry) = self.store.cache().get(key)? else {
            return Ok(None);
        };
        let Some(path) = entry.file_path.as_deref() else {
            return Ok(None);
        };
        let body = match std::fs::read(path) {
            Ok(body) => body,
            // A missing payload file is a cache miss, not an error: the
            // entry is re-fetchable.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let fresh = entry
            .expires_at
            .is_none_or(|expires_at| expires_at > now_unix_millis());
        let content_hash = entry.content_hash.unwrap_or_else(|| hex_sha256(&body));
        Ok(Some(CachedResponse {
            body,
            url: entry.url,
            fetched_at: entry.fetched_at,
            content_hash,
            fresh,
        }))
    }

    fn store(&self, key: &str, url: &str, kind: DataKind, body: &[u8]) -> Result<(), Error> {
        std::fs::create_dir_all(&self.dir)?;
        let path = self.payload_path(key);
        std::fs::write(&path, body)?;
        let fetched_at = now_unix_millis();
        let ttl_ms = kind
            .ttl()
            .and_then(|ttl| i64::try_from(ttl.as_millis()).ok());
        let expires_at = ttl_ms.map(|ttl| fetched_at.saturating_add(ttl));
        self.store.cache().upsert(&CacheEntry {
            key: key.to_owned(),
            url: url.to_owned(),
            fetched_at,
            content_hash: Some(hex_sha256(body)),
            ttl_ms,
            expires_at,
            file_path: Some(path.to_string_lossy().into_owned()),
            created_at: 0,
            updated_at: 0,
        })?;
        Ok(())
    }
}

/// Unix time in milliseconds; mirrors `ac_services::data::now_unix_millis`
/// which is crate-private there.
#[must_use]
pub fn now_unix_millis() -> i64 {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    i64::try_from(millis).unwrap_or(i64::MAX)
}

fn hex_sha256(body: &[u8]) -> String {
    hex_lower(Sha256::digest(body))
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write;
    bytes.as_ref().iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::DataKind;

    fn test_store() -> (Store, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut store = Store::open(&dir.path().join("state.db")).expect("open");
        store.migrate().expect("migrate");
        (store, dir)
    }

    #[test]
    fn store_then_lookup_roundtrips_with_provenance() {
        let (store, dir) = test_store();
        let cache_dir = dir.path().join("cache");
        let cache = SharedCache::new(&store, &cache_dir);
        let body = b"<html>cached</html>";
        cache
            .store(
                "problem-statement:https://x",
                "https://x",
                DataKind::ProblemStatement,
                body,
            )
            .expect("store");
        let hit = cache
            .lookup("problem-statement:https://x")
            .expect("lookup")
            .expect("present");
        assert_eq!(hit.body, body);
        assert_eq!(hit.url, "https://x");
        assert!(hit.fresh);
        assert_eq!(hit.content_hash.len(), 64);
    }

    #[test]
    fn expired_entry_is_returned_stale() {
        let (store, dir) = test_store();
        let cache_dir = dir.path().join("cache");
        let cache = SharedCache::new(&store, &cache_dir);
        // Force an already-expired entry by writing with a past
        // expires_at through the repo directly.
        std::fs::create_dir_all(&cache_dir).expect("mkdir");
        let path = cache_dir.join("old.body");
        std::fs::write(&path, b"stale").expect("write");
        store
            .cache()
            .upsert(&CacheEntry {
                key: "k".to_owned(),
                url: "https://x".to_owned(),
                fetched_at: 1,
                content_hash: None,
                ttl_ms: Some(1),
                expires_at: Some(2),
                file_path: Some(path.to_string_lossy().into_owned()),
                created_at: 0,
                updated_at: 0,
            })
            .expect("upsert");
        let hit = cache.lookup("k").expect("lookup").expect("present");
        assert!(!hit.fresh);
        assert_eq!(hit.body, b"stale");
    }

    #[test]
    fn missing_payload_file_is_a_miss() {
        let (store, dir) = test_store();
        let cache = SharedCache::new(&store, dir.path().join("cache"));
        store
            .cache()
            .upsert(&CacheEntry {
                key: "k".to_owned(),
                url: "https://x".to_owned(),
                fetched_at: 1,
                content_hash: None,
                ttl_ms: None,
                expires_at: None,
                file_path: Some("/nonexistent/body".to_owned()),
                created_at: 0,
                updated_at: 0,
            })
            .expect("upsert");
        assert!(cache.lookup("k").expect("lookup").is_none());
    }
}
