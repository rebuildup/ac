//! File source-of-truth helpers (C-11, product-requirements.md §5).
//!
//! Editable sources, local outputs, and recording artifacts are regular
//! files; the database stores only their paths, sizes, and SHA-256
//! fingerprints. This module provides the fingerprint primitive;
//! [`crate::repos::FileRefRepo`] persists the metadata side.

use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};

/// Read buffer size for fingerprinting; bounds memory regardless of file
/// size.
const HASH_BUFFER_SIZE: usize = 8 * 1024;

/// Content fingerprint of a file: lowercase hex SHA-256 plus byte length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileFingerprint {
    /// Lowercase hex-encoded SHA-256 digest of the file contents.
    pub sha256: String,
    /// File size in bytes.
    pub byte_length: u64,
}

/// Computes the [`FileFingerprint`] of an in-memory byte string.
///
/// Submission preparation uses this so the hash pinned in the intent
/// record is computed over the exact bytes that will be sent, not over a
/// later re-read of the source file.
#[must_use]
pub fn fingerprint_bytes(bytes: &[u8]) -> FileFingerprint {
    FileFingerprint {
        sha256: hex_digest(&Sha256::digest(bytes)),
        byte_length: bytes.len() as u64,
    }
}

/// Computes the [`FileFingerprint`] of the file at `path`.
///
/// The file is streamed in fixed-size chunks so arbitrarily large
/// artifacts (recordings, evaluation outputs) can be fingerprinted without
/// loading them into memory.
///
/// # Errors
///
/// Returns the underlying [`io::Error`] when the file cannot be opened or
/// read.
pub fn fingerprint_file(path: &Path) -> io::Result<FileFingerprint> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; HASH_BUFFER_SIZE];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    Ok(FileFingerprint {
        sha256: hex_digest(&hasher.finalize()),
        byte_length: total,
    })
}

/// Recomputes the fingerprint and compares it against `expected`.
///
/// Used to verify file-SoT integrity: the file on disk must still match
/// the hash the database recorded, or the metadata reference is stale.
///
/// # Errors
///
/// Returns the underlying [`io::Error`] when the file cannot be read.
pub fn verify_file(path: &Path, expected: &FileFingerprint) -> io::Result<bool> {
    Ok(fingerprint_file(path)? == *expected)
}

fn hex_digest(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_matches_known_sha256() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hello.txt");
        std::fs::write(&path, b"hello").expect("write");
        let fp = fingerprint_file(&path).expect("fingerprint");
        // SHA-256 of "hello".
        assert_eq!(
            fp.sha256,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(fp.byte_length, 5);
    }

    #[test]
    fn fingerprint_changes_with_content() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("data.bin");
        std::fs::write(&path, vec![0u8; 200_000]).expect("write");
        let before = fingerprint_file(&path).expect("fingerprint");
        std::fs::write(&path, vec![1u8; 200_000]).expect("rewrite");
        let after = fingerprint_file(&path).expect("fingerprint");
        assert_ne!(before.sha256, after.sha256);
        assert_eq!(before.byte_length, after.byte_length);
    }

    #[test]
    fn verify_file_detects_drift() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("src.rs");
        std::fs::write(&path, b"fn main() {}").expect("write");
        let fp = fingerprint_file(&path).expect("fingerprint");
        assert!(verify_file(&path, &fp).expect("verify"));
        std::fs::write(&path, b"fn main() { /* changed */ }").expect("rewrite");
        assert!(!verify_file(&path, &fp).expect("verify"));
    }
}
