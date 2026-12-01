//! Source snapshot model: the unit of input a Charon extraction consumes.
//!
//! A [`SourceSnapshot`] is an immutable set of relative-path → contents
//! files. It covers both input shapes the runner supports:
//!
//! - **single-file crates** (`charon rustc`): one Rust file plus any
//!   `mod`-referenced siblings, no `Cargo.toml`;
//! - **Cargo projects** (`charon cargo`): a `Cargo.toml` (and `Cargo.lock`
//!   when present) with the crate sources underneath — workspace members
//!   are just more files in the same set.
//!
//! Every file's bytes feed the snapshot digest, so the cache key changes
//! whenever *any* input changes — source, manifest, or lockfile. Paths are
//! stored as `/`-separated relative strings so digests and materialized
//! layouts are platform-stable.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use sha2::Digest as _;

/// Crate type passed to `rustc --crate-type` for the single-file path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrateType {
    /// Binary crate (`fn main`).
    Bin,
    /// Library crate.
    Lib,
}

impl CrateType {
    /// The `rustc --crate-type` argument value.
    #[must_use]
    pub const fn rustc_arg(self) -> &'static str {
        match self {
            Self::Bin => "bin",
            Self::Lib => "lib",
        }
    }
}

/// How a snapshot is compiled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotKind {
    /// `charon rustc` on one entry file.
    SingleFile {
        /// Snapshot-relative path of the crate root.
        root: String,
        /// Crate type for the rustc invocation.
        crate_type: CrateType,
    },
    /// `charon cargo` on a project rooted at the snapshot root.
    CargoProject,
}

/// Errors produced while building or interpreting a [`SourceSnapshot`].
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    /// The snapshot contains no files.
    #[error("source snapshot is empty")]
    Empty,
    /// A file path is absolute, contains `..`, or is otherwise unsafe to
    /// materialize.
    #[error("unsafe snapshot path {0:?}")]
    UnsafePath(String),
    /// No `Cargo.toml` and no unambiguous single-file entry could be found.
    #[error("cannot determine crate entry; candidates: {candidates:?} (pass an explicit entry)")]
    AmbiguousEntry {
        /// `.rs` files that could serve as the crate root.
        candidates: Vec<String>,
    },
    /// Filesystem failure while materializing the snapshot.
    #[error("failed to write snapshot file {}: {source}", path.display())]
    Io {
        /// Destination path.
        path: PathBuf,
        /// Underlying I/O error.
        source: io::Error,
    },
}

/// An immutable set of source files keyed by `/`-separated relative path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceSnapshot {
    files: BTreeMap<String, Vec<u8>>,
}

impl SourceSnapshot {
    /// An empty snapshot; add files with [`Self::insert`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A snapshot containing exactly one Rust source file — the common
    /// `AtCoder` single-file case.
    ///
    /// # Errors
    ///
    /// [`SnapshotError::UnsafePath`] when `path` is not a safe relative
    /// path.
    pub fn single_file(
        path: impl Into<String>,
        contents: impl Into<Vec<u8>>,
    ) -> Result<Self, SnapshotError> {
        let mut snapshot = Self::new();
        snapshot.insert(path, contents)?;
        Ok(snapshot)
    }

    /// Builds a snapshot from an iterator of `(path, contents)` pairs.
    ///
    /// # Errors
    ///
    /// [`SnapshotError::Empty`] when `files` yields nothing;
    /// [`SnapshotError::UnsafePath`] on the first unsafe path.
    pub fn from_files<I, P, C>(files: I) -> Result<Self, SnapshotError>
    where
        I: IntoIterator<Item = (P, C)>,
        P: Into<String>,
        C: Into<Vec<u8>>,
    {
        let mut snapshot = Self::new();
        for (path, contents) in files {
            snapshot.insert(path, contents)?;
        }
        if snapshot.files.is_empty() {
            return Err(SnapshotError::Empty);
        }
        Ok(snapshot)
    }

    /// Inserts or replaces one file.
    ///
    /// # Errors
    ///
    /// [`SnapshotError::UnsafePath`] when `path` is not a safe relative
    /// `/`-separated path.
    pub fn insert(
        &mut self,
        path: impl Into<String>,
        contents: impl Into<Vec<u8>>,
    ) -> Result<(), SnapshotError> {
        let path = normalize_path(&path.into())?;
        self.files.insert(path, contents.into());
        Ok(())
    }

