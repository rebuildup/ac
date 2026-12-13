//! System testcase persistence (issue #100).
//!
//! `problem system-cases` downloads the system testcases a contest
//! publishes through public Dropbox shared links — the cargo-compete
//! `retrieve testcases --full` equivalent — and writes them under
//! `<problem>/testcases/system/` so `algorithm test` runs them as
//! ordinary file cases. Files are classified [`CaseKind::System`]
//! ([`crate::testrun::case_kind`]) and paired into `.in`/`.out` by
//! case key, mirroring the #99 `testcases/samples/` conventions:
//! a `.meta.json` provenance sidecar records the shared link used,
//! the remote path, fetch time, and a content hash.
//!
//! Link discovery order per problem:
//!
//! 1. `--link` — an explicit user-provided shared link (optionally
//!    narrowed by `--path`).
//! 2. Statement HTML — `dropbox.com` shared links embedded in the
//!    problem statement (all languages scanned).
//! 3. Community index — the `cargo-compete`/`snowchains` share plus
//!    the vendored contest→path-prefix map
//!    (`resources/dropbox-prefixes.json`, MIT OR Apache-2.0,
//!    qryxip/snowchains). Only official Dropbox API calls are made;
//!    nothing guesses alternate sources, and a missing public link is
//!    a `not_found` outcome, never an error.
//!
//! Remote layouts are normalized: `in/`/`input/` and `out/`/`output/`
//! directories (at any depth) split inputs from outputs, `.in`/`.out`/
//! `.ans` extensions do the same for flat files, loose files default
//! to inputs, and `.zip` archives are expanded in place. The `etc/`
//! folder of the community share is excluded, matching snowchains.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::dropbox::{self, DropboxApi, DropboxError, LinkKind, SharedLink};

/// Directory under `testcases/` marking cases as
/// [`CaseKind::System`](ac_algorithm::case::CaseKind).
pub const SYSTEM_DIR: &str = "system";
/// Sidecar file recording where the persisted cases came from.
const META_FILE: &str = ".meta.json";
/// Vendored contest→path-prefix map (see module docs for provenance).
const PATH_PREFIXES_JSON: &str = include_str!("../../resources/dropbox-prefixes.json");
/// Deepest `.zip` nesting expanded during materialization.
const MAX_ARCHIVE_DEPTH: u32 = 3;

/// Community share every indexed contest resolves against.
fn community_link() -> SharedLink {
    // The constant is a compile-time-validated share URL.
    dropbox::parse_shared_link(dropbox::COMMUNITY_SHARE_URL)
        .expect("COMMUNITY_SHARE_URL must parse")
}

/// contest slug → path prefix inside the community share.
static PATH_PREFIXES: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(PATH_PREFIXES_JSON).expect("dropbox-prefixes.json must parse")
});

/// Provenance sidecar content (`testcases/system/.meta.json`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SystemCasesMeta {
    /// Shared link the cases were downloaded through.
    pub source: String,
    /// How the link was found: `explicit`, `statement`, or
    /// `community-index`.
    pub source_kind: String,
    /// Path inside the shared folder that was listed (`""` = root).
    pub remote_path: String,
    /// Fetch time, unix milliseconds.
    pub fetched_at: i64,
    /// Number of `.in`/`.out` pairs materialized.
    pub cases: usize,
    /// Number of files written (excluding this sidecar).
    pub files: usize,
    /// Workspace-relative paths this command manages; used to remove
    /// stale files on the next run.
    pub managed: Vec<String>,
    /// SHA-256 over sorted `(path, content-sha256)` pairs, hex.
    pub content_hash: String,
}

/// One problem's persistence outcome on the wire.
#[derive(Clone, Debug, Serialize)]
pub struct SystemCasesWrite {
    /// Workspace directory name of the problem.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Shared link used.
    pub source: String,
    /// `explicit` | `statement` | `community-index`.
    pub source_kind: String,
    /// Path inside the share that was listed.
    pub remote_path: String,
    /// `.in`/`.out` case pairs written.
    pub cases: usize,
    /// Total files written (excluding `.meta.json`).
    pub files: usize,
    /// Total bytes written.
    pub bytes: u64,
    /// Previously managed files removed before writing.
    pub removed: usize,
    /// Remote files that did not classify as testcases.
    pub skipped: usize,
    /// Duplicate `(key, side)` pairs dropped (first wins).
    pub conflicts: usize,
    /// Fetch time, unix milliseconds.
    pub fetched_at: i64,
}

