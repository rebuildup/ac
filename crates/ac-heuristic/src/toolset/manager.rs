//! Toolset preparation orchestration (H-01, issue #29).
//!
//! [`ToolsetManager::prepare`] runs the full acquisition pipeline for one
//! contest problem: discover the archive link on the task page (or accept
//! an explicit URL), download through the [`ToolFetcher`] seam, verify
//! the SHA-256, extract the ZIP, build the official Cargo tools, probe
//! the resulting binaries, and persist provenance + lifecycle state to
//! the `toolsets` table. Every failure stage is recorded with a
//! structured `failure`/`failure_detail` pair before the error
//! propagates.
//!
//! Scope boundary (issue #29): this is acquisition/build/configuration
//! only. Seed generation, parallel evaluation, and runner orchestration
//! belong to #30; the probe here is a binary health check, not an
//! evaluation.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::time::SystemTime;

use ac_services::files::fingerprint_bytes;
use ac_services::repos::ToolsetRecord;
use ac_services::store::Store;
use serde_json::json;

use crate::ids::EvaluationToolsetId;
use crate::toolset::acquire::{self, ToolFetcher};
use crate::toolset::build;
use crate::toolset::layout;
use crate::toolset::{
    ContestToolConfig, Error, EvaluationToolset, ScoreDirection, ScoreKind, ToolKind, ToolProtocol,
};

/// Overrides for [`ToolsetManager::prepare`].
#[derive(Clone, Debug, Default)]
pub struct PrepareOptions {
    /// Explicit archive URL; skips task-page discovery when set.
    pub archive_url: Option<String>,
    /// Expected lowercase hex SHA-256 of the archive; verified when set.
    pub expected_sha256: Option<String>,
    /// Rebuild even when release binaries already exist.
    pub rebuild: bool,
}

/// Health-check result for one tool binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolProbe {
    /// Tool the binary implements.
    pub kind: ToolKind,
    /// Binary path that was probed.
    pub path: PathBuf,
    /// Whether the binary executed within the probe deadline.
    pub ok: bool,
    /// Exit status or failure reason, for diagnostics.
    pub detail: String,
}

/// A prepared, persisted toolset ready for evaluation (#30 consumes it).
#[derive(Clone, Debug)]
pub struct PreparedToolset {
    /// Domain toolset record (contract + provenance).
    pub toolset: EvaluationToolset,
    /// Root of the extracted/built tree.
    pub install_root: PathBuf,
    /// Downloaded archive kept for provenance.
    pub archive_path: PathBuf,
    /// Runnable binary per tool kind.
    pub binaries: BTreeMap<ToolKind, PathBuf>,
    /// Per-tool probe outcomes from preparation time.
    pub probe: Vec<ToolProbe>,
}

/// Acquires, builds, and records official evaluation toolsets.
///
/// One manager serves many preparations; it borrows the [`Store`] and a
/// [`ToolFetcher`], and writes installs under `install_root` (typically
/// `<data-dir>/files/toolsets/`).
pub struct ToolsetManager<'a, F: ToolFetcher> {
    store: &'a Store,
    fetcher: &'a F,
    install_root: PathBuf,
}

impl<'a, F: ToolFetcher> ToolsetManager<'a, F> {
    /// Creates a manager writing installs under `install_root`.
    #[must_use]
    pub fn new(store: &'a Store, fetcher: &'a F, install_root: impl Into<PathBuf>) -> Self {
        Self {
            store,
            fetcher,
            install_root: install_root.into(),
        }
    }

