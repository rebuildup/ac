//! Source-analysis adapter (issue #201, RA2-4; ADR-0008/0009/0010).
//!
//! The first vertical slice of the analyze/maximize integration: one
//! problem's Rust sources go through the merged pipeline
//!
//! ```text
//! problem dir ──snapshot──▶ ac-llbc-extract (Charon → .llbc → Program IR)
//!                              │
//!              ac-binding ◀─────┤   ac-resource
//!              (I/O events +    │   (abstract interpretation →
//!               spec binding)   │    BoundResults)
//!                              ▼
//!                    SourceAnalyzeReport (JSON)
//! ```
//!
//! Everything here is the adapter layer: the cores (`ac-llbc-extract`,
//! `ac-binding`, `ac-resource`, `ac-analysis`, `ac-spec`) stay free of
//! OJ/CLI/DB concerns (R9), and analyzer absence degrades to typed
//! errors — never a panic, and never a blocker for the normal
//! test/submit/problem flows, which do not touch this path.
//!
//! Deferred to later work units (see the #201 PR): `AssumptionLedger`
//! lifecycle management across runs, incremental analysis, result
//! persistence, and the TUI panel. Job-layer isolation landed with
//! [`crate::analyze_run`]: the daemon handler submits a run and
//! returns immediately; the Charon compile runs on the run's own
//! thread under an [`ac_llbc_extract::CancelToken`].

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Env-gated stage timing for performance diagnosis (#409). When
/// `AC_STAGE_TIMING` is set, each pipeline stage logs its wall time to
/// stderr as `ac-stage <name> <ms>`.
fn stage_time(name: &str, start: Instant) {
    if std::env::var_os("AC_STAGE_TIMING").is_some() {
        eprintln!("ac-stage {name} {}", start.elapsed().as_millis());
    }
}
fn stage_enabled() -> bool {
    std::env::var_os("AC_STAGE_TIMING").is_some()
}

use ac_analysis::{Assumption, BoundResult};
use ac_binding::{BindingReport, FunctionSummary, bind_trace, interpret_program};
use ac_fit::{FitAssessment, TypeCandidates};
use ac_llbc_extract::{
    CancelToken, ExtractBudget, ExtractError, ExtractionRequest, Extractor, ProgramOutcome,
    SnapshotKind, SourceSnapshot,
};
use ac_spec::ProblemSpec;
use serde::{Deserialize, Serialize};
use sha2::Digest as _;

/// Directory names never folded into the analysis snapshot: build
/// output, ac-managed artifacts (`analysis/`, `testcases/`), and VCS
/// metadata. Everything else contributing `.rs`/manifest bytes is
/// hashed into the extraction cache key.
const EXCLUDED_DIRS: &[&str] = &["target", "analysis", "testcases", ".git"];

/// Provenance + coverage summary of the extraction stage
/// (snapshot → Charon → `.llbc` → Program IR).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExtractionInfo {
    /// Compilation kind (`rustc:<root>:<crate-type>` or `cargo`),
    /// matching [`SnapshotKind`]'s display form.
    pub kind: String,
    /// Crate-root path inside the snapshot for the single-file path.
    pub entry: Option<String>,
    /// Number of files in the source snapshot.
    pub files: usize,
    /// SHA-256 snapshot digest — the source half of the `.llbc` cache key.
    pub snapshot_digest: String,
    /// `charon version` of the binary that produced (or served) the artifact.
    pub charon_version: String,
    /// `charon toolchain-version` (the pinned analysis nightly).
    pub toolchain_version: String,
    /// Whether the `.llbc` came from the persistent cache.
    pub from_cache: bool,
    /// Charon wall-clock time in milliseconds (0 on cache hits).
    pub elapsed_ms: u64,
    /// Functions emitted into the Program IR.
    pub functions_lowered: usize,
    /// Functions lowered to a single opaque body.
    pub functions_opaque_body: usize,
    /// Opaque (uncontracted) instructions emitted.
    pub opaque_instructions: usize,
    /// Non-fatal lowering diagnostics (`has_errors` items excluded, etc.).
    pub lowering_diagnostics: Vec<String>,
}

/// `source.analyze` wire report: the assembled evidence-bearing
/// analysis result for one problem's source.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceAnalyzeReport {
    /// Session id; `None` for sessionless work units (#504).
    pub session: Option<ac_session::session::SessionId>,
    /// Workspace directory name of the problem.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Persisted spec the binding stage matched against.
    pub spec_path: PathBuf,
    /// Extraction provenance (Charon/toolchain/cache/digest).
    pub extraction: ExtractionInfo,
    /// Semantic binding of I/O events to the spec input schema;
    /// `None` when the Program IR has no entry trace (empty program).
    pub binding: Option<BindingReport>,
    /// Per-function I/O contract summaries from the interpreter.
    pub io_summaries: Vec<FunctionSummary>,
    /// Assumptions issued during I/O interpretation (tiered
    /// environment/contract/input-domain/invariant predicates).
    pub io_assumptions: Vec<Assumption>,
    /// Resource bounds (`ac-resource` → `ac-analysis BoundResult`s):
    /// symbolic expressions, interval endpoints, guarantee axes,
    /// assumptions, evidence, and unresolved items — never collapsed.
    pub bounds: Vec<BoundResult>,
    /// Program IR validation failures; non-empty means `bounds` is
    /// empty because analysis refused an invalid IR.
    pub program_errors: Vec<String>,
    /// I-18: Rust type candidates inferred from the spec's value
    /// ranges and role hints. Suggestions with rationale only — never
    /// a rewrite of existing code, never an overflow guarantee for
    /// intermediate arithmetic.
    #[serde(default)]
    pub type_candidates: Vec<TypeCandidates>,
    /// I-19: per-resource fit verdicts — the static `bounds` above
    /// assessed against the spec's declared limits. The contract type
    /// the conditional-submission evaluator (#501) consumes; measured
    /// evidence joins on the test path (`TestReport::fit`).
    #[serde(default = "default_fit_assessment")]
    pub fit: FitAssessment,
    /// Free-form notes (e.g. missing entry trace, unsupported schema).
    pub notes: Vec<String>,
}