/// `problem.system_cases` wire report.
#[derive(Clone, Debug, Serialize)]
pub struct SystemCasesReport {
    /// Session id.
    pub session: ac_session::session::SessionId,
    /// Contest slug.
    pub contest: String,
    /// Per-problem outcomes in task-list order (`--all`) or single.
    pub problems: Vec<SystemCasesOutcome>,
}

/// One selected problem's outcome.
#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub enum SystemCasesOutcome {
    /// Cases were persisted.
    Written(SystemCasesWrite),
    /// No public system testcases were found for this problem — an
    /// expected outcome, not a failure.
    NotFound {
        /// Workspace directory name, or the requested id.
        problem: String,
        /// Official task screen name, when known.
        task: Option<String>,
        /// Why nothing was found (sources tried).
        reason: String,
    },
    /// The problem could not be processed; carries the reason.
    Failed {
        /// Workspace directory name, or the requested id.
        problem: String,
        /// Failure description.
        error: String,
    },
}

/// A remote `(link, path)` candidate plus how it was discovered.
#[derive(Clone, Debug)]
pub struct CaseSource {
    /// Validated shared link.
    pub link: SharedLink,
    /// Path inside the shared folder (`""` = link root).
    pub path: String,
    /// `explicit` | `statement` | `community-index`.
    pub kind: &'static str,
}

/// Extracts validated Dropbox shared links from statement HTML.
///
/// Scans for `dropbox.com` occurrences, expands each to the enclosing
/// `http(s)://` URL (or protocol-relative `//`), and keeps only inputs
/// [`dropbox::parse_shared_link`] accepts. Order of first appearance
/// is preserved; duplicates removed.
#[must_use]
pub fn extract_dropbox_links(html: &str) -> Vec<String> {
    let mut links: Vec<String> = Vec::new();
    let mut search_from = 0usize;
    while let Some(found) = html[search_from..].find("dropbox.com") {
        let host_pos = search_from + found;
        search_from = host_pos + "dropbox.com".len();

        // Expand backwards to the URL scheme. `//` inside any
        // `http(s)://` is always the rightmost candidate, so taking the
        // maximum position uniformly handles plain and
        // protocol-relative links; bounded so a distant earlier URL
        // cannot swallow unrelated text.
        let window_start = host_pos.saturating_sub(256);
        let window = &html[window_start..host_pos];
        let scheme_pos = ["https://", "http://", "//"]
            .iter()
            .filter_map(|needle| window.rfind(needle))
            .max();
        let Some(scheme_pos) = scheme_pos else {
            continue;
        };
        let start = window_start + scheme_pos;
        // `//`-relative links need a scheme; `http(s)://` already has one.
        let candidate = if html[start..].starts_with("//") {
            format!("https:{}", &html[start..url_end(html, start)])
        } else {
            html[start..url_end(html, start)].to_owned()
        };
        if let Ok(link) = dropbox::parse_shared_link(&candidate) {
            if !links.contains(&link.url) {
                links.push(link.url);
            }
        }
    }
    links
}