    /// Prepares the toolset for `config.problem` end to end.
    ///
    /// On success the `toolsets` row reaches `ready` and a cache entry +
    /// file reference pin the archive provenance. On failure the row
    /// reaches `failed` with the stage in `failure` and the raw reason in
    /// `failure_detail`, then the [`Error`] is returned.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnsupportedPlatform`] off unix, [`Error::Fetch`]
    /// / [`Error::HttpStatus`] / [`Error::NoArchiveLink`] for acquisition
    /// problems, [`Error::HashMismatch`] on digest mismatch,
    /// [`Error::InvalidArchive`] / [`Error::UnrecognizedLayout`] for bad
    /// archives, [`Error::Build`] for compile failures, and
    /// [`Error::Probe`] when a produced binary does not run.
    pub fn prepare(
        &self,
        config: &ContestToolConfig,
        options: &PrepareOptions,
    ) -> Result<PreparedToolset, Error> {
        let mut draft = RecordDraft::new(config)?;

        // Resolve the archive URL(s): explicit override or task-page
        // scan. Task pages can link non-tool archives (e.g. ahc001's
        // `seeds.zip` system-test seeds) ahead of the tools zip, so
        // discovery yields every candidate and each is tried in order
        // until one extracts as a valid tools layout. The
        // `_windows.zip` variant is discovered alongside but only
        // recorded — building it is Phase 2 work (ADR-0006).
        let (candidates, windows_url) = self.resolve_archive_urls(config, options, &draft)?;
        if let Some(windows) = windows_url {
            if let Some(object) = draft.config.as_object_mut() {
                object.insert("windows_archive_url".to_owned(), json!(windows));
            }
        }

        let mut last_layout_err = None;
        for (index, url) in candidates.iter().enumerate() {
            match self.prepare_candidate(config, draft.clone(), url, options) {
                Ok(prepared) => return Ok(prepared),
                Err(err) => {
                    // Only archive-content failures justify trying the
                    // next discovered link; fetch/hash/build/probe
                    // errors are authoritative. An explicit
                    // `--archive-url` has exactly one candidate anyway.
                    let retryable = options.archive_url.is_none()
                        && index + 1 < candidates.len()
                        && matches!(err, Error::InvalidArchive(_) | Error::UnrecognizedLayout(_));
                    if !retryable {
                        return Err(err);
                    }
                    last_layout_err = Some(err);
                }
            }
        }
        Err(last_layout_err.unwrap_or(Error::NoArchiveLink {
            url: acquire::task_page_url(config.contest.as_str(), &draft.problem),
        }))
    }

    /// Runs the per-archive pipeline for one candidate URL: download,
    /// fingerprint, extract, build, probe, persist. `draft` is consumed
    /// so the persisted record carries this attempt's identity.
    fn prepare_candidate(
        &self,
        config: &ContestToolConfig,
        mut draft: RecordDraft,
        url: &str,
        options: &PrepareOptions,
    ) -> Result<PreparedToolset, Error> {
        let problem_id = config
            .problem_id()
            .map_err(|err| Error::InvalidConfig(err.to_string()))?;

        // Download, fingerprint, and verify against the expected digest.
        let (archive, fingerprint) =
            self.download_archive(url, options.expected_sha256.as_deref(), &draft)?;

        // Identity derives from the archive content so re-preparing the
        // same distribution is idempotent.
        let id = EvaluationToolsetId::new(format!(
            "{}-{}",
            problem_id.task(),
            &fingerprint.sha256[..12]
        ));
        // From here on, failures upsert the content-derived id so a retry
        // of the same archive replaces the failed row instead of
        // accumulating parallel failure records.
        draft.id = Some(id.as_str().to_owned());
        let install_dir = self.install_root.join(id.as_str());
        let archive_path = install_dir.join("archive.zip");
        std::fs::create_dir_all(&install_dir)?;
        std::fs::write(&archive_path, &archive)?;

        // Extract + detect layout.
        let extracted = install_dir.join("src");
        let layout = match layout::extract_archive(&archive, &extracted) {
            Ok(layout) => layout,
            Err(err) => {
                let stage = if matches!(err, Error::UnrecognizedLayout(_)) {
                    "unrecognized_layout"
                } else {
                    "invalid_archive"
                };
                return Err(self.fail(&draft, stage, err));
            }
        };

        // Build (skipped when the archive ships release binaries).
        let build_log = install_dir.join("build.log");
        let outcome = match build::build_tools(&layout, &build_log, options.rebuild) {
            Ok(outcome) => outcome,
            Err(err) => return Err(self.fail(&draft, "build", err)),
        };

        // Probe each produced binary.
        let probe = probe_binaries(&layout.tools, &outcome.binaries);
        if let Some(failed) = probe.iter().find(|result| !result.ok) {
            return Err(self.fail(
                &draft,
                "probe",
                Error::Probe {
                    tool: failed.kind,
                    reason: failed.detail.clone(),
                },
            ));
        }

        // Contract fields: config wins, archive detection fills gaps.
        let protocol = config.protocol.unwrap_or_else(|| {
            if layout.tools.contains(&ToolKind::Tester) {
                ToolProtocol::Interactive
            } else {
                ToolProtocol::Batch
            }
        });
        let seeds_version = config.seeds_version.clone().or_else(|| {
            layout
                .seeds_file
                .as_ref()
                .and_then(|path| ac_services::files::fingerprint_file(path).ok())
                .map(|fp| format!("seeds-{}", &fp.sha256[..12]))
        });

        let toolset = EvaluationToolset {
            id: id.clone(),
            problem: problem_id.clone(),
            source_url: url.to_owned(),
            archive_sha256: fingerprint.sha256.clone(),
            protocol,
            score_direction: config.score_direction,
            score_kind: config.score_kind,
            tools: layout.tools.clone(),
            seeds_version,
            toolchain: outcome.toolchain.clone(),
            created_at: SystemTime::now(),
        };

        // Persist provenance: toolsets row + file ref + cache entry.
        self.persist_ready(
            draft,
            &toolset,
            &install_dir,
            url,
            &archive_path,
            &fingerprint.sha256,
        )?;

        Ok(PreparedToolset {
            toolset,
            install_root: install_dir,
            archive_path,
            binaries: outcome.binaries,
            probe,
        })
    }

