//! Candidate source snapshots (H-04, issue #31).
//!
//! An experiment must remain reproducible even when the workspace source
//! keeps changing — AHC work routinely evaluates *uncommitted* edits
//! (H-04). Two snapshot modes are supported:
//!
//! - [`SnapshotMode::Reference`]: the workspace file stays the source of
//!   truth; the experiment pins its SHA-256/byte-length fingerprint via
//!   `file_refs` (ADR-0005 — the database stores fingerprints and paths,
//!   never contents). Cheap, but reproducibility depends on the file
//!   not drifting; [`crate::experiment::manager::ExperimentManager::verify`]
//!   detects drift afterwards.
//! - [`SnapshotMode::Copy`]: the bytes are copied into the store's
//!   `files/snapshots/` directory under a content-addressed name
//!   (`<sha256><ext>`), so the experiment owns an immutable copy that
//!   survives workspace edits. Recommended for long-running AHC
//!   experiments.
//!
//! Either way the *effective* path recorded in the manifest is the path
//! evaluation should read, and both paths are fingerprint-registered in
//! `file_refs` so integrity checks work uniformly.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use ac_services::files::{self, FileFingerprint};
use ac_services::store::Store;

use crate::evaluation::Error;
use crate::ids::CandidateId;

/// How a candidate's source bytes are pinned for an experiment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotMode {
    /// Reference the workspace file by fingerprint (no copy).
    #[default]
    Reference,
    /// Copy the bytes into the store's snapshot directory.
    Copy,
}

/// Result of snapshotting one candidate source.
#[derive(Clone, Debug)]
pub struct SnapshotOutcome {
    /// Mode that was applied.
    pub mode: SnapshotMode,
    /// Path evaluation must read (snapshot copy or workspace file).
    pub path: PathBuf,
    /// Original workspace path the snapshot was taken from.
    pub workspace_path: PathBuf,
    /// Fingerprint of the snapshotted bytes.
    pub fingerprint: FileFingerprint,
    /// `file_refs` kind the effective path was registered under.
    pub file_ref_kind: &'static str,
}

/// Snapshots `source` for `candidate` under `mode` and registers the
/// effective path in `file_refs`.
///
/// # Errors
///
/// Returns [`Error::InvalidPlan`] (with the candidate id attached) when
/// the source cannot be read or copied or the store has no files
/// directory for `Copy` mode, [`Error::Store`] on persistence failure,
/// and [`Error::CorruptRecord`] on snapshot-content conflicts.
pub fn snapshot_source(
    store: &Store,
    candidate: &CandidateId,
    source: &Path,
    mode: SnapshotMode,
) -> Result<SnapshotOutcome, Error> {
    snapshot_source_inner(store, source, mode).map_err(|err| match err {
        // Attach the candidate id to failures for diagnosability.
        Error::Io(io) => Error::InvalidPlan(format!(
            "cannot snapshot source for candidate {candidate}: {io}"
        )),
        other => other,
    })
}

fn snapshot_source_inner(
    store: &Store,
    source: &Path,
    mode: SnapshotMode,
) -> Result<SnapshotOutcome, Error> {
    let fingerprint = files::fingerprint_file(source)?;
    let outcome = match mode {
        SnapshotMode::Reference => {
            store.file_refs().register(source, "candidate-source")?;
            SnapshotOutcome {
                mode,
                path: source.to_path_buf(),
                workspace_path: source.to_path_buf(),
                fingerprint,
                file_ref_kind: "candidate-source",
            }
        }
        SnapshotMode::Copy => {
            let dest = snapshot_path(store, &fingerprint, source)?;
            if dest.is_file() {
                // Content-addressed name: an existing file must match.
                let existing = files::fingerprint_file(&dest)?;
                if existing.sha256 != fingerprint.sha256 {
                    return Err(Error::CorruptRecord(format!(
                        "snapshot {} exists with different content",
                        dest.display()
                    )));
                }
            } else {
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(source, &dest)?;
            }
            store.file_refs().register(&dest, "candidate-snapshot")?;
            SnapshotOutcome {
                mode,
                path: dest,
                workspace_path: source.to_path_buf(),
                fingerprint,
                file_ref_kind: "candidate-snapshot",
            }
        }
    };
    Ok(outcome)
}

/// Content-addressed destination for a snapshot copy:
/// `<files>/snapshots/<sha256><source-extension>`.
fn snapshot_path(
    store: &Store,
    fingerprint: &FileFingerprint,
    source: &Path,
) -> Result<PathBuf, Error> {
    let root = snapshot_root(store).ok_or_else(|| {
        Error::InvalidPlan("store has no files directory; use SnapshotMode::Reference".to_owned())
    })?;
    let extension = source
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| format!(".{ext}"))
        .unwrap_or_default();
    Ok(root.join(format!("{}{}", fingerprint.sha256, extension)))
}

/// Directory holding snapshot copies: `<data>/files/snapshots`.
///
/// Prefers the resolved [`DataPaths`](ac_services::paths::DataPaths)
/// files dir; stores opened on an explicit database path fall back to
/// `<db-dir>/files`, matching the default layout convention.
#[must_use]
pub fn snapshot_root(store: &Store) -> Option<PathBuf> {
    if let Some(files) = store.files_dir() {
        return Some(files.join("snapshots"));
    }
    store
        .database_path()
        .and_then(Path::parent)
        .map(|dir| dir.join("files").join("snapshots"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_root_prefers_data_paths_then_db_dir() {
        let store = Store::open_in_memory().expect("store");
        assert_eq!(snapshot_root(&store), None);

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.db");
        let store = Store::open(&path).expect("open");
        assert_eq!(
            snapshot_root(&store),
            Some(dir.path().join("files").join("snapshots"))
        );
    }
}
