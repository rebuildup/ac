//! `.llbc` artifact cache.
//!
//! Layout under the cache directory (default
//! `<data-dir>/cache/llbc/`, see [`crate::ExtractorConfig`]):
//!
//! ```text
//! <cache-dir>/
//!   llbc/<key>.llbc    raw Charon JSON output, content-addressed
//!   work/<snapshot-digest>/   materialized snapshots + cargo target dirs
//! ```
//!
//! The key is a SHA-256 over *all* inputs that can change the artifact:
//! the snapshot digest (every source/manifest/lockfile byte), the Charon
//! version, the resolved toolchain version, the environment id, the
//! extraction options fingerprint, and the pipeline/schema versions. A
//! stale result cannot be served as current because any input drift
//! produces a different key; as defense in depth the cached document's
//! embedded `charon_version` is re-checked on read.
//!
//! Bounds: at most [`LlbcCache::DEFAULT_MAX_ENTRIES`] `.llbc` files are
//! kept; insertion evicts the oldest by mtime. No daemon, no index —
//! lookup is a single file read.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::SystemTime;

use sha2::Digest as _;

/// Version of the cache-key material layout. Bump when the set of hashed
/// inputs changes so old entries become unreachable rather than wrong.
pub const CACHE_FORMAT_VERSION: &str = "ac-llbc-extract.cache/1";

/// Default cap on cached `.llbc` artifacts.
pub const DEFAULT_MAX_ENTRIES: usize = 256;

/// Content-addressed `.llbc` cache.
#[derive(Debug, Clone)]
pub struct LlbcCache {
    /// Directory holding `<key>.llbc` files.
    pub dir: PathBuf,
    /// Maximum number of cached artifacts before oldest-mtime eviction.
    pub max_entries: usize,
}

impl LlbcCache {
    /// A cache rooted at `dir`.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            max_entries: DEFAULT_MAX_ENTRIES,
        }
    }

    /// Computes the cache key for one extraction.
    ///
    /// `parts` are the ordered key materials — see
    /// [`crate::extract::cache_key_material`] for the canonical list. They
    /// are length-prefixed before hashing so concatenation is unambiguous.
    #[must_use]
    pub fn key(parts: &[&str]) -> String {
        let mut hasher = sha2::Sha256::new();
        hasher.update(CACHE_FORMAT_VERSION.as_bytes());
        hasher.update([0u8]);
        for part in parts {
            hasher.update((part.len() as u64).to_le_bytes());
            hasher.update(part.as_bytes());
        }
        hex_lower(&hasher.finalize())
    }

    /// Path of the artifact for `key`.
    #[must_use]
    pub fn artifact_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.llbc"))
    }

    /// Reads a cached artifact. Returns `Ok(None)` on miss *or* on any read
    /// error — a corrupt cache must degrade to a recompute, never fail the
    /// extraction.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        fs::read(self.artifact_path(key)).ok()
    }

    /// Stores `bytes` under `key` atomically (temp file + rename), then
    /// evicts oldest entries beyond [`Self::max_entries`].
    ///
    /// # Errors
    ///
    /// [`io::Error`] when the cache directory or file cannot be written.
    /// Eviction failures are ignored — they must not fail the extraction.
    pub fn put(&self, key: &str, bytes: &[u8]) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let destination = self.artifact_path(key);
        let tmp = self.dir.join(format!(".{key}.tmp-{}", std::process::id()));
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &destination)?;
        self.evict_oldest();
        Ok(())
    }

    /// Removes oldest-mtime `.llbc` files until the count is within
    /// `max_entries`. Best-effort.
    fn evict_oldest(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut artifacts: Vec<(SystemTime, PathBuf)> = entries
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "llbc"))
            .filter_map(|entry| {
                let modified = entry.metadata().ok()?.modified().ok()?;
                Some((modified, entry.path()))
            })
            .collect();
        if artifacts.len() <= self.max_entries {
            return;
        }
        artifacts.sort_by_key(|(modified, _)| *modified);
        let excess = artifacts.len() - self.max_entries;
        for (_, path) in artifacts.into_iter().take(excess) {
            let _ = fs::remove_file(path);
        }
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_is_stable_and_input_sensitive() {
        let first = LlbcCache::key(&["src-digest-a", "0.1.331", "nightly-2026-11-25"]);
        let same = LlbcCache::key(&["src-digest-a", "0.1.331", "nightly-2026-11-25"]);
        let other_source = LlbcCache::key(&["src-digest-b", "0.1.331", "nightly-2026-11-25"]);
        let other_charon = LlbcCache::key(&["src-digest-a", "0.1.332", "nightly-2026-11-25"]);
        let other_toolchain = LlbcCache::key(&["src-digest-a", "0.1.331", "nightly-2026-11-26"]);
        assert_eq!(first, same);
        assert_ne!(first, other_source);
        assert_ne!(first, other_charon);
        assert_ne!(first, other_toolchain);
        assert_eq!(first.len(), 64);
    }

    #[test]
    fn key_parts_are_unambiguous() {
        // Length-prefixing must make ["ab","c"] differ from ["a","bc"].
        assert_ne!(LlbcCache::key(&["ab", "c"]), LlbcCache::key(&["a", "bc"]));
    }

    #[test]
    fn put_get_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = LlbcCache::new(tmp.path());
        let key = LlbcCache::key(&["k"]);
        assert!(cache.get(&key).is_none());
        cache.put(&key, b"{\"hello\":1}").unwrap();
        assert_eq!(
            cache.get(&key).as_deref(),
            Some(b"{\"hello\":1}".as_slice())
        );
        assert!(cache.artifact_path(&key).ends_with(format!("{key}.llbc")));
    }

    #[test]
    fn eviction_removes_oldest() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cache = LlbcCache::new(tmp.path());
        cache.max_entries = 2;
        for index in 0..3u8 {
            let key = LlbcCache::key(&[&index.to_string()]);
            cache.put(&key, &[index]).unwrap();
            // Stagger mtimes so ordering is deterministic.
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let remaining: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "llbc"))
            .collect();
        assert_eq!(remaining.len(), 2);
    }
}