    /// Lists persisted toolset records for a contest (`None` = all).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] on query failure.
    pub fn list(&self, contest: Option<&str>) -> Result<Vec<ToolsetRecord>, Error> {
        Ok(self.store.toolsets().list_by_contest(contest)?)
    }

    /// Re-probes the binaries under an installed toolset tree
    /// (`<install>/src/<crate>/target/release`). Read-only; does not
    /// touch the store.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnrecognizedLayout`] when no release directory is
    /// found under the install root.
    pub fn probe_install(
        &self,
        install_root: &Path,
        tools: &BTreeSet<ToolKind>,
    ) -> Result<Vec<ToolProbe>, Error> {
        let release_dir = crate_release_dir(install_root).ok_or_else(|| {
            Error::UnrecognizedLayout(format!(
                "no target/release under {}",
                install_root.display()
            ))
        })?;
        let binaries = tools
            .iter()
            .copied()
            .map(|kind| (kind, release_dir.join(kind.binary_name())))
            .collect();
        Ok(probe_binaries(tools, &binaries))
    }

    /// Downloads `url` through the fetcher seam and verifies the SHA-256
    /// against `expected_sha256` when supplied.
    fn download_archive(
        &self,
        url: &str,
        expected_sha256: Option<&str>,
        draft: &RecordDraft,
    ) -> Result<(Vec<u8>, ac_services::files::FileFingerprint), Error> {
        let archive = self
            .fetcher
            .get(url)
            .map_err(|err| self.fail(draft, "fetch", err))?;
        let fingerprint = fingerprint_bytes(&archive);
        let hash_ok = expected_sha256
            .is_none_or(|expected| expected.eq_ignore_ascii_case(&fingerprint.sha256));
        if !hash_ok {
            return Err(self.fail(
                draft,
                "hash_mismatch",
                Error::HashMismatch {
                    url: url.to_owned(),
                    expected: expected_sha256.unwrap_or_default().to_owned(),
                    actual: fingerprint.sha256.clone(),
                },
            ));
        }
        Ok((archive, fingerprint))
    }