    /// Number of files in the snapshot.
    #[must_use]
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Whether the snapshot holds no files.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// All snapshot paths in sorted order.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    /// File contents by snapshot-relative path.
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&[u8]> {
        self.files.get(path).map(Vec::as_slice)
    }

    /// Whether the snapshot contains a root `Cargo.toml` (Cargo project).
    #[must_use]
    pub fn is_cargo_project(&self) -> bool {
        self.files.contains_key("Cargo.toml")
    }

    /// Determines the compilation kind, honoring an explicit `entry`
    /// override for the single-file path.
    ///
    /// Detection rules: a root `Cargo.toml` means [`SnapshotKind::CargoProject`];
    /// otherwise a single `.rs` file, or a root `main.rs`/`lib.rs`, is the
    /// entry. `lib.rs` entries default to [`CrateType::Lib`].
    ///
    /// # Errors
    ///
    /// [`SnapshotError::Empty`] for an empty snapshot;
    /// [`SnapshotError::AmbiguousEntry`] when no rule selects an entry.
    pub fn kind(&self, entry: Option<&str>) -> Result<SnapshotKind, SnapshotError> {
        if self.files.is_empty() {
            return Err(SnapshotError::Empty);
        }
        if self.is_cargo_project() {
            return Ok(SnapshotKind::CargoProject);
        }
        let root = match entry {
            Some(entry) => normalize_path(entry)?,
            None => detect_entry(&self.files)?,
        };
        if !self.files.contains_key(&root) {
            return Err(SnapshotError::UnsafePath(format!(
                "entry {root:?} is not a file in the snapshot"
            )));
        }
        let crate_type = if root.ends_with("lib.rs") {
            CrateType::Lib
        } else {
            CrateType::Bin
        };
        Ok(SnapshotKind::SingleFile { root, crate_type })
    }

    /// SHA-256 digest (hex) over every file's path, length, and contents.
    ///
    /// This is the source half of the extraction cache key: any change to
    /// any input byte — including `Cargo.toml`/`Cargo.lock` — changes it.
    #[must_use]
    pub fn digest(&self) -> String {
        let mut hasher = sha2::Sha256::new();
        for (path, contents) in &self.files {
            hasher.update(path.as_bytes());
            hasher.update([0u8]);
            hasher.update((contents.len() as u64).to_le_bytes());
            hasher.update(contents);
            hasher.update([0u8]);
        }
        hex_lower(&hasher.finalize())
    }

    /// Writes all files under `dir`, creating parent directories.
    ///
    /// Paths were validated at insertion, so no component can escape `dir`.
    ///
    /// # Errors
    ///
    /// [`SnapshotError::Io`] on the first filesystem failure.
    pub fn materialize(&self, dir: &Path) -> Result<(), SnapshotError> {
        for (path, contents) in &self.files {
            let destination = dir.join(path);
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent).map_err(|source| SnapshotError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
            std::fs::write(&destination, contents).map_err(|source| SnapshotError::Io {
                path: destination.clone(),
                source,
            })?;
        }
        Ok(())
    }
}

/// Validates and normalizes a snapshot-relative path: `/`-separated, no
/// absolute paths, no `..`/`.` components, no backslashes or NULs.
fn normalize_path(path: &str) -> Result<String, SnapshotError> {
    let unsafe_path = || SnapshotError::UnsafePath(path.to_owned());
    if path.is_empty()
        || path.contains('\\')
        || path.contains('\0')
        || path.starts_with('/')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(unsafe_path());
    }
    Ok(path.to_owned())
}