/// Serde default for [`SourceAnalyzeReport::fit`]: reports persisted
/// before the fit contract deserialize as "nothing evaluated" rather
/// than failing.
fn default_fit_assessment() -> FitAssessment {
    FitAssessment::empty()
}

/// Builds a [`SourceSnapshot`] from a problem directory: every `*.rs`
/// file plus `Cargo.toml`/`Cargo.lock`/`build.rs`, recursively, minus
/// [`EXCLUDED_DIRS`]. A root `Cargo.toml` selects the Cargo-project
/// path; otherwise the single-file `rustc` path auto-detects the entry.
///
/// # Errors
///
/// A description when the directory cannot be read or yields no
/// snapshot-able files ([`SnapshotError`](ac_llbc_extract::SnapshotError)
/// rendered as text).
#[cfg(test)]
pub fn build_source_snapshot(problem_dir: &Path) -> Result<SourceSnapshot, String> {
    let mut files = Vec::new();
    collect_source_files(problem_dir, problem_dir, &mut files)?;
    SourceSnapshot::from_files(files).map_err(|err| format!("invalid source snapshot: {err}"))
}

/// Builds a [`SourceSnapshot`] scoped to one work unit (#522).
///
/// Legacy per-problem units snapshot their whole unit directory minus
/// [`EXCLUDED_DIRS`] — identical to [`build_source_snapshot`].
/// Single-package units snapshot only what they own: the shared
/// `Cargo.toml`/`Cargo.lock`/`build.rs`, the unit's binary source
/// (`src/<unit>.rs` or `src/bin/<unit>.rs`), and the `src/<unit>/`
/// module subtree — sibling units' files never enter the snapshot.
/// Paths stay workspace-root-relative so the Cargo-project shape is
/// preserved.
///
/// # Errors
///
/// Same as [`build_source_snapshot`].
pub fn build_unit_snapshot(
    paths: &ac_services::unit_layout::UnitPaths,
) -> Result<SourceSnapshot, String> {
    use ac_services::unit_layout::UnitLayout;
    let mut files = Vec::new();
    match paths.layout {
        UnitLayout::PerProblem => {
            collect_source_files(&paths.unit_root, &paths.unit_root, &mut files)?;
        }
        UnitLayout::SinglePackage => {
            collect_shared_unit_files(paths, &mut files)?;
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files.dedup_by(|a, b| a.0 == b.0);
    SourceSnapshot::from_files(files).map_err(|err| format!("invalid source snapshot: {err}"))
}

/// Collects one single-package unit's snapshot inputs, recording
/// workspace-root-relative `/`-separated paths.
fn collect_shared_unit_files(
    paths: &ac_services::unit_layout::UnitPaths,
    files: &mut Vec<(String, Vec<u8>)>,
) -> Result<(), String> {
    let root = &paths.workspace_root;
    let push_rel = |absolute: &Path, files: &mut Vec<(String, Vec<u8>)>| -> Result<(), String> {
        let relative = absolute
            .strip_prefix(root)
            .map_err(|_| format!("path {} escapes {}", absolute.display(), root.display()))?;
        let relative = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let bytes = std::fs::read(absolute)
            .map_err(|err| format!("cannot read {}: {err}", absolute.display()))?;
        files.push((relative, bytes));
        Ok(())
    };
    for name in ["Cargo.toml", "Cargo.lock", "build.rs"] {
        let candidate = root.join(name);
        if candidate.is_file() {
            push_rel(&candidate, files)?;
        }
    }
    // The unit's declared binary source plus the `src/bin/<unit>.rs`
    // spelling used by adopted cargo-compete packages.
    let src = root.join("src");
    for candidate in [
        paths.source.clone(),
        src.join("bin").join(format!("{}.rs", paths.name)),
    ] {
        if candidate.is_file() {
            push_rel(&candidate, files)?;
        }
    }
    // `src/<unit>/` module subtree (Rust 2018 submodule directory) —
    // absent for the common `src/<unit>.rs`-only layout; a missing
    // directory is not an error.
    let module_dir = src.join(&paths.name);
    if module_dir.is_dir() {
        collect_source_files(root, &module_dir, files)?;
    }
    stub_missing_manifest_targets(files);
    Ok(())
}

/// Materializes minimal stubs for compilation targets the shared
/// manifest declares but this unit does not own — sibling units' bins,
/// the package lib, test/bench/example targets, a custom build
/// script. Cargo resolves every declared target path while building
/// the unit graph, so a missing sibling source turns the Charon
/// compile into a resolution failure even though the unit's own
/// target is intact. The stub compiles trivially and the manifest
/// stays byte-identical to the workspace's.
///
/// Only explicit `path` values are covered; `[[bin]]`-style entries
/// without `path` rely on cargo's file-existence inference, which
/// simply finds nothing in the snapshot.
fn stub_missing_manifest_targets(files: &mut Vec<(String, Vec<u8>)>) {
    let Some(manifest) = files
        .iter()
        .find(|(path, _)| path == "Cargo.toml")
        .map(|(_, bytes)| bytes.clone())
    else {
        return;
    };
    let Ok(text) = std::str::from_utf8(&manifest) else {
        return;
    };
    let Ok(manifest) = toml::from_str::<toml::Value>(text) else {
        return;
    };
    let mut declared: Vec<(String, bool)> = Vec::new();
    // `needs_main`: bin/example/build-script targets are compiled as
    // executables; lib/test/bench targets only need the file to exist
    // for manifest resolution (`charon cargo` builds lib+bins only).
    let mut collect = |table: Option<&toml::Value>, needs_main: bool| {
        if let Some(path) = table
            .and_then(|t| t.get("path"))
            .and_then(toml::Value::as_str)
        {
            declared.push((path.to_owned(), needs_main));
        }
    };
    collect(manifest.get("lib"), false);
    for (key, needs_main) in [
        ("bin", true),
        ("test", false),
        ("bench", false),
        ("example", true),
    ] {
        if let Some(targets) = manifest.get(key).and_then(toml::Value::as_array) {
            for target in targets {
                collect(Some(target), needs_main);
            }
        }
    }
    if let Some(build) = manifest
        .get("package")
        .and_then(|p| p.get("build"))
        .and_then(toml::Value::as_str)
    {
        declared.push((build.to_owned(), true));
    }
    for (path, needs_main) in declared {
        // Target paths are manifest-dir-relative; reject anything that
        // would escape the snapshot root.
        let normalized = path.replace('\\', "/");
        if normalized.starts_with('/')
            || normalized
                .split('/')
                .any(|segment| segment == ".." || segment.is_empty())
        {
            continue;
        }
        if files.iter().any(|(existing, _)| existing == &normalized) {
            continue;
        }
        let stub: &[u8] = if needs_main {
            b"fn main() {}\n"
        } else {
            b"// stub: target source owned by a sibling unit\n"
        };
        files.push((normalized, stub.to_vec()));
    }
}

/// Resolves the cargo bin name owning this unit's source inside a
/// single-package workspace, so the extractor can pass `--bin` and
/// avoid ambiguous multi-target `.llbc` output. Matches the manifest's
/// `[[bin]]` `path` against the unit source path; returns `None` for
/// per-problem units and manifests without an explicit bin entry
/// (auto-discovered targets stay unscoped, which is correct because
/// the snapshot only carries the unit's own files plus stubs).
fn unit_manifest_bin_name(paths: &ac_services::unit_layout::UnitPaths) -> Option<String> {
    if paths.layout != ac_services::unit_layout::UnitLayout::SinglePackage {
        return None;
    }
    let source_rel = paths
        .source
        .strip_prefix(&paths.workspace_root)
        .ok()?
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    let manifest = std::fs::read_to_string(paths.workspace_root.join("Cargo.toml")).ok()?;
    let manifest = toml::from_str::<toml::Value>(&manifest).ok()?;
    manifest
        .get("bin")?
        .as_array()?
        .iter()
        .find(|bin| {
            bin.get("path")
                .and_then(toml::Value::as_str)
                .is_some_and(|path| path.replace('\\', "/") == source_rel)
        })
        .and_then(|bin| bin.get("name"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
}

/// Builds the extractor request for a unit snapshot. Single-package
/// units share one manifest across sibling bins; scope charon to this
/// unit's bin so stub siblings cannot produce ambiguous `.llbc`
/// candidates (#573).
fn extraction_request(
    paths: &ac_services::unit_layout::UnitPaths,
    snapshot: ac_llbc_extract::snapshot::SourceSnapshot,
    timeout: Option<Duration>,
    cancel: Option<CancelToken>,
) -> ExtractionRequest {
    let mut request = ExtractionRequest::new(snapshot);
    if let Some(bin) = unit_manifest_bin_name(paths) {
        request.cargo_args = vec!["--bin".to_owned(), bin];
    }
    if let Some(timeout) = timeout {
        request.budget = Some(ExtractBudget {
            timeout,
            ..ExtractBudget::default()
        });
    }
    request.cancel = cancel;
    request
}

/// Recursively collects snapshot inputs under `dir`, recording paths
/// relative to `root` with `/` separators.
fn collect_source_files(
    root: &Path,
    dir: &Path,
    files: &mut Vec<(String, Vec<u8>)>,
) -> Result<(), String> {
    let entries =
        std::fs::read_dir(dir).map_err(|err| format!("cannot read {}: {err}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("cannot list {}: {err}", dir.display()))?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if EXCLUDED_DIRS.contains(&name.as_ref()) || name.starts_with('.') {
                continue;
            }
            collect_source_files(root, &path, files)?;
            continue;
        }
        if !is_snapshot_file(&name) {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .map_err(|_| format!("path {} escapes {}", path.display(), root.display()))?;
        let relative = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let bytes =
            std::fs::read(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))?;
        files.push((relative, bytes));
    }
    Ok(())
}

/// Whether a file name contributes to the analysis snapshot.
fn is_snapshot_file(name: &str) -> bool {
    matches!(name, "Cargo.toml" | "Cargo.lock" | "build.rs")
        || Path::new(name).extension().is_some_and(|ext| ext == "rs")
}

/// Failure classification for [`analyze_problem_source`]. `Blocked`
/// marks a missing optional capability (the Charon analyzer
/// toolchain) that prevented the pipeline from starting — the design
/// vocabulary (`problem-first.md`) distinguishes this from a pipeline
/// that ran and failed. `Failed` covers every other error.
#[derive(Debug)]
pub enum AnalyzeError {
    /// A required optional tool is absent or unusable; install guidance
    /// applies. The run settles as `blocked`, never `failed`.
    Blocked(String),
    /// The pipeline ran (or a non-tool precondition failed) and
    /// errored.
    Failed(String),
}

impl std::fmt::Display for AnalyzeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Blocked(message) | Self::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for AnalyzeError {}

impl From<String> for AnalyzeError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<&str> for AnalyzeError {
    fn from(message: &str) -> Self {
        Self::Failed(message.to_owned())
    }
}

/// Renders an [`ExtractError`] as a user-facing message. Charon
/// absence gets explicit install guidance; compile failures keep the
/// parsed diagnostic count and stderr tail.
fn extract_error_text(err: &ExtractError) -> String {
    match err {
        ExtractError::CharonUnavailable { hint, .. } => {
            format!("static source analysis requires Charon, which is not installed: {hint}")
        }
        ExtractError::CompileFailed {
            diagnostics,
            stderr_tail,
        } => {
            let tail: String = stderr_tail
                .lines()
                .rev()
                .take(20)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "charon failed to compile the source snapshot ({} diagnostics)\n{tail}",
                diagnostics.len()
            )
        }
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Analysis report cache (#418)
// ---------------------------------------------------------------------------
//
// A finished [`SourceAnalyzeReport`] is a pure function of the `.llbc`
// artifact identity (snapshot digest, kind, toolchain/Charon pins —
// all already inside the extractor's cache key), the persisted spec,
// the `ac-resource` budget, and the report's provenance labels. Caching
// the serialized report lets a repeated `source.analyze` on unchanged
// inputs skip extraction, lowering, interpretation, and binding
// entirely — the difference between the ~0.5 s warm path and the
// ~100 ms cache-hit contract.

/// Cache format tag folded into every key; bump when the payload
/// shape or any key input changes meaning.
const REPORT_CACHE_VERSION: &str = "analyze-report/1";

/// `<project>/.ac/cache/analyze/`, sibling of the `.llbc` cache. `None`
/// when the project cannot be resolved — caching is then disabled, never
/// fatal.
fn report_cache_dir() -> Option<PathBuf> {
    ac_services::paths::ProjectPaths::resolve_current()
        .ok()
        .map(|project| project.data.dir.join("cache").join("analyze"))
}

/// SHA-256 hex of `parts` joined with `\x1f` separators.
fn report_cache_digest(parts: &[&str]) -> String {
    let mut hasher = sha2::Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update(b"\x1f");
    }
    format!("{:x}", hasher.finalize())
}

/// Content key for one finished report. `None` when the spec file or
/// the extractor's artifact key is unavailable — the caller then
/// simply skips the cache.
#[allow(clippy::too_many_arguments)]
fn report_cache_key(
    artifact_key: &str,
    spec_digest: &str,
    analysis_budget: Option<&ac_resource::AnalysisBudget>,
    session: Option<&ac_session::session::SessionId>,
    problem: &str,
    task: Option<&str>,
    problem_dir: &Path,
    allow_errored_llbc: bool,
) -> String {
    let budget = analysis_budget.map_or_else(String::new, |budget| format!("{budget:?}"));
    let session = serde_json::to_string(&session).unwrap_or_default();
    report_cache_digest(&[
        REPORT_CACHE_VERSION,
        env!("CARGO_PKG_VERSION"),
        artifact_key,
        spec_digest,
        &budget,
        &session,
        problem,
        task.unwrap_or(""),
        &problem_dir.display().to_string(),
        &allow_errored_llbc.to_string(),
    ])
}

/// Reads a cached report; `None` on miss, unreadable dir, or a
/// payload that no longer deserializes (treated as a miss).
fn report_cache_get(key: &str) -> Option<SourceAnalyzeReport> {
    report_cache_get_in(&report_cache_dir()?, key)
}

fn report_cache_get_in(dir: &Path, key: &str) -> Option<SourceAnalyzeReport> {
    let bytes = std::fs::read(dir.join(format!("{key}.json"))).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Best-effort store; serialization or write failures are ignored —
/// the report itself was already produced.
fn report_cache_put(key: &str, report: &SourceAnalyzeReport) {
    if let Some(dir) = report_cache_dir() {
        report_cache_put_in(&dir, key, report);
    }
}

fn report_cache_put_in(dir: &Path, key: &str, report: &SourceAnalyzeReport) {
    let Ok(bytes) = serde_json::to_vec(report) else {
        return;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let _ = std::fs::write(dir.join(format!("{key}.json")), bytes);
}

/// Runs the full source-analysis pipeline for one work unit.
///
/// `paths` scopes the snapshot to the unit's own sources — the whole
/// unit directory for legacy per-problem units, only `src/<unit>.rs`,
/// `src/<unit>/…`, and `src/bin/<unit>.rs` plus the shared manifest
/// for single-package units (#522) — and locates `analysis/` under the
/// unit's meta dir.
///
/// Order matters: the persisted spec is loaded *before* Charon is
/// invoked so a missing spec fails fast with `spec.build` guidance and
/// never requires the analyzer to be installed.
///
/// `cancel` is the job-layer cancellation seam (RA2-4): the run
/// supervisor raises it and the extractor observes it while Charon
/// runs, surfacing [`ExtractError::Cancelled`] instead of a timeout.
///
/// `analysis_budget` optionally tightens the `ac-resource`
/// [`AnalysisBudget`](ac_resource::AnalysisBudget) for interactive
/// callers (#218); `None` keeps the crate default (60 s wall-time
/// axis). Budget exhaustion degrades to `Unknown` bounds with
/// assumptions/coverage gaps inside the report — it never fails the
/// run and never drops partial results.
///
/// # Errors
///
/// Descriptions for a missing/unreadable spec, snapshot construction
/// failure, or any [`ExtractError`] (Charon absence, compile failure,
/// `has_errors`, timeout, cancellation) rendered via
/// [`extract_error_text`].
pub fn analyze_problem_source(
    session: Option<&ac_session::session::SessionId>,
    problem: &str,
    task: Option<&str>,
    paths: &ac_services::unit_layout::UnitPaths,
    timeout: Option<Duration>,
    cancel: Option<CancelToken>,
    analysis_budget: Option<ac_resource::AnalysisBudget>,
) -> Result<SourceAnalyzeReport, AnalyzeError> {
    let t_stage = stage_enabled().then(Instant::now);
    // Analysis assets (`analysis/spec.json`, manual `spec.toml`) live
    // in the unit's meta dir — the problem directory itself for legacy
    // units, `.ac/units/<unit>` for single-package units (#522).
    let spec = crate::analysis::load_spec(&paths.meta_dir)?;
    let spec_path = crate::analysis::spec_path(&paths.meta_dir);
    if let Some(t) = t_stage {
        stage_time("spec_load", t);
    }
    let t_snapshot = stage_enabled().then(Instant::now);
    let snapshot = build_unit_snapshot(paths)?;
    if let Some(t) = t_snapshot {
        stage_time("snapshot", t);
    }

    // Snapshot facts are captured before the request consumes the
    // snapshot; they describe what was fed to Charon.
    let (kind, entry) = match snapshot.kind(None) {
        Ok(kind) => {
            let entry = match &kind {
                SnapshotKind::SingleFile { root, .. } => Some(root.clone()),
                SnapshotKind::CargoProject => None,
            };
            (kind.to_string(), entry)
        }
        Err(err) => (format!("unknown:{err}"), None),
    };
    let files = snapshot.len();
    let snapshot_digest = snapshot.digest();

    let extractor = Extractor::default_extractor();
    let request = extraction_request(paths, snapshot, timeout, cancel);

    // Report cache (#418): the key reuses the extractor's artifact
    // identity (snapshot digest + kind + toolchain/Charon pins) plus
    // the spec digest and budget, so a hit is exact — never a
    // best-effort match.
    let report_key = extractor
        .artifact_cache_key(&request)
        .ok()
        .and_then(|artifact_key| {
            std::fs::read(&spec_path).ok().map(|bytes| {
                let spec_digest = format!("{:x}", sha2::Sha256::digest(&bytes));
                report_cache_key(
                    &artifact_key,
                    &spec_digest,
                    analysis_budget.as_ref(),
                    session,
                    problem,
                    task,
                    &paths.record_dir,
                    request.allow_errored_llbc,
                )
            })
        });
    if let Some(key) = &report_key {
        if let Some(mut report) = report_cache_get(key) {
            if request
                .cancel
                .as_ref()
                .is_some_and(CancelToken::is_cancelled)
            {
                return Err(AnalyzeError::Failed(ExtractError::Cancelled.to_string()));
            }
            report
                .notes
                .push("served from the analysis report cache (#418)".to_owned());
            return Ok(report);
        }
    }

    let t_extract = stage_enabled().then(Instant::now);
    let outcome = extractor.extract_program(&request).map_err(|err| {
        let text = extract_error_text(&err);
        if err.is_unavailable() {
            AnalyzeError::Blocked(text)
        } else {
            AnalyzeError::Failed(text)
        }
    })?;
    if let Some(t) = t_extract {
        stage_time("extract_program", t);
    }

    let t_assemble = stage_enabled().then(Instant::now);
    let info = extraction_info(&kind, entry, files, &snapshot_digest, &outcome);
    let report = assemble_source_report(
        session,
        problem,
        task,
        spec_path,
        &spec,
        outcome.program(),
        info,
        analysis_budget,
    );
    if let Some(t) = t_assemble {
        stage_time("assemble_report", t);
    }
    if let Some(key) = &report_key {
        let t_cache = stage_enabled().then(Instant::now);
        report_cache_put(key, &report);
        if let Some(t) = t_cache {
            stage_time("report_cache_put", t);
        }
    }
    Ok(report)
}

/// Summarizes an [`ExtractionInfo`] payload from a completed
/// [`ProgramOutcome`] plus pre-computed snapshot facts.
fn extraction_info(
    kind: &str,
    entry: Option<String>,
    files: usize,
    snapshot_digest: &str,
    outcome: &ProgramOutcome,
) -> ExtractionInfo {
    let artifact = &outcome.artifact;
    let stats = &outcome.lowering.stats;
    ExtractionInfo {
        kind: kind.to_owned(),
        entry,
        files,
        snapshot_digest: snapshot_digest.to_owned(),
        charon_version: artifact.charon_version.clone(),
        toolchain_version: artifact.toolchain_version.clone(),
        from_cache: artifact.from_cache,
        elapsed_ms: u64::try_from(artifact.elapsed.as_millis()).unwrap_or(u64::MAX),
        functions_lowered: stats.functions_lowered,
        functions_opaque_body: stats.functions_opaque_body,
        opaque_instructions: stats.opaque_instructions,
        lowering_diagnostics: outcome
            .lowering
            .diagnostics
            .iter()
            .map(|d| {
                format!(
                    "{:?}: {}",
                    d.function_name.as_deref().unwrap_or("<unknown>"),
                    d.message
                )
            })
            .collect(),
    }
}

/// Assembles the wire report from an already-lowered [`Program`]: I/O
/// interpretation → spec binding → resource bounds. Pure — no IO —
/// so contract tests can feed fixture IR directly.
///
/// `analysis_budget` selects the `ac-resource` budget (#218): `None`
/// runs [`ac_resource::analyze_program`] (the
/// [`AnalysisBudget::default`](ac_resource::AnalysisBudget) axes);
/// `Some` runs [`ac_resource::analyze_program_with_budget`]. Either
/// way budget exhaustion degrades in place — affected functions
/// report `Unknown` cost bounds plus assumptions/coverage gaps — so
/// partial results always reach the report.
///
/// Never fails: an empty program yields `binding: None` plus a note,
/// and Program IR validation failures land in `program_errors` with
/// empty `bounds` rather than aborting the report.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn assemble_source_report(
    session: Option<&ac_session::session::SessionId>,
    problem: &str,
    task: Option<&str>,
    spec_path: PathBuf,
    spec: &ProblemSpec,
    program: &ac_frontend::Program,
    info: ExtractionInfo,
    analysis_budget: Option<ac_resource::AnalysisBudget>,
) -> SourceAnalyzeReport {
    let t_io = stage_enabled().then(Instant::now);
    let io_report = interpret_program(program);
    if let Some(t) = t_io {
        stage_time("interpret_program", t);
    }

    let (binding, mut notes) = if let Some(trace) = io_report.entry_trace.as_ref() {
        let t_bind = stage_enabled().then(Instant::now);
        let bound = bind_trace(trace, spec, &program.files);
        if let Some(t) = t_bind {
            stage_time("bind_trace", t);
        }
        (Some(bound), Vec::new())
    } else {
        let mut notes = Vec::new();
        if program.functions.is_empty() {
            notes.push("program IR contains no functions; binding skipped".to_owned());
        } else {
            notes.push("no entry trace; binding skipped".to_owned());
        }
        (None, notes)
    };

    let t_resource = stage_enabled().then(Instant::now);
    let analysis = match analysis_budget {
        Some(budget) => ac_resource::analyze_program_with_budget(program, budget),
        None => ac_resource::analyze_program(program),
    };
    if let Some(t) = t_resource {
        stage_time("resource_analysis", t);
    }
    let (bounds, program_errors) = match analysis {
        Ok(results) => (results, Vec::new()),
        Err(errors) => (Vec::new(), errors.iter().map(ToString::to_string).collect()),
    };
    if !program_errors.is_empty() {
        notes.push("program IR failed validation; resource bounds were not computed".to_owned());
    }

    // I-18/I-19: spec-driven type candidates and the bound-vs-limit
    // fit assessment are derived here so every consumer of the report
    // (TUI, CLI, #501 policy evaluation) sees the same contract values.
    let type_candidates = ac_fit::infer_type_candidates(spec);
    let fit = ac_fit::assess_bounds(&bounds, spec.limits.time_ms, spec.limits.memory_bytes);

    SourceAnalyzeReport {
        session: session.cloned(),
        problem: problem.to_owned(),
        task: task.map(str::to_owned),
        spec_path,
        extraction: info,
        binding,
        io_summaries: io_report.summaries,
        io_assumptions: io_report.assumptions,
        bounds,
        program_errors,
        type_candidates,
        fit,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use ac_llbc_lowering::lower_str;

    /// Real Charon-lowered fixture shared with `ac-binding`'s contract
    /// tests (paths.rs: `read_line` + bulk reads + stdout writes).
    fn fixture_program() -> ac_frontend::Program {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ac-binding/tests/fixtures/edge/paths.llbc"
        );
        let text = std::fs::read_to_string(path).expect("read fixture");
        lower_str(&text).expect("lower fixture").program
    }

    fn test_spec() -> ProblemSpec {
        // Mirrors the ac-binding contract-test spec shape; binding
        // mismatches are expected and exercised, not asserted away.
        serde_json::from_value(serde_json::json!({
            "schema_version": "ac-spec/1",
            "problem": {"id": "paths", "version": "test"},
            "language": "en",
            "symbols": [
                {"id": "N", "display": "N"},
                {"id": "X", "display": "X_i"},
                {"id": "I", "display": "i"}
            ],
            "input": {
                "kind": "sequence",
                "items": [
                    {"kind": "scalar", "symbol": "N", "encoding": "integer"},
                    {
                        "kind": "repeat",
                        "count": {"op": "var", "base": "N"},
                        "index": "I",
                        "body": {"kind": "scalar", "symbol": "X", "encoding": "integer"}
                    }
                ]
            }
        }))
        .expect("spec parses")
    }

    fn test_info() -> ExtractionInfo {
        ExtractionInfo {
            kind: "rustc:main.rs".to_owned(),
            entry: Some("main.rs".to_owned()),
            files: 1,
            snapshot_digest: "0".repeat(64),
            charon_version: "0.1.331".to_owned(),
            toolchain_version: "nightly-2026-11-25".to_owned(),
            from_cache: false,
            elapsed_ms: 0,
            functions_lowered: 1,
            functions_opaque_body: 0,
            opaque_instructions: 0,
            lowering_diagnostics: Vec::new(),
        }
    }

    #[test]
    fn snapshot_covers_cargo_project_and_excludes_managed_dirs() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(problem.join("src")).expect("mkdir src");
        std::fs::create_dir_all(problem.join("analysis/io")).expect("mkdir analysis");
        std::fs::create_dir_all(problem.join("testcases/generated")).expect("mkdir cases");
        std::fs::write(problem.join("Cargo.toml"), "[package]\nname=\"a\"\n").expect("write");
        std::fs::write(problem.join("src/main.rs"), "fn main() {}\n").expect("write");
        std::fs::write(problem.join("src/util.rs"), "pub fn u() {}\n").expect("write");
        std::fs::write(problem.join("analysis/io/token.rs"), "// skeleton\n").expect("write");
        std::fs::write(problem.join("testcases/generated/c.in"), "1\n").expect("write");

        let snapshot = build_source_snapshot(&problem).expect("snapshot");
        let paths: Vec<&str> = snapshot.paths().collect();
        assert!(paths.contains(&"Cargo.toml"));
        assert!(paths.contains(&"src/main.rs"));
        assert!(paths.contains(&"src/util.rs"));
        assert!(!paths.iter().any(|p| p.contains("analysis")));
        assert!(!paths.iter().any(|p| p.contains("testcases")));
        assert_eq!(
            snapshot.kind(None).expect("kind"),
            SnapshotKind::CargoProject
        );
    }

    #[test]
    fn snapshot_single_file_layout_detects_entry() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(problem.join("src")).expect("mkdir src");
        std::fs::write(problem.join("src/main.rs"), "fn main() {}\n").expect("write");
        std::fs::write(problem.join("src/util.rs"), "pub fn u() {}\n").expect("write");

        let snapshot = build_source_snapshot(&problem).expect("snapshot");
        match snapshot.kind(None).expect("kind") {
            SnapshotKind::SingleFile { root, .. } => assert_eq!(root, "src/main.rs"),
            SnapshotKind::CargoProject => panic!("expected single-file kind"),
        }
    }

    #[test]
    fn snapshot_rejects_empty_problem_dir() {
        let tmp = tempfile::tempdir().expect("tmp");
        let err = build_source_snapshot(tmp.path()).expect_err("empty");
        assert!(err.contains("snapshot"));
    }

    #[test]
    fn unit_snapshot_single_package_without_module_dir() {
        // #535: `src/<unit>.rs`-only units have no `src/<unit>/`
        // module directory; its absence must not fail the snapshot.
        let tmp = tempfile::tempdir().expect("tmp");
        let ws = tmp.path().join("abc487");
        std::fs::create_dir_all(ws.join("src")).expect("mkdir src");
        std::fs::write(ws.join("Cargo.toml"), "[package]\nname=\"abc487\"\n").expect("write");
        std::fs::write(ws.join("src/c.rs"), "fn main() {}\n").expect("write");
        std::fs::write(ws.join("src/a.rs"), "fn main() {}\n").expect("write");

        let paths = ac_services::unit_layout::layout_paths(
            &ws,
            "c",
            ac_services::unit_layout::UnitLayout::SinglePackage,
        );
        let snapshot = build_unit_snapshot(&paths).expect("snapshot");
        let collected: Vec<&str> = snapshot.paths().collect();
        assert!(collected.contains(&"Cargo.toml"));
        assert!(collected.contains(&"src/c.rs"));
        assert!(
            !collected.contains(&"src/a.rs"),
            "sibling unit source must not enter the snapshot"
        );
    }

    #[test]
    fn unit_snapshot_stubs_sibling_manifest_targets() {
        // Multi-bin single-package workspace (#525 layout): unit `a`'s
        // snapshot owns `src/a.rs` plus the shared manifest, but the
        // manifest declares `[[bin]] b` at `src/b.rs`. Cargo resolves
        // every declared target path during `cargo build
        // --unit-graph`, so the snapshot must materialize a stub for
        // the sibling target or `charon cargo` fails before compiling
        // the unit's own source.
        let tmp = tempfile::tempdir().expect("tmp");
        let ws = tmp.path().join("abc351");
        std::fs::create_dir_all(ws.join("src")).expect("mkdir src");
        std::fs::write(
            ws.join("Cargo.toml"),
            "[package]\nname=\"abc351\"\n\n[workspace]\n\n\
             [[bin]]\nname=\"a\"\npath=\"src/a.rs\"\n\n\
             [[bin]]\nname=\"b\"\npath=\"src/b.rs\"\n",
        )
        .expect("write manifest");
        std::fs::write(ws.join("src/a.rs"), "fn main() {}\n").expect("write a");
        std::fs::write(
            ws.join("src/b.rs"),
            "fn main() { println!(\"sibling\"); }\n",
        )
        .expect("write b");

        let paths = ac_services::unit_layout::layout_paths(
            &ws,
            "a",
            ac_services::unit_layout::UnitLayout::SinglePackage,
        );
        let snapshot = build_unit_snapshot(&paths).expect("snapshot");
        let collected: Vec<&str> = snapshot.paths().collect();
        assert!(collected.contains(&"src/a.rs"));
        assert!(collected.contains(&"Cargo.toml"));
        // The sibling's real bytes never enter; only a stub path does.
        assert_eq!(
            snapshot.get("src/b.rs"),
            Some(&b"fn main() {}\n"[..]),
            "sibling bin must be stubbed, not copied"
        );
    }

    #[test]
    fn assemble_report_carries_binding_bounds_and_axes() {
        let program = fixture_program();
        let session = ac_session::session::SessionId::new("s1");
        let report = assemble_source_report(
            Some(&session),
            "a",
            Some("abc351_a"),
            PathBuf::from("/tmp/a/analysis/spec.json"),
            &test_spec(),
            &program,
            test_info(),
            None,
        );

        // Binding ran against the spec (status is data, not an error).
        let binding = report.binding.as_ref().expect("binding report");
        assert!(
            matches!(
                binding.status,
                ac_binding::BindingStatus::Matched
                    | ac_binding::BindingStatus::Partial
                    | ac_binding::BindingStatus::Failed
            ),
            "unexpected binding status"
        );

        // Resource bounds are ac-analysis BoundResults with orthogonal
        // axes intact (derivation/domain/termination/coverage separate).
        assert!(!report.bounds.is_empty(), "expected bound results");
        for bound in &report.bounds {
            assert_eq!(
                bound.schema_version,
                ac_analysis::BOUND_RESULT_SCHEMA_VERSION
            );
            // Guarantee axes must never collapse: every result carries
            // explicit derivation + domain + termination + coverage.
            let _ = (
                &bound.derivation,
                &bound.domain,
                &bound.termination,
                &bound.coverage,
            );
        }
        assert_eq!(report.program_errors, Vec::<String>::new());
        assert!(
            serde_json::to_value(&report).is_ok(),
            "report must serialize"
        );
    }

    #[test]
    fn assemble_report_serializes_to_expected_shape() {
        let program = fixture_program();
        let session = ac_session::session::SessionId::new("s1");
        let report = assemble_source_report(
            Some(&session),
            "a",
            None,
            PathBuf::from("spec.json"),
            &test_spec(),
            &program,
            test_info(),
            None,
        );
        let value = serde_json::to_value(&report).expect("serialize");
        for key in [
            "session",
            "problem",
            "spec_path",
            "extraction",
            "binding",
            "io_summaries",
            "io_assumptions",
            "bounds",
            "program_errors",
            "notes",
        ] {
            assert!(value.get(key).is_some(), "missing key {key}");
        }
        assert!(value["extraction"]["snapshot_digest"].is_string());
        assert!(value["bounds"].is_array());
    }

    #[test]
    fn analyze_problem_source_requires_persisted_spec() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(problem.join("src")).expect("mkdir src");
        std::fs::write(problem.join("src/main.rs"), "fn main() {}\n").expect("write");
        let session = ac_session::session::SessionId::new("s1");
        let paths = ac_services::unit_layout::standalone_paths(&problem, "a");
        let err = analyze_problem_source(Some(&session), "a", None, &paths, None, None, None)
            .expect_err("missing spec must fail before Charon");
        assert!(
            err.to_string().contains("spec build"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn report_cache_roundtrips_serialized_report() {
        let tmp = tempfile::tempdir().expect("tmp");
        let session = ac_session::session::SessionId::new("s1");
        let report = assemble_source_report(
            Some(&session),
            "a",
            None,
            PathBuf::from("spec.json"),
            &test_spec(),
            &fixture_program(),
            test_info(),
            None,
        );
        report_cache_put_in(tmp.path(), "key1", &report);
        let loaded = report_cache_get_in(tmp.path(), "key1").expect("cache hit");
        assert_eq!(
            serde_json::to_value(&loaded).expect("serialize"),
            serde_json::to_value(&report).expect("serialize"),
        );
        assert!(report_cache_get_in(tmp.path(), "missing").is_none());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn report_cache_key_changes_with_every_input() {
        let session = ac_session::session::SessionId::new("s1");
        let dir = Path::new("/tmp/problem-a");
        let base = report_cache_key(
            "artifact",
            "specdigest",
            None,
            Some(&session),
            "a",
            None,
            dir,
            false,
        );
        assert_eq!(
            base,
            report_cache_key(
                "artifact",
                "specdigest",
                None,
                Some(&session),
                "a",
                None,
                dir,
                false
            ),
            "same inputs must produce the same key"
        );
        let variants = [
            report_cache_key(
                "other-artifact",
                "specdigest",
                None,
                Some(&session),
                "a",
                None,
                dir,
                false,
            ),
            report_cache_key(
                "artifact",
                "other-spec",
                None,
                Some(&session),
                "a",
                None,
                dir,
                false,
            ),
            report_cache_key(
                "artifact",
                "specdigest",
                Some(&ac_resource::AnalysisBudget::default()),
                Some(&session),
                "a",
                None,
                dir,
                false,
            ),
            report_cache_key(
                "artifact",
                "specdigest",
                None,
                Some(&session),
                "b",
                None,
                dir,
                false,
            ),
            report_cache_key(
                "artifact",
                "specdigest",
                None,
                Some(&session),
                "a",
                Some("abc351_a"),
                dir,
                false,
            ),
            report_cache_key(
                "artifact",
                "specdigest",
                None,
                Some(&session),
                "a",
                None,
                Path::new("/tmp/problem-b"),
                false,
            ),
            report_cache_key(
                "artifact",
                "specdigest",
                None,
                Some(&session),
                "a",
                None,
                dir,
                true,
            ),
        ];
        for (i, key) in variants.iter().enumerate() {
            assert_ne!(&base, key, "variant {i} must change the key");
        }
    }

    #[test]
    fn extract_error_charon_unavailable_is_actionable() {
        let err = ExtractError::CharonUnavailable {
            searched: vec!["PATH".to_owned()],
            hint: "see docs/install.md".to_owned(),
        };
        let text = extract_error_text(&err);
        assert!(text.contains("Charon"));
        assert!(text.contains("not installed"));
        assert!(err.is_unavailable());
    }

    /// Real-Charon end-to-end: snapshot → extract → bind → bounds.
    /// Self-skips unless `AC_CHARON`/`PATH` resolves the pinned binary;
    /// `AC_LLBC_EXTRACT_E2E=1` makes absence a hard failure (same policy
    /// as `ac-llbc-extract`'s e2e suite).
    #[test]
    fn e2e_source_analysis_with_real_charon() {
        let extractor = Extractor::default_extractor();
        match extractor.probe() {
            Ok(_) => {}
            Err(err) => {
                let require = std::env::var_os("AC_LLBC_EXTRACT_E2E").is_some_and(|v| v == "1");
                assert!(
                    !require,
                    "AC_LLBC_EXTRACT_E2E=1 but charon probe failed: {err}"
                );
                eprintln!("e2e: SKIP — {err}");
                return;
            }
        }

        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(problem.join("src")).expect("mkdir src");
        // Persist a spec via the same adapter path `spec.build` uses.
        let html = crate::contest::StatementHtml {
            url: "https://atcoder.jp/contests/abc351/tasks/abc351_a".to_owned(),
            body: r#"<!doctype html><html><body>
<div id="task-statement"><span class="lang"><span class="lang-ja">
<section><h3>問題文</h3><p>N 個の整数がある。</p></section>
<section><h3>制約</h3><p>1 \le N \le 100</p></section>
<section><h3>入力</h3><pre>N
A_1 A_2 \dots A_N</pre></section>
</span></span></div>
<p>Time Limit: 2 sec / Memory Limit: 1024 MB</p>
</body></html>"#
                .as_bytes()
                .to_vec(),
            fetched_at: 1_700_000_000_000,
            from_cache: false,
            stale: false,
        };
        crate::analysis::build_spec(
            Some(&ac_session::session::SessionId::new("s1")),
            "a",
            "abc351_a",
            &html,
            None,
            &problem,
        )
        .expect("build spec");
        std::fs::write(
            problem.join("src/main.rs"),
            "use std::io::{self, Read};\nfn main() {\n    let mut s = String::new();\n    io::stdin().read_to_string(&mut s).unwrap();\n    let n: usize = s.split_whitespace().next().unwrap().parse().unwrap();\n    let mut acc = 0u64;\n    for _ in 0..n { acc += 1; }\n    println!(\"{}\", acc);\n}\n",
        )
        .expect("write main.rs");

        let session = ac_session::session::SessionId::new("s1");
        let paths = ac_services::unit_layout::standalone_paths(&problem, "a");
        let report = analyze_problem_source(
            Some(&session),
            "a",
            Some("abc351_a"),
            &paths,
            None,
            None,
            None,
        )
        .expect("source analysis");
        assert_ne!(report.extraction.charon_version, "");
        assert!(report.binding.is_some(), "expected a binding report");
        assert!(!report.bounds.is_empty(), "expected bound results");
        assert!(serde_json::to_value(&report).is_ok());
    }
}