    /// Resolves the archive URL candidates: `options.archive_url` wins
    /// (single candidate, no windows variant); otherwise the task page
    /// is scanned for official tool links and every non-windows link
    /// is a candidate in page order — task pages may link unrelated
    /// archives (system-test `seeds.zip`) before the tools zip, so the
    /// caller tries them until one yields a valid layout. Returns the
    /// candidates plus the `_windows.zip` variant when one was
    /// discovered (it is recorded in the toolset config, never fetched
    /// on unix).
    fn resolve_archive_urls(
        &self,
        config: &ContestToolConfig,
        options: &PrepareOptions,
        draft: &RecordDraft,
    ) -> Result<(Vec<String>, Option<String>), Error> {
        if let Some(url) = &options.archive_url {
            return Ok((vec![url.clone()], None));
        }
        // Task-page slugs are the full problem id (`<contest>_<label>`,
        // e.g. `ahc073_a`), not the bare label (verified against real
        // task pages, docs/verification/ahc-real-archive.md).
        let problem_id = config
            .problem_id()
            .map_err(|err| Error::InvalidConfig(err.to_string()))?;
        let page_url = acquire::task_page_url(config.contest.as_str(), problem_id.task());
        let html = self
            .fetch_text(&page_url)
            .map_err(|err| self.fail(draft, "fetch", err))?;
        let links = acquire::find_tool_archives(&html);
        let candidates: Vec<String> = links
            .iter()
            .filter(|link| !link.windows)
            .map(|link| link.url.clone())
            .collect();
        if candidates.is_empty() {
            return Err(self.fail(draft, "no_archive", Error::NoArchiveLink { url: page_url }));
        }
        let windows = links
            .iter()
            .find(|link| link.windows)
            .map(|link| link.url.clone());
        Ok((candidates, windows))
    }

    /// Persists a `ready` record plus provenance (file ref, cache entry,
    /// event) for a successfully prepared toolset.
    fn persist_ready(
        &self,
        draft: RecordDraft,
        toolset: &EvaluationToolset,
        install_dir: &Path,
        url: &str,
        archive_path: &Path,
        archive_sha256: &str,
    ) -> Result<(), Error> {
        let mut record = draft.into_record(toolset, install_dir, url);
        record.fetched_at = Some(unix_millis_now());
        self.store.toolsets().upsert(&record)?;
        let _ = self
            .store
            .file_refs()
            .register(archive_path, "toolset-archive");
        let _ = self.store.cache().upsert(&ac_services::repos::CacheEntry {
            key: format!("toolsets/{}", toolset.id.as_str()),
            url: url.to_owned(),
            fetched_at: unix_millis_now(),
            content_hash: Some(archive_sha256.to_owned()),
            ttl_ms: None,
            expires_at: None,
            file_path: Some(archive_path.to_string_lossy().into_owned()),
            created_at: 0,
            updated_at: 0,
        });
        self.store.events().append(
            "toolset.ready",
            json!({
                "id": record.id,
                "contest": record.contest,
                "problem": record.problem,
            }),
        )?;
        Ok(())
    }

    fn fetch_text(&self, url: &str) -> Result<String, Error> {
        Ok(String::from_utf8_lossy(&self.fetcher.get(url)?).into_owned())
    }

    /// Persists a `failed` record for `draft` and returns `err`.
    /// The persistence itself is best-effort so it cannot mask the real
    /// failure.
    fn fail(&self, draft: &RecordDraft, stage: &str, err: Error) -> Error {
        let mut record = draft.clone().into_record_failed(stage, &err.to_string());
        record.fetched_at = Some(unix_millis_now());
        let _ = self.store.toolsets().upsert(&record);
        err
    }
}