/// Picks the crate root for the single-file path when no override exists.
fn detect_entry(files: &BTreeMap<String, Vec<u8>>) -> Result<String, SnapshotError> {
    let rust_files: Vec<String> = files
        .keys()
        .filter(|path| {
            std::path::Path::new(path)
                .extension()
                .is_some_and(|ext| ext == "rs")
        })
        .cloned()
        .collect();
    if rust_files.len() == 1 {
        return Ok(rust_files[0].clone());
    }
    for candidate in ["main.rs", "lib.rs", "src/main.rs", "src/lib.rs"] {
        if files.contains_key(candidate) {
            return Ok(candidate.to_owned());
        }
    }
    Err(SnapshotError::AmbiguousEntry {
        candidates: rust_files,
    })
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

impl fmt::Display for SnapshotKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SingleFile { root, crate_type } => {
                write!(f, "rustc:{root}:{crate_type:?}")
            }
            Self::CargoProject => f.write_str("cargo"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_file_kind_detected() {
        let snapshot = SourceSnapshot::single_file("main.rs", b"fn main() {}".to_vec()).unwrap();
        assert_eq!(
            snapshot.kind(None).unwrap(),
            SnapshotKind::SingleFile {
                root: "main.rs".to_owned(),
                crate_type: CrateType::Bin,
            }
        );
    }

    #[test]
    fn lib_rs_defaults_to_lib_crate_type() {
        let snapshot =
            SourceSnapshot::single_file("src/lib.rs", b"pub fn f() {}".to_vec()).unwrap();
        match snapshot.kind(None).unwrap() {
            SnapshotKind::SingleFile { crate_type, .. } => {
                assert_eq!(crate_type, CrateType::Lib);
            }
            SnapshotKind::CargoProject => panic!("expected single-file kind"),
        }
    }

    #[test]
    fn cargo_toml_selects_cargo_project() {
        let snapshot = SourceSnapshot::from_files([
            ("Cargo.toml", "[package]\nname=\"x\"\n".as_bytes().to_vec()),
            ("src/main.rs", b"fn main() {}".to_vec()),
        ])
        .unwrap();
        assert!(snapshot.is_cargo_project());
        assert_eq!(snapshot.kind(None).unwrap(), SnapshotKind::CargoProject);
    }

    #[test]
    fn modules_without_manifest_resolve_via_main_rs() {
        let snapshot = SourceSnapshot::from_files([
            ("main.rs", b"mod util; fn main() {}".to_vec()),
            ("util.rs", b"pub fn u() {}".to_vec()),
        ])
        .unwrap();
        match snapshot.kind(None).unwrap() {
            SnapshotKind::SingleFile { root, .. } => assert_eq!(root, "main.rs"),
            SnapshotKind::CargoProject => panic!("expected single-file kind"),
        }
    }

    #[test]
    fn ambiguous_entries_require_override() {
        let snapshot = SourceSnapshot::from_files([
            ("a.rs", b"fn a() {}".to_vec()),
            ("b.rs", b"fn b() {}".to_vec()),
        ])
        .unwrap();
        assert!(matches!(
            snapshot.kind(None),
            Err(SnapshotError::AmbiguousEntry { .. })
        ));
        assert!(snapshot.kind(Some("b.rs")).is_ok());
    }

    #[test]
    fn unsafe_paths_rejected() {
        for bad in [
            "/abs/main.rs",
            "../escape.rs",
            "a/../../b.rs",
            "a//b.rs",
            "./main.rs",
            "back\\slash.rs",
            "",
        ] {
            assert!(
                SourceSnapshot::single_file(bad, b"x".to_vec()).is_err(),
                "path {bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn digest_changes_with_any_input() {
        let base = SourceSnapshot::single_file("main.rs", b"fn main() {}".to_vec()).unwrap();
        let same = SourceSnapshot::single_file("main.rs", b"fn main() {}".to_vec()).unwrap();
        let edited =
            SourceSnapshot::single_file("main.rs", b"fn main() { println!(\"x\"); }".to_vec())
                .unwrap();
        let manifest = SourceSnapshot::from_files([
            ("Cargo.toml", b"[package]\nname=\"x\"\n".to_vec()),
            ("src/main.rs", b"fn main() {}".to_vec()),
        ])
        .unwrap();
        assert_eq!(base.digest(), same.digest());
        assert_ne!(base.digest(), edited.digest());
        assert_ne!(base.digest(), manifest.digest());
        // Lockfile bytes are part of the digest like any other file.
        let with_lock = SourceSnapshot::from_files([
            ("Cargo.toml", b"[package]\nname=\"x\"\n".to_vec()),
            ("Cargo.lock", b"# lock\n".to_vec()),
            ("src/main.rs", b"fn main() {}".to_vec()),
        ])
        .unwrap();
        let without_lock = SourceSnapshot::from_files([
            ("Cargo.toml", b"[package]\nname=\"x\"\n".to_vec()),
            ("src/main.rs", b"fn main() {}".to_vec()),
        ])
        .unwrap();
        assert_ne!(with_lock.digest(), without_lock.digest());
    }

    #[test]
    fn materialize_writes_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let snapshot = SourceSnapshot::from_files([
            ("Cargo.toml", b"[package]".to_vec()),
            ("src/main.rs", b"fn main() {}".to_vec()),
        ])
        .unwrap();
        snapshot.materialize(tmp.path()).unwrap();
        assert_eq!(
            std::fs::read(tmp.path().join("src/main.rs")).unwrap(),
            b"fn main() {}"
        );
        assert!(tmp.path().join("Cargo.toml").is_file());
    }
}
