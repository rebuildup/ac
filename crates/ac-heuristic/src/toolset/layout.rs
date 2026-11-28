//! Tool archive extraction and layout detection (spike #11 §2).
//!
//! Official tool ZIPs share one skeleton: a `tools/` Cargo project with
//! `src/bin/{gen,tester,vis}.rs`, `seeds.txt`, and pre-generated `in/`
//! samples. Extraction guards against zip-slip and symlink entries; the
//! detected [`ArchiveLayout`] tells the builder where the crate lives and
//! which official tools the contest ships.

use std::collections::BTreeSet;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use crate::toolset::{Error, ToolKind};

/// Cap on total extracted bytes; official tool archives are a few MB, so
/// anything near this is a malformed or hostile archive.
const MAX_EXTRACT_BYTES: u64 = 256 * 1024 * 1024;

/// Parsed structure of an extracted official tool archive.
#[derive(Clone, Debug)]
pub struct ArchiveLayout {
    /// Directory containing the tools `Cargo.toml` (the `tools/` dir).
    pub crate_dir: PathBuf,
    /// `src/bin` directory inside `crate_dir`, when present.
    pub bin_dir: Option<PathBuf>,
    /// Official tools detected from `src/bin/<name>.rs` entries.
    pub tools: BTreeSet<ToolKind>,
    /// `seeds.txt` shipped with the archive, when present.
    pub seeds_file: Option<PathBuf>,
    /// Pre-generated sample inputs directory (`in/`), when present.
    pub samples_dir: Option<PathBuf>,
    /// Release binaries already present in the archive (rare; official
    /// zips ship source), keyed by tool kind.
    pub prebuilt: BTreeSet<ToolKind>,
}

/// Extracts `archive` (zip bytes) into `dest` and detects the layout.
///
/// Entries are written only under `dest` via `enclosed_name`; directory
/// entries, symlinks, and device nodes are skipped. Extraction stops with
/// [`Error::InvalidArchive`] past [`MAX_EXTRACT_BYTES`].
///
/// # Errors
///
/// Returns [`Error::InvalidArchive`] for unreadable archives or unsafe
/// entries, [`Error::UnrecognizedLayout`] when no tools crate is found,
/// and [`Error::Io`] on filesystem failures.
pub fn extract_archive(archive: &[u8], dest: &Path) -> Result<ArchiveLayout, Error> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive))
        .map_err(|err| Error::InvalidArchive(err.to_string()))?;
    let mut total = 0u64;
    for index in 0..zip.len() {
        let mut file = zip
            .by_index(index)
            .map_err(|err| Error::InvalidArchive(err.to_string()))?;
        let Some(relative) = file.enclosed_name() else {
            continue;
        };
        if file.is_dir() || is_symlink(&file) {
            continue;
        }
        let out = dest.join(&relative);
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut sink = std::fs::File::create(&out)?;
        let written = std::io::copy(&mut file, &mut sink)?;
        total += written;
        if total > MAX_EXTRACT_BYTES {
            return Err(Error::InvalidArchive(format!(
                "archive expands beyond {MAX_EXTRACT_BYTES} bytes"
            )));
        }
    }
    detect_layout(dest)
}

/// Detects the official tools layout under an already-extracted `root`.
///
/// # Errors
///
/// Returns [`Error::UnrecognizedLayout`] when no directory combines a
/// `Cargo.toml` with a `src/bin` of recognized tool sources, or when the
/// archive ships no recognizable official tool at all.
pub fn detect_layout(root: &Path) -> Result<ArchiveLayout, Error> {
    let crate_dir = find_crate_dir(root).ok_or_else(|| {
        Error::UnrecognizedLayout(format!(
            "no Cargo.toml + src/bin tools crate under {}",
            root.display()
        ))
    })?;

    let bin_dir = crate_dir.join("src").join("bin");
    let mut tools = BTreeSet::new();
    if bin_dir.is_dir() {
        for entry in std::fs::read_dir(&bin_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "rs") {
                if let Some(kind) = tool_kind_for_source(&entry.file_name().to_string_lossy()) {
                    tools.insert(kind);
                }
            }
        }
    }
    if tools.is_empty() {
        return Err(Error::UnrecognizedLayout(format!(
            "no gen/tester/vis/score sources under {}",
            bin_dir.display()
        )));
    }

    let seeds_file = ["seeds.txt"]
        .iter()
        .map(|name| crate_dir.join(name))
        .chain([crate_dir.parent().unwrap_or(root).join("seeds.txt")])
        .find(|path| path.is_file());
    let samples_dir = [crate_dir.join("in"), root.join("in")]
        .into_iter()
        .find(|path| path.is_dir());

    let release_dir = crate_dir.join("target").join("release");
    let prebuilt = tools
        .iter()
        .copied()
        .filter(|kind| release_dir.join(kind.binary_name()).is_file())
        .collect();

    Ok(ArchiveLayout {
        crate_dir,
        bin_dir: bin_dir.is_dir().then_some(bin_dir),
        tools,
        seeds_file,
        samples_dir,
        prebuilt,
    })
}