/// Finds `target/release` under the extracted crate dir for re-probing
/// and for resolving runnable binaries from a persisted install root.
pub(crate) fn crate_release_dir(install_root: &Path) -> Option<PathBuf> {
    let src = install_root.join("src");
    for entry in std::fs::read_dir(&src).ok()?.flatten() {
        let candidate = entry.path().join("target").join("release");
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

fn unix_millis_now() -> i64 {
    let millis = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    i64::try_from(millis).unwrap_or(i64::MAX)
}

/// Draft of a [`ToolsetRecord`] assembled before the archive identity is
/// known; completed into a full record once download succeeds. Failure
/// records use the content-derived id when it is already known (so a
/// retry upserts the same row) and a clock-unique `failed-*` id
/// otherwise.
#[derive(Clone)]
struct RecordDraft {
    /// Content-derived toolset id, set once the archive hash is known.
    id: Option<String>,
    contest: String,
    problem: String,
    protocol: String,
    score_direction: String,
    score_kind: String,
    config: serde_json::Value,
    seeds_version: Option<String>,
}

impl RecordDraft {
    fn new(config: &ContestToolConfig) -> Result<Self, Error> {
        let problem = config
            .problem_id()
            .map_err(|err| Error::InvalidConfig(err.to_string()))?;
        Ok(Self {
            id: None,
            contest: config.contest.as_str().to_owned(),
            problem: problem.task().to_owned(),
            protocol: protocol_str(config.protocol.unwrap_or(ToolProtocol::Batch)).to_owned(),
            score_direction: score_direction_str(config.score_direction).to_owned(),
            score_kind: score_kind_str(config.score_kind).to_owned(),
            config: serde_json::to_value(config).unwrap_or(serde_json::Value::Null),
            seeds_version: config.seeds_version.clone(),
        })
    }

    fn into_record(
        self,
        toolset: &EvaluationToolset,
        install_dir: &Path,
        source_url: &str,
    ) -> ToolsetRecord {
        ToolsetRecord {
            id: toolset.id.as_str().to_owned(),
            contest: self.contest,
            problem: self.problem,
            protocol: protocol_str(toolset.protocol).to_owned(),
            score_direction: score_direction_str(toolset.score_direction).to_owned(),
            score_kind: score_kind_str(toolset.score_kind).to_owned(),
            tools: serde_json::to_value(&toolset.tools).unwrap_or(serde_json::Value::Null),
            source_url: source_url.to_owned(),
            archive_sha256: toolset.archive_sha256.clone(),
            seeds_version: toolset.seeds_version.clone().or(self.seeds_version),
            toolchain: toolset
                .toolchain
                .as_ref()
                .and_then(|info| serde_json::to_value(info).ok()),
            status: "ready".to_owned(),
            failure: None,
            failure_detail: None,
            install_root: Some(install_dir.to_string_lossy().into_owned()),
            config: Some(self.config),
            fetched_at: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn into_record_failed(self, stage: &str, detail: &str) -> ToolsetRecord {
        ToolsetRecord {
            id: self
                .id
                .unwrap_or_else(|| format!("failed-{}-{}", self.problem, unix_millis_now())),
            contest: self.contest,
            problem: self.problem,
            protocol: self.protocol,
            score_direction: self.score_direction,
            score_kind: self.score_kind,
            tools: serde_json::Value::Null,
            source_url: String::new(),
            archive_sha256: String::new(),
            seeds_version: self.seeds_version,
            toolchain: None,
            status: "failed".to_owned(),
            failure: Some(stage.to_owned()),
            failure_detail: Some(detail.to_owned()),
            install_root: None,
            config: Some(self.config),
            fetched_at: None,
            created_at: 0,
            updated_at: 0,
        }
    }
}

fn protocol_str(protocol: ToolProtocol) -> &'static str {
    match protocol {
        ToolProtocol::Batch => "batch",
        ToolProtocol::Interactive => "interactive",
    }
}

fn score_direction_str(direction: ScoreDirection) -> &'static str {
    match direction {
        ScoreDirection::Maximize => "max",
        ScoreDirection::Minimize => "min",
    }
}

fn score_kind_str(kind: ScoreKind) -> &'static str {
    match kind {
        ScoreKind::Absolute => "absolute",
        ScoreKind::RelativeReference => "relative",
    }
}

/// Runs each tool binary with `--help` under a short deadline. Any clean
/// exit counts as healthy — the official tools do not share a `--help`
/// contract, so this checks "the binary executes", not flag semantics.
/// Spawn failure or timeout is a probe failure.
fn probe_binaries(
    tools: &BTreeSet<ToolKind>,
    binaries: &BTreeMap<ToolKind, PathBuf>,
) -> Vec<ToolProbe> {
    tools
        .iter()
        .copied()
        .map(|kind| {
            let path = binaries.get(&kind).cloned().unwrap_or_default();
            let (ok, detail) = run_probe(&path);
            ToolProbe {
                kind,
                path,
                ok,
                detail,
            }
        })
        .collect()
}

#[cfg(unix)]
fn run_probe(path: &Path) -> (bool, String) {
    use std::os::unix::fs::PermissionsExt;

    if !path.is_file() {
        return (false, "binary missing".to_owned());
    }
    let executable =
        std::fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0);
    if !executable {
        return (false, "binary not executable".to_owned());
    }

    let mut command = Command::new(path);
    command
        .arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ac_services::jobs::apply_scrubbed_env(&mut command, &BTreeMap::new());
    let Ok(mut child) = command.spawn() else {
        return (false, "spawn failed".to_owned());
    };
    let deadline = std::time::Instant::now() + build::PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let detail = status
                    .code()
                    .map_or_else(|| "signal".to_owned(), |code| code.to_string());
                return (true, format!("exit {detail}"));
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return (false, "probe timed out".to_owned());
            }
            Err(err) => return (false, format!("wait failed: {err}")),
        }
    }
}

