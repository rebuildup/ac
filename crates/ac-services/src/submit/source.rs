//! Fixed submission payload and target description.
//!
//! [`PreparedSubmission`] is the byte-fixation seam required by ADR-0005:
//! once prepared, preview/copy/send all refer to the same in-memory byte
//! string and SHA-256 fingerprint. Later library-join or provenance
//! transforms can produce a `PreparedSubmission` without changing the
//! persistence contract.

use std::path::{Path, PathBuf};

use crate::files::{self, FileFingerprint};

/// What the caller wants to submit and where the source bytes live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmissionTarget {
    /// Session id when the submission belongs to a tracked session.
    pub session_id: Option<String>,
    /// Contest slug used in official URLs (`abc351`, `agc001`, …).
    pub contest: String,
    /// Task screen name (`abc351_a`).
    pub problem: String,
    /// `AtCoder` account label for attribution, when known.
    pub account: Option<String>,
    /// Division within the contest, when applicable.
    pub division: Option<String>,
    /// Language name/pattern requested by the caller; resolved against the
    /// live submit form at submit time.
    pub language: String,
    /// Path of the source file whose exact bytes are submitted.
    pub source: PathBuf,
    /// Optional solution/library snapshot reference for provenance.
    pub solution_ref: Option<String>,
}

impl SubmissionTarget {
    /// Checks the minimum fields required before any network access.
    ///
    /// # Errors
    ///
    /// Returns a human-readable reason when a required field is empty.
    pub fn validate(&self) -> Result<(), String> {
        if self.contest.trim().is_empty() {
            return Err("contest is required".to_owned());
        }
        if self.problem.trim().is_empty() {
            return Err("problem is required".to_owned());
        }
        if self.language.trim().is_empty() {
            return Err("language is required".to_owned());
        }
        if self.source.as_os_str().is_empty() {
            return Err("source path is required".to_owned());
        }
        Ok(())
    }
}

/// Inspectable view of the fixed payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourcePreview {
    /// SHA-256 of the exact payload bytes.
    pub sha256: String,
    /// Payload length in bytes.
    pub byte_length: u64,
    /// UTF-8 text when the payload is valid UTF-8; `None` otherwise.
    pub text: Option<String>,
    /// Whether `text` losslessly represents the payload.
    pub valid_utf8: bool,
}

/// Exact bytes selected for submission, fixed before any send attempt.
#[derive(Clone, Debug)]
pub struct PreparedSubmission {
    source_path: PathBuf,
    bytes: Vec<u8>,
    fingerprint: FileFingerprint,
}

impl PreparedSubmission {
    /// Reads `path` once and fixes the payload bytes and fingerprint.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`std::io::Error`] when the file cannot be
    /// read.
    pub fn from_file(path: &Path) -> std::io::Result<Self> {
        let bytes = std::fs::read(path)?;
        Ok(Self::from_bytes(path.to_path_buf(), bytes))
    }

    /// Fixes an explicit byte string. Used by tests and by future transforms
    /// that produce bytes without an intermediate file.
    #[must_use]
    pub fn from_bytes(source_path: PathBuf, bytes: Vec<u8>) -> Self {
        let fingerprint = files::fingerprint_bytes(&bytes);
        Self {
            source_path,
            bytes,
            fingerprint,
        }
    }

    /// Path the payload was prepared from.
    #[must_use]
    pub fn source_path(&self) -> &Path {
        &self.source_path
    }

    /// SHA-256 of the fixed payload.
    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.fingerprint.sha256
    }

    /// Byte length of the fixed payload.
    #[must_use]
    pub fn byte_length(&self) -> u64 {
        self.fingerprint.byte_length
    }

    /// Exact payload bytes for the POST body and hash verification.
    pub(crate) fn payload(&self) -> &[u8] {
        &self.bytes
    }

    /// Re-reads `path` and reports whether it still matches the fixed
    /// fingerprint.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`std::io::Error`] when the file cannot be
    /// fingerprinted.
    pub fn source_still_matches(&self, path: &Path) -> std::io::Result<bool> {
        let current = files::fingerprint_file(path)?;
        Ok(current.sha256 == self.fingerprint.sha256
            && current.byte_length == self.fingerprint.byte_length)
    }

    /// Returns an inspectable preview without exposing mutable payload
    /// access.
    #[must_use]
    pub fn preview(&self) -> SourcePreview {
        let text = std::str::from_utf8(&self.bytes).ok().map(str::to_owned);
        SourcePreview {
            sha256: self.fingerprint.sha256.clone(),
            byte_length: self.fingerprint.byte_length,
            valid_utf8: text.is_some(),
            text,
        }
    }

    /// Returns the exact payload as text for clipboard copy.
    ///
    /// # Errors
    ///
    /// Returns [`std::str::Utf8Error`] when the payload is not valid UTF-8;
    /// callers must not transcode or normalize before copying.
    pub fn copy_text(&self) -> Result<String, std::str::Utf8Error> {
        std::str::from_utf8(&self.bytes).map(str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_submission_hash_is_stable_for_same_bytes() {
        let prepared =
            PreparedSubmission::from_bytes(PathBuf::from("main.rs"), b"fn main() {}\n".to_vec());
        assert_eq!(prepared.byte_length(), 13);
        assert_eq!(prepared.sha256().len(), 64);
        assert!(prepared.preview().valid_utf8);
        assert_eq!(prepared.copy_text().expect("utf8"), "fn main() {}\n");
    }

    #[test]
    fn preview_marks_non_utf8_payload() {
        let prepared = PreparedSubmission::from_bytes(PathBuf::from("bin"), vec![0xff, 0xfe]);
        let preview = prepared.preview();
        assert!(!preview.valid_utf8);
        assert!(preview.text.is_none());
        assert!(prepared.copy_text().is_err());
    }
}