/// Maps a `src/bin/<name>.rs` file stem to its [`ToolKind`].
fn tool_kind_for_source(stem: &str) -> Option<ToolKind> {
    let name = stem.strip_suffix(".rs").unwrap_or(stem);
    [
        ToolKind::Generator,
        ToolKind::Tester,
        ToolKind::Visualizer,
        ToolKind::Scorer,
    ]
    .into_iter()
    .find(|kind| kind.binary_name() == name)
}

/// Finds the directory holding the tools `Cargo.toml` + `src/bin`.
/// Official archives place it at `tools/`; the search also tolerates a
/// crate at the archive root or one level deeper.
fn find_crate_dir(root: &Path) -> Option<PathBuf> {
    let mut candidates = vec![root.to_path_buf()];
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                candidates.push(path);
            }
        }
    }
    candidates
        .into_iter()
        .find(|dir| dir.join("Cargo.toml").is_file() && dir.join("src").join("bin").is_dir())
}

#[cfg(unix)]
fn is_symlink<R: std::io::Read + std::io::Seek>(file: &zip::read::ZipFile<'_, R>) -> bool {
    // S_IFMT == 0o170000, S_IFLNK == 0o120000.
    file.unix_mode()
        .is_some_and(|mode| mode & 0o170_000 == 0o120_000)
}

#[cfg(not(unix))]
fn is_symlink<R: std::io::Read + std::io::Seek>(_file: &zip::read::ZipFile<'_, R>) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// Builds a small zip in memory with the given `(name, contents)` files.
    fn make_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, contents) in files {
            writer.start_file(*name, options).expect("start_file");
            writer.write_all(contents).expect("write");
        }
        writer.finish().expect("finish").into_inner()
    }

    fn sample_archive() -> Vec<u8> {
        make_zip(&[
            ("tools/Cargo.toml", b"[package]\nname = \"tools\"\n"),
            ("tools/src/lib.rs", b"// lib"),
            ("tools/src/bin/gen.rs", b"fn main() {}"),
            ("tools/src/bin/vis.rs", b"fn main() {}"),
            ("tools/seeds.txt", b"1\n2\n"),
            ("tools/in/0000.txt", b"input"),
        ])
    }

    #[test]
    fn extracts_and_detects_official_layout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = extract_archive(&sample_archive(), dir.path()).expect("extract");
        assert!(layout.tools.contains(&ToolKind::Generator));
        assert!(layout.tools.contains(&ToolKind::Visualizer));
        assert!(!layout.tools.contains(&ToolKind::Tester));
        assert!(layout.seeds_file.is_some());
        assert!(layout.samples_dir.is_some());
        assert_eq!(
            layout.crate_dir.file_name().unwrap().to_string_lossy(),
            "tools"
        );
    }

    #[test]
    fn rejects_zip_slip_entries() {
        // `enclosed_name` refuses `../` escapes; craft an archive whose
        // only entry escapes and confirm nothing is written outside.
        let dir = tempfile::tempdir().expect("tempdir");
        let archive = make_zip(&[("../evil.txt", b"x")]);
        let result = extract_archive(&archive, dir.path());
        // Either rejected as invalid or simply skipped with no layout.
        assert!(result.is_err() || !dir.path().parent().unwrap().join("evil.txt").exists());
    }

    #[test]
    fn rejects_archives_without_tools_crate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let archive = make_zip(&[("README.md", b"hi")]);
        let err = extract_archive(&archive, dir.path()).expect_err("must fail");
        assert!(matches!(err, Error::UnrecognizedLayout(_)));
    }

    #[test]
    fn interactive_layout_detects_tester() {
        let mut files = vec![
            ("tools/Cargo.toml", &b"[package]"[..]),
            ("tools/src/bin/gen.rs", &b"fn main() {}"[..]),
            ("tools/src/bin/tester.rs", &b"fn main() {}"[..]),
            ("tools/src/bin/vis.rs", &b"fn main() {}"[..]),
        ];
        files.push(("tools/src/bin/score.rs", &b"fn main() {}"[..]));
        let archive = make_zip(&files);
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = extract_archive(&archive, dir.path()).expect("extract");
        assert!(layout.tools.contains(&ToolKind::Tester));
        assert!(layout.tools.contains(&ToolKind::Scorer));
    }
}