#[cfg(not(unix))]
fn run_probe(_path: &Path) -> (bool, String) {
    (false, "unsupported platform".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ContestId;
    use crate::toolset::{EvaluationLimits, VisualizerSource};

    fn config() -> ContestToolConfig {
        ContestToolConfig {
            contest: ContestId::new("ahc999"),
            problem: "a".to_owned(),
            score_direction: ScoreDirection::Maximize,
            score_kind: ScoreKind::Absolute,
            protocol: None,
            limits: EvaluationLimits::default(),
            seeds_version: None,
            visualizer: VisualizerSource::LocalTool,
        }
    }

    #[test]
    fn record_draft_maps_config_strings() {
        let draft = RecordDraft::new(&config()).expect("valid test config");
        assert_eq!(draft.problem, "ahc999_a");
        assert_eq!(draft.protocol, "batch");
        assert_eq!(draft.score_direction, "max");
        assert_eq!(draft.score_kind, "absolute");
    }

    #[cfg(unix)]
    #[test]
    fn probe_rejects_missing_and_non_executable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("gen");
        let (ok, detail) = run_probe(&missing);
        assert!(!ok);
        assert_eq!(detail, "binary missing");

        let script = dir.path().join("vis");
        std::fs::write(&script, b"#!/bin/sh\nexit 0\n").expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644))
                .expect("chmod");
        }
        let (ok, detail) = run_probe(&script);
        assert!(!ok);
        assert_eq!(detail, "binary not executable");
    }

    #[cfg(unix)]
    #[test]
    fn probe_accepts_executable_script() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("tester");
        std::fs::write(&script, b"#!/bin/sh\nexit 0\n").expect("write");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        let (ok, detail) = run_probe(&script);
        assert!(ok, "{detail}");
    }

    /// In-memory fetcher: URL → bytes.
    #[cfg(unix)]
    struct MapFetcher {
        entries: std::collections::HashMap<String, Vec<u8>>,
    }

    #[cfg(unix)]
    impl crate::toolset::ToolFetcher for MapFetcher {
        fn get(&self, url: &str) -> Result<Vec<u8>, Error> {
            self.entries.get(url).cloned().ok_or_else(|| Error::Fetch {
                url: url.to_owned(),
                reason: "not found".to_owned(),
            })
        }
    }

    #[cfg(unix)]
    fn make_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write as _;
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, contents) in files {
            writer.start_file(*name, options).expect("start_file");
            writer.write_all(contents).expect("write");
        }
        writer.finish().expect("finish").into_inner()
    }

    /// Archive with the official skeleton plus prebuilt shell-script
    /// binaries so preparation skips `cargo build` and the probe can
    /// execute them.
    #[cfg(unix)]
    fn fixture_archive() -> Vec<u8> {
        make_zip(&[
            ("tools/Cargo.toml", b"[package]\nname = \"tools\"\n"),
            ("tools/src/lib.rs", b"// lib"),
            ("tools/src/bin/gen.rs", b"fn main() {}"),
            ("tools/src/bin/tester.rs", b"fn main() {}"),
            ("tools/src/bin/vis.rs", b"fn main() {}"),
            ("tools/seeds.txt", b"1\n2\n"),
            ("tools/target/release/gen", b"#!/bin/sh\nexit 0\n"),
            ("tools/target/release/tester", b"#!/bin/sh\nexit 0\n"),
            ("tools/target/release/vis", b"#!/bin/sh\nexit 0\n"),
        ])
    }

    #[cfg(unix)]
    #[test]
    fn prepare_end_to_end_with_prebuilt_archive() {
        use std::os::unix::fs::PermissionsExt;

        let archive = fixture_archive();
        let url = "https://img.atcoder.jp/ahc999/x.zip";
        let mut fetcher = MapFetcher {
            entries: std::collections::HashMap::new(),
        };
        fetcher.entries.insert(url.to_owned(), archive);

        let mut store = Store::open_in_memory().expect("store");
        store.migrate().expect("migrate");
        let dir = tempfile::tempdir().expect("tempdir");
        let manager = ToolsetManager::new(&store, &fetcher, dir.path());

        // Zip-extracted prebuilt binaries land without the exec bit, so
        // the first prepare records a probe failure.
        let result = manager.prepare(
            &config(),
            &PrepareOptions {
                archive_url: Some(url.to_owned()),
                ..PrepareOptions::default()
            },
        );
        // Probe fails on non-executable prebuilt scripts → failed record.
        assert!(matches!(result, Err(Error::Probe { .. })));
        let records = manager.list(Some("ahc999")).expect("list");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].status, "failed");
        assert_eq!(records[0].failure.as_deref(), Some("probe"));

        // Mark extracted binaries executable and re-prepare: the same
        // archive content yields the same id → upsert to ready. Existing
        // files keep their mode across re-extraction (File::create does
        // not reset permissions).
        let install = dir
            .path()
            .read_dir()
            .expect("read_dir")
            .next()
            .expect("one install dir")
            .expect("dir entry")
            .path();
        for name in ["gen", "tester", "vis"] {
            let bin = install
                .join("src")
                .join("tools")
                .join("target")
                .join("release")
                .join(name);
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let prepared = manager
            .prepare(
                &config(),
                &PrepareOptions {
                    archive_url: Some(url.to_owned()),
                    ..PrepareOptions::default()
                },
            )
            .expect("prepare");

        assert_eq!(prepared.toolset.problem.task(), "ahc999_a");
        assert_eq!(prepared.toolset.protocol, ToolProtocol::Interactive);
        assert!(prepared.toolset.tools.contains(&ToolKind::Tester));
        assert_eq!(prepared.toolset.archive_sha256.len(), 64);
        assert!(prepared.toolset.seeds_version.is_some());
        assert!(prepared.probe.iter().all(|p| p.ok));
        assert_eq!(prepared.binaries.len(), 3);

        let records = manager.list(Some("ahc999")).expect("list");
        assert_eq!(records.len(), 1, "same archive id upserts");
        let record = &records[0];
        assert_eq!(record.status, "ready");
        assert_eq!(record.archive_sha256, prepared.toolset.archive_sha256);
        assert_eq!(record.source_url, url);
        assert!(record.fetched_at.is_some());
        assert!(record.install_root.is_some());
        assert!(
            store
                .cache()
                .get(&format!("toolsets/{}", prepared.toolset.id))
                .expect("cache")
                .is_some()
        );
        assert!(
            store
                .file_refs()
                .list()
                .expect("refs")
                .iter()
                .any(|r| r.kind == "toolset-archive")
        );
    }

    #[cfg(unix)]
    #[test]
    fn prepare_records_hash_mismatch() {
        let archive = fixture_archive();
        let url = "https://img.atcoder.jp/ahc999/x.zip";
        let mut fetcher = MapFetcher {
            entries: std::collections::HashMap::new(),
        };
        fetcher.entries.insert(url.to_owned(), archive);

        let mut store = Store::open_in_memory().expect("store");
        store.migrate().expect("migrate");
        let dir = tempfile::tempdir().expect("tempdir");
        let manager = ToolsetManager::new(&store, &fetcher, dir.path());

        let err = manager
            .prepare(
                &config(),
                &PrepareOptions {
                    archive_url: Some(url.to_owned()),
                    expected_sha256: Some("00".repeat(32)),
                    ..PrepareOptions::default()
                },
            )
            .expect_err("must fail");
        assert!(matches!(err, Error::HashMismatch { .. }));
        let records = manager.list(Some("ahc999")).expect("list");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].status, "failed");
        assert_eq!(records[0].failure.as_deref(), Some("hash_mismatch"));
    }

    #[cfg(unix)]
    #[test]
    fn prepare_discovers_archive_from_task_page() {
        let archive = fixture_archive();
        let page_url = acquire::task_page_url("ahc999", "ahc999_a");
        let zip_url = "https://img.atcoder.jp/ahc999/x.zip";
        let mut fetcher = MapFetcher {
            entries: std::collections::HashMap::new(),
        };
        fetcher.entries.insert(
            page_url.clone(),
            format!(r#"<a href="{zip_url}">tools</a>"#).into_bytes(),
        );
        fetcher.entries.insert(zip_url.to_owned(), archive);

        let mut store = Store::open_in_memory().expect("store");
        store.migrate().expect("migrate");
        let dir = tempfile::tempdir().expect("tempdir");
        let manager = ToolsetManager::new(&store, &fetcher, dir.path());

        // Without exec bits the probe fails, but discovery itself is what
        // this test covers: the failure record must show we got past
        // fetching to the probe stage.
        let err = manager
            .prepare(&config(), &PrepareOptions::default())
            .expect_err("probe fails on fixture permissions");
        assert!(matches!(err, Error::Probe { .. }));
        let records = manager.list(Some("ahc999")).expect("list");
        assert_eq!(records[0].failure.as_deref(), Some("probe"));
    }

    /// Real task pages can link non-tool archives before the tools zip
    /// (ahc001's `seeds.zip` system-test seeds, verified in
    /// docs/verification/ahc-real-archive.md). Discovery must try each
    /// candidate until one extracts as a tools layout.
    #[cfg(unix)]
    #[test]
    fn prepare_skips_non_tool_archive_candidates() {
        let seeds_zip = make_zip(&[("seeds.txt", b"1\n2\n3\n")]);
        let tools_zip = fixture_archive();
        let page_url = acquire::task_page_url("ahc999", "ahc999_a");
        let seeds_url = "https://img.atcoder.jp/ahc999/seeds.zip";
        let tools_url = "https://img.atcoder.jp/ahc999/tools.zip";
        let mut fetcher = MapFetcher {
            entries: std::collections::HashMap::new(),
        };
        // Page order matters: the non-tool archive comes first.
        fetcher.entries.insert(
            page_url.clone(),
            format!(r#"<a href="{seeds_url}">seeds</a><a href="{tools_url}">tools</a>"#)
                .into_bytes(),
        );
        fetcher.entries.insert(seeds_url.to_owned(), seeds_zip);
        fetcher.entries.insert(tools_url.to_owned(), tools_zip);

        let mut store = Store::open_in_memory().expect("store");
        store.migrate().expect("migrate");
        let dir = tempfile::tempdir().expect("tempdir");
        let manager = ToolsetManager::new(&store, &fetcher, dir.path());

        // The seeds.zip candidate fails layout detection; the tools.zip
        // candidate is then tried and reaches the probe stage (fixture
        // binaries lack exec bits).
        let err = manager
            .prepare(&config(), &PrepareOptions::default())
            .expect_err("probe fails on fixture permissions");
        assert!(matches!(err, Error::Probe { .. }));

        let records = manager.list(Some("ahc999")).expect("list");
        assert_eq!(records.len(), 2, "one failed row per candidate");
        assert!(
            records
                .iter()
                .any(|r| r.failure.as_deref() == Some("unrecognized_layout"))
        );
        assert!(
            records
                .iter()
                .any(|r| r.failure.as_deref() == Some("probe"))
        );
    }
}