/// End offset (exclusive) of the URL starting at `start`: first
/// delimiter among whitespace, quotes, brackets, `&` (HTML-escaped
/// query separators), or backtick.
fn url_end(html: &str, start: usize) -> usize {
    html[start..]
        .find(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`' | ')' | ']' | '}' | '&')
        })
        .map_or(html.len(), |off| start + off)
}

/// The community-index [`CaseSource`] for one task: the shared
/// cargo-compete/snowchains Dropbox link at the contest's path prefix
/// plus the task index (`abc351_a` → `/abc351/a`).
#[must_use]
pub fn community_source(slug: &str, screen_name: &str) -> CaseSource {
    CaseSource {
        link: community_link(),
        path: community_path(slug, screen_name),
        kind: "community-index",
    }
}

/// Derives the community-index path for `screen_name` inside `slug`'s
/// share folder: `/{prefix}{index}` where `index` is the task suffix
/// (`abc351_a` → `a`) and `prefix` comes from the vendored map
/// (default `/{slug}/`).
#[must_use]
pub fn community_path(slug: &str, screen_name: &str) -> String {
    let prefix = PATH_PREFIXES
        .get(slug)
        .cloned()
        .unwrap_or_else(|| format!("/{slug}/"));
    let index = screen_name
        .rsplit('_')
        .next()
        .unwrap_or(screen_name)
        .to_lowercase();
    format!("/{}/{}", prefix.trim_matches('/'), index)
}

/// Which side of a case pair a classified file belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Input,
    Output,
}

/// Directory names that mark the input/output split at any depth.
fn marker_side(component: &str) -> Option<Side> {
    match component.to_lowercase().as_str() {
        "in" | "input" => Some(Side::Input),
        "out" | "output" | "answer" | "answers" => Some(Side::Output),
        _ => None,
    }
}

/// File names that unambiguously mean "the whole input"/"the whole
/// output" when no marker directory exists.
fn bare_name_side(lower_name: &str) -> Option<Side> {
    match lower_name {
        "input" | "input.txt" | "input.in" => Some(Side::Input),
        "output" | "output.txt" | "out.txt" | "answer" | "answer.txt" | "answers.txt"
        | "ans.txt" | "output.in" => Some(Side::Output),
        _ => None,
    }
}

/// Strips the last extension from the last path component only
/// (`a.b/c.d` → `a.b/c`, `dir.v2/x` → `dir.v2/x`).
fn strip_last_extension(path: &str) -> String {
    let (dir, name) = path.rsplit_once('/').map_or(("", path), |(d, n)| (d, n));
    let stripped = match name.rfind('.') {
        Some(dot) if dot > 0 => &name[..dot],
        _ => name,
    };
    if dir.is_empty() {
        stripped.to_owned()
    } else {
        format!("{dir}/{stripped}")
    }
}

/// Classifies one remote-relative path into `(side, key)`: the key is
/// the case identity shared by an input and its output (`in/0001.txt`
/// and `out/0001.txt` → key `0001`). `None` = not a testcase file.
fn classify(rel: &str) -> Option<(Side, String)> {
    let comps: Vec<&str> = rel.split('/').collect();
    if comps
        .iter()
        .any(|c| c.is_empty() || *c == "." || *c == ".." || c.starts_with('.'))
    {
        return None;
    }
    // Marker directory at any depth: `x/in/y.txt` → input `x/y`.
    if let Some(idx) = comps.iter().position(|c| marker_side(c).is_some()) {
        let side = marker_side(comps[idx]).expect("position matched");
        let rest = &comps[idx + 1..];
        if rest.is_empty() {
            return None;
        }
        let key = strip_last_extension(&rest.join("/"));
        return (!key.is_empty()).then_some((side, key));
    }
    let name = comps.last().expect("nonempty rel");
    let lower = name.to_lowercase();
    let parent = comps[..comps.len() - 1].join("/");
    if let Some(side) = bare_name_side(&lower) {
        // `data/input.txt` + `data/output.txt` pair on key `data`;
        // bare `input.txt`/`output.txt` at the root pair on `case`.
        let key = if parent.is_empty() {
            "case".to_owned()
        } else {
            parent
        };
        return Some((side, key));
    }
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_lowercase());
    // `.in` and loose files are inputs; only `.out`/`.ans` flip side.
    let side = match ext.as_deref() {
        Some("out" | "ans") => Side::Output,
        _ => Side::Input,
    };
    let key = strip_last_extension(rel);
    (!key.is_empty()).then_some((side, key))
}

/// One planned output file under `testcases/system/`.
#[derive(Clone, Debug)]
pub struct PlannedFile {
    /// Path relative to `testcases/system/` (`case-key.in`/`.out`, may
    /// contain `/` for nested remote layouts).
    pub path: String,
    /// File contents.
    pub bytes: Vec<u8>,
}

/// Result of [`plan_cases`].
#[derive(Clone, Debug, Default)]
pub struct PlannedCases {
    /// Files to write, sorted by path.
    pub files: Vec<PlannedFile>,
    /// Number of distinct case keys with an input.
    pub cases: usize,
    /// Remote files that did not classify as testcases.
    pub skipped: usize,
    /// Duplicate `(key, side)` pairs dropped (first wins).
    pub conflicts: usize,
}

/// Pairs classified remote files into `.in`/`.out` paths. Inputs and
/// outputs sharing a key become `key.in`/`key.out`; outputs without an
/// input are still written (they document the expected answer).
#[must_use]
pub fn plan_cases(remote: &[(String, Vec<u8>)]) -> PlannedCases {
    #[derive(Default)]
    struct Pair {
        input: Option<Vec<u8>>,
        output: Option<Vec<u8>>,
    }
    let mut pairs: BTreeMap<String, Pair> = BTreeMap::new();
    let mut skipped = 0usize;
    let mut conflicts = 0usize;
    let mut sorted: Vec<&(String, Vec<u8>)> = remote.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    for (rel, bytes) in sorted {
        let Some((side, key)) = classify(rel) else {
            skipped += 1;
            continue;
        };
        let pair = pairs.entry(key).or_default();
        let slot = match side {
            Side::Input => &mut pair.input,
            Side::Output => &mut pair.output,
        };
        if slot.is_some() {
            conflicts += 1;
        } else {
            *slot = Some(bytes.clone());
        }
    }
    let mut files = Vec::new();
    let mut cases = 0usize;
    for (key, pair) in pairs {
        if pair.input.is_some() {
            cases += 1;
        }
        if let Some(input) = pair.input {
            files.push(PlannedFile {
                path: format!("{key}.in"),
                bytes: input,
            });
        }
        if let Some(output) = pair.output {
            files.push(PlannedFile {
                path: format!("{key}.out"),
                bytes: output,
            });
        }
    }
    PlannedCases {
        files,
        cases,
        skipped,
        conflicts,
    }
}

/// `true` when `bytes` look like a zip archive (PK magic) or the name
/// ends in `.zip`.
fn is_zip(name: &str, bytes: &[u8]) -> bool {
    name.to_lowercase().ends_with(".zip")
        || bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(b"PK\x07\x08")
}

/// Expands zip archives in `remote` into their entries. Entry names
/// become the remote-relative path (the container name is dropped so
/// `cases/in/0001.txt` inside `cases.zip` still classifies); nested
/// archives recurse up to [`MAX_ARCHIVE_DEPTH`]. Unsafe entry names
/// (`..`, absolute, empty components) are skipped here and again by
/// [`classify`], so nothing escapes the workspace.
///
/// # Errors
///
/// [`std::io::Error`] when a zip cannot be read.
pub fn expand_archives(
    remote: &[(String, Vec<u8>)],
    depth: u32,
) -> std::io::Result<Vec<(String, Vec<u8>)>> {
    fn expand_one(
        name: &str,
        bytes: &[u8],
        depth: u32,
        out: &mut Vec<(String, Vec<u8>)>,
    ) -> std::io::Result<()> {
        if depth >= MAX_ARCHIVE_DEPTH || !is_zip(name, bytes) {
            out.push((name.to_owned(), bytes.to_vec()));
            return Ok(());
        }
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        for index in 0..archive.len() {
            let mut entry = archive
                .by_index(index)
                .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
            if entry.is_dir() {
                continue;
            }
            let entry_name = entry.name().replace('\\', "/");
            if entry_name.starts_with('/')
                || entry_name.split('/').any(|c| c == ".." || c.is_empty())
            {
                continue;
            }
            let mut data = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut data)?;
            expand_one(&entry_name, &data, depth + 1, out)?;
        }
        Ok(())
    }

    let mut out = Vec::new();
    for (name, bytes) in remote {
        expand_one(name, bytes, depth, &mut out)?;
    }
    Ok(out)
}

/// SHA-256 over sorted `(path, content-sha256)` pairs — provenance
/// that changes iff any persisted byte changes.
fn content_hash(files: &[PlannedFile]) -> String {
    let mut hasher = Sha256::new();
    let mut entries: Vec<(&str, String)> = files
        .iter()
        .map(|f| {
            let digest = Sha256::digest(&f.bytes);
            (f.path.as_str(), hex(&digest))
        })
        .collect();
    entries.sort();
    for (path, digest) in entries {
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
        hasher.update(digest.as_bytes());
        hasher.update(b"\n");
    }
    hex(&hasher.finalize())
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

/// Outcome of [`materialize`].
#[derive(Clone, Debug)]
pub struct MaterializeStats {
    /// `.in`/`.out` case pairs written.
    pub cases: usize,
    /// Files written (excluding `.meta.json`).
    pub files: usize,
    /// Bytes written.
    pub bytes: u64,
    /// Previously managed files removed.
    pub removed: usize,
}

/// Writes `planned` under `<case_root>/system/` plus the
/// provenance sidecar. Files listed in the previous `.meta.json`'s
/// `managed` set are removed first so a shrunk remote set never leaves
/// orphaned cases; anything else in the directory is left alone.
///
/// # Errors
///
/// [`std::io::Error`] on filesystem failure or a planned path that
/// would escape `testcases/system/` (defence in depth — [`classify`]
/// already rejects traversal).
pub fn materialize(
    case_root: &Path,
    planned: &PlannedCases,
    meta_fields: &MetaFields,
) -> std::io::Result<MaterializeStats> {
    let dir = case_root.join(SYSTEM_DIR);
    std::fs::create_dir_all(&dir)?;

    // Remove previously managed files recorded in the old sidecar.
    let mut removed = 0usize;
    let meta_path = dir.join(META_FILE);
    if let Ok(text) = std::fs::read_to_string(&meta_path) {
        if let Ok(old) = serde_json::from_str::<SystemCasesMeta>(&text) {
            for rel in &old.managed {
                let path = dir.join(rel);
                if path.starts_with(&dir) && path.is_file() {
                    std::fs::remove_file(&path)?;
                    removed += 1;
                }
            }
        }
    }

    let mut bytes = 0u64;
    let mut managed = Vec::with_capacity(planned.files.len());
    for file in &planned.files {
        let dest = dir.join(&file.path);
        if !dest.starts_with(&dir) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("planned path escapes testcases/{SYSTEM_DIR}: {}", file.path),
            ));
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, &file.bytes)?;
        bytes += file.bytes.len() as u64;
        managed.push(file.path.clone());
    }

    let meta = SystemCasesMeta {
        source: meta_fields.source.clone(),
        source_kind: meta_fields.source_kind.to_owned(),
        remote_path: meta_fields.remote_path.clone(),
        fetched_at: meta_fields.fetched_at,
        cases: planned.cases,
        files: planned.files.len(),
        managed,
        content_hash: content_hash(&planned.files),
    };
    let meta_json = serde_json::to_string_pretty(&meta)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    std::fs::write(&meta_path, format!("{meta_json}\n"))?;

    Ok(MaterializeStats {
        cases: planned.cases,
        files: planned.files.len(),
        bytes,
        removed,
    })
}

/// Provenance fields [`materialize`] stamps into `.meta.json`.
#[derive(Clone, Debug)]
pub struct MetaFields {
    /// Shared link used.
    pub source: String,
    /// `explicit` | `statement` | `community-index`.
    pub source_kind: &'static str,
    /// Path inside the share that was listed.
    pub remote_path: String,
    /// Fetch time, unix milliseconds.
    pub fetched_at: i64,
}

/// Fetches every remote file under `path` in `link` (or the single
/// file a file-link points at), expands archives, and plans cases.
/// Returns the planned set plus download statistics.
///
/// # Errors
///
/// [`DropboxError::NotFound`] when the link/path has no public
/// testcase folder; other [`DropboxError`]s propagate.
pub fn fetch_planned(
    api: &dyn DropboxApi,
    link: &SharedLink,
    path: &str,
) -> Result<(PlannedCases, usize, u64), DropboxError> {
    let info = api.link_info(link)?;
    let mut remote: Vec<(String, Vec<u8>)> = Vec::new();
    let mut downloaded = 0usize;
    let mut bytes = 0u64;
    match info.kind {
        LinkKind::File => {
            // File links download by id; the display name becomes the
            // remote-relative path so `foo.zip` still expands.
            let data = api.download(link, &info.id)?;
            bytes += data.len() as u64;
            downloaded += 1;
            remote.push((info.name, data));
        }
        LinkKind::Folder => {
            for file in api.list_files(link, path)? {
                let data = api.download(link, &file.path)?;
                bytes += data.len() as u64;
                downloaded += 1;
                remote.push((file.rel, data));
            }
        }
    }
    let expanded = expand_archives(&remote, 0)
        .map_err(|err| DropboxError::Parse(format!("archive expansion failed: {err}")))?;
    let planned = plan_cases(&expanded);
    Ok((planned, downloaded, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(files: &[(&str, &str)]) -> Vec<(String, Vec<u8>)> {
        files
            .iter()
            .map(|(n, c)| (n.to_string(), c.as_bytes().to_vec()))
            .collect()
    }

    #[test]
    fn classify_marker_dirs_at_any_depth() {
        assert_eq!(
            classify("in/0001.txt"),
            Some((Side::Input, "0001".to_owned()))
        );
        assert_eq!(
            classify("out/0001.txt"),
            Some((Side::Output, "0001".to_owned()))
        );
        assert_eq!(
            classify("cases/in/sub/0001.dat"),
            Some((Side::Input, "sub/0001".to_owned()))
        );
        assert_eq!(
            classify("INPUT/0001"),
            Some((Side::Input, "0001".to_owned()))
        );
        // `etc` is not a marker; a loose extensionless file defaults to
        // an input keyed by its full relative path.
        assert_eq!(
            classify("etc/readme"),
            Some((Side::Input, "etc/readme".to_owned()))
        );
    }

    #[test]
    fn classify_extensions_and_bare_names() {
        assert_eq!(classify("foo.in"), Some((Side::Input, "foo".to_owned())));
        assert_eq!(
            classify("dir/foo.out"),
            Some((Side::Output, "dir/foo".to_owned()))
        );
        assert_eq!(
            classify("dir/foo.ans"),
            Some((Side::Output, "dir/foo".to_owned()))
        );
        assert_eq!(
            classify("data/input.txt"),
            Some((Side::Input, "data".to_owned()))
        );
        assert_eq!(
            classify("data/answer.txt"),
            Some((Side::Output, "data".to_owned()))
        );
        // Loose file → input with extension stripped.
        assert_eq!(classify("0001.txt"), Some((Side::Input, "0001".to_owned())));
        assert_eq!(classify("../evil.in"), None);
        assert_eq!(classify("a//b.in"), None);
        assert_eq!(classify(".hidden.in"), None);
    }

    #[test]
    fn plan_cases_pairs_inputs_and_outputs() {
        let files = remote(&[
            ("in/0001.txt", "1\n"),
            ("out/0001.txt", "1\n"),
            ("in/0002.txt", "2\n"),
            ("sample.in", "3\n"),
            ("sample.out", "3\n"),
            ("orphan.out", "9\n"),
            ("readme.md", "hi\n"),
        ]);
        let planned = plan_cases(&files);
        // Keys with an input: 0001, 0002, sample, readme (orphan has
        // output only).
        assert_eq!(planned.cases, 4);
        let paths: Vec<&str> = planned.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "0001.in",
                "0001.out",
                "0002.in",
                "orphan.out",
                "readme.in",
                "sample.in",
                "sample.out"
            ]
        );
        assert_eq!(planned.skipped, 0);
    }

    #[test]
    fn plan_cases_counts_conflicts() {
        let files = remote(&[("in/a.txt", "1"), ("in/a.txt", "2"), ("a.in", "3")]);
        // `in/a.txt` and `a.in` both → input key `a`: two conflicts.
        let planned = plan_cases(&files);
        assert_eq!(planned.conflicts, 2);
        assert_eq!(planned.cases, 1);
    }

    #[test]
    fn extract_links_finds_and_validates() {
        let html = r#"
            <p>テストケースは <a href="https://www.dropbox.com/sh/abc123/keyXYZ?dl=0">こちら</a></p>
            <p>see https://dropbox.com/s/def456/key2/cases.zip?dl=1 and
               https://example.com/sh/not-dropbox and dropbox.com/no-scheme</p>
        "#;
        let links = extract_dropbox_links(html);
        assert_eq!(
            links,
            [
                "https://www.dropbox.com/sh/abc123/keyXYZ?dl=0".to_owned(),
                "https://dropbox.com/s/def456/key2/cases.zip?dl=1".to_owned(),
            ]
        );
    }

    #[test]
    fn community_path_uses_prefix_map_and_default() {
        // abc042 is mapped to the merged arc058 share.
        assert_eq!(community_path("abc042", "abc042_c"), "/arc058_abc042/c");
        // Unmapped contests default to /{slug}/{index}.
        assert_eq!(community_path("abc999", "abc999_a"), "/abc999/a");
        assert_eq!(community_path("agc001", "agc001_a"), "/agc001/a");
    }

    #[test]
    fn materialize_writes_layout_and_cleans_managed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(&problem).expect("mkdir");
        let planned = plan_cases(&remote(&[("in/0001.txt", "1\n"), ("out/0001.txt", "1\n")]));
        let meta = MetaFields {
            source: "https://www.dropbox.com/sh/x/y".to_owned(),
            source_kind: "community-index",
            remote_path: "/abc351/a".to_owned(),
            fetched_at: 1_700_000_000_000,
        };
        let stats = materialize(&problem.join("testcases"), &planned, &meta).expect("materialize");
        assert_eq!(stats.cases, 1);
        assert_eq!(stats.files, 2);
        let dir = problem.join("testcases").join(SYSTEM_DIR);
        assert_eq!(
            std::fs::read_to_string(dir.join("0001.in")).expect("in"),
            "1\n"
        );
        let meta_text = std::fs::read_to_string(dir.join(META_FILE)).expect("meta");
        let parsed: SystemCasesMeta = serde_json::from_str(&meta_text).expect("parse");
        assert_eq!(parsed.source_kind, "community-index");
        assert_eq!(parsed.managed, ["0001.in", "0001.out"]);

        // Second run with a shrunk set removes both previously
        // managed files, then rewrites the surviving input.
        let planned2 = plan_cases(&remote(&[("in/0001.txt", "1\n")]));
        let stats2 =
            materialize(&problem.join("testcases"), &planned2, &meta).expect("rematerialize");
        assert_eq!(stats2.removed, 2);
        assert!(!dir.join("0001.out").exists());
        // A user file outside `managed` survives.
        std::fs::write(dir.join("notes.txt"), "mine\n").expect("write");
        materialize(&problem.join("testcases"), &planned2, &meta).expect("again");
        assert!(dir.join("notes.txt").exists());
    }

    #[test]
    fn persisted_cases_discover_as_system_kind() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(&problem).expect("mkdir");
        let planned = plan_cases(&remote(&[("in/0001.txt", "1\n"), ("out/0001.txt", "1\n")]));
        let meta = MetaFields {
            source: "https://www.dropbox.com/sh/x/y".to_owned(),
            source_kind: "explicit",
            remote_path: String::new(),
            fetched_at: 0,
        };
        materialize(&problem.join("testcases"), &planned, &meta).expect("materialize");
        let cases = crate::testrun::discover_manual_cases(&problem).expect("discover");
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].kind, ac_algorithm::case::CaseKind::System);
        assert_eq!(cases[0].name, "system/0001");
        assert!(cases[0].expected.is_some());
    }

    #[test]
    fn expand_archives_unzips_pk_zip() {
        // Build a real zip in memory.
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buf);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            writer.start_file("in/0001.txt", options).expect("start");
            std::io::Write::write_all(&mut writer, b"1\n").expect("write");
            writer.start_file("out/0001.txt", options).expect("start");
            std::io::Write::write_all(&mut writer, b"1\n").expect("write");
            writer.finish().expect("finish");
        }
        let zip_bytes = buf.into_inner();
        let remote = vec![("cases.zip".to_owned(), zip_bytes)];
        let expanded = expand_archives(&remote, 0).expect("expand");
        let rels: Vec<&str> = expanded.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(rels, ["in/0001.txt", "out/0001.txt"]);
        let planned = plan_cases(&expanded);
        assert_eq!(planned.cases, 1);
    }
}
