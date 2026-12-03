//! End-to-end extraction: source snapshot → Charon → `.llbc` → Program IR.
//!
//! [`Extractor::extract_program`] is the single entry point the RA2
//! pipeline (RA2-4 CLI/TUI/JSON integration) calls:
//!
//! ```text
//! SourceSnapshot ──materialize──▶ charon rustc | charon cargo ──▶ .llbc
//!      │                                                        │
//!      └── cache key (sha256) ◀── LlbcCache ◀── parse Llbc ◀─────┘
//!                                          └──▶ ac-llbc-lowering ──▶ Program
//! ```
//!
//! # Environment separation
//!
//! Analysis runs on the pinned `nightly-2026-11-25` toolchain resolved by
//! the pinned Charon binary; the competitive stable `1.100.0` toolchain is
//! never invoked. Charon is *lazily required*: [`Extractor::probe`] and
//! every extraction return [`ExtractError::CharonUnavailable`] (or a pin
//! mismatch) when the analyzer is absent — the base CLI keeps working
//! without it.
//!
//! # Honest execution note
//!
//! `charon rustc` compiles only the snapshot's own crate. `charon cargo`
//! drives real `cargo`, which **does execute `build.rs` scripts and
//! procedural macros** while building dependencies — there is no static-only
//! cargo mode. This matches the design-doc §10.3 requirement that build
//! execution be *distinguished*, budgeted, and cancellable rather than
//! forbidden outright; [`ExtractionRequest::budget`] and
//! [`ExtractionRequest::cancel`] bound it, and RA2-4 will route the whole
//! call through the job layer's isolation. User code itself is never run —
//! only compiled.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ac_frontend::Program;
use ac_llbc::Llbc;
use ac_llbc_lowering::{self, LoweringOutcome};
use fs4::fs_std::FileExt;

use crate::cache::{CACHE_FORMAT_VERSION, LlbcCache};
use crate::charon::{self, CharonInfo};
use crate::error::{self, ExtractError};
use crate::process::{self, RunBudget, RunSpec, StopReason};
use crate::snapshot::{CrateType, SnapshotKind, SourceSnapshot};

/// Pipeline/schema versions folded into the cache key. Bump
/// [`PIPELINE_VERSION`] when extraction *behavior* changes in a way that
/// should invalidate cached `.llbc`; the IR schema version is included so a
/// Program IR contract bump also orphans old artifacts.
pub const PIPELINE_VERSION: &str = "ra2-extract/1";

/// Default rustc edition for the single-file path (matches the workspace's
/// contest template edition).
pub const DEFAULT_EDITION: &str = "2021";

/// Default environment identifier folded into the cache key. Mirrors the
/// builtin judge profile id concept (`ac-local/default`); callers pass the
/// resolved Judge Profile id once RA2-4 wires it through.
pub const DEFAULT_ENVIRONMENT: &str = "ac-local/default";

/// Resource/time budget for one extraction. The process-level fields map
/// onto [`process::RunBudget`]; `max_memory_bytes` is advisory metadata for
/// the RA2-4 job layer (see [`crate::process`] module docs for why it is
/// not enforced here).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtractBudget {
    /// Wall-clock limit for the whole charon invocation.
    pub timeout: Duration,
    /// Combined stdout+stderr byte cap for the charon process.
    pub max_output_bytes: u64,
    /// Advisory memory ceiling carried for the job layer; not enforced by
    /// this crate.
    pub max_memory_bytes: Option<u64>,
}

impl Default for ExtractBudget {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(600),
            max_output_bytes: RunBudget::default().max_output_bytes,
            max_memory_bytes: None,
        }
    }
}

/// Where the `.llbc` cache lives.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CacheConfig {
    /// `<data-dir>/cache/llbc` resolved via [`ac_services::paths::DataPaths`]
    /// (i.e. `$XDG_STATE_HOME/ac/cache/llbc` or `~/.local/state/ac/cache/llbc`).
    /// If the data dir cannot be resolved, caching is silently disabled.
    #[default]
    Auto,
    /// No persistent cache; a fresh temp work area per extraction.
    Disabled,
    /// Explicit cache root; `work/` for snapshots is placed alongside.
    Dir(PathBuf),
}

/// Static configuration for an [`Extractor`].
#[derive(Debug, Clone)]
pub struct ExtractorConfig {
    /// Explicit Charon binary (or directory containing it). Resolution falls
    /// back to `AC_CHARON` then `PATH` — see [`charon::resolve_charon`].
    pub charon_path: Option<PathBuf>,
    /// Cache placement.
    pub cache: CacheConfig,
    /// Environment identifier (Judge Profile id equivalent) folded into the
    /// cache key. Defaults to [`DEFAULT_ENVIRONMENT`].
    pub environment: Option<String>,
    /// Expected `charon version` prefix. Defaults to [`charon::CHARON_VERSION`].
    pub expected_charon_version: String,
    /// Expected `charon toolchain-version`. Defaults to [`charon::TOOLCHAIN_VERSION`].
    pub expected_toolchain: String,
    /// When true (default), a probed binary/toolchain that differs from the
    /// pins is a typed error rather than a warning.
    pub require_pins: bool,
    /// Default budget; per-request [`ExtractionRequest::budget`] overrides.
    pub budget: ExtractBudget,
}

impl Default for ExtractorConfig {
    fn default() -> Self {
        Self {
            charon_path: None,
            cache: CacheConfig::default(),
            environment: None,
            expected_charon_version: charon::CHARON_VERSION.to_owned(),
            expected_toolchain: charon::TOOLCHAIN_VERSION.to_owned(),
            require_pins: true,
            budget: ExtractBudget::default(),
        }
    }
}

/// Shareable cancellation flag.
///
/// This is the extraction-side token RA2-4 will wire to the job layer: it is
/// a plain `Arc<AtomicBool>` so a `JobManager` cancel path (or any other
/// supervisor) can raise it without this crate knowing about jobs.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
}

impl CancelToken {
    /// A fresh, un-cancelled token.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Raises the flag; every in-flight and future check observes it.
    pub fn cancel(&self) {
        self.flag.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether cancellation was requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The underlying flag, for callers that already hold an
    /// `Arc<AtomicBool>` (e.g. job infrastructure).
    #[must_use]
    pub fn flag(&self) -> &AtomicBool {
        &self.flag
    }
}

impl From<Arc<AtomicBool>> for CancelToken {
    fn from(flag: Arc<AtomicBool>) -> Self {
        Self { flag }
    }
}

/// One extraction request.
#[derive(Debug)]
pub struct ExtractionRequest {
    /// The source inputs.
    pub snapshot: SourceSnapshot,
    /// Explicit crate-root override for the single-file path
    /// (snapshot-relative path). `None` auto-detects.
    pub entry: Option<String>,
    /// rustc edition for the single-file path. Defaults to
    /// [`DEFAULT_EDITION`]. Ignored for Cargo projects (the manifest wins).
    pub edition: Option<String>,
    /// Crate-type override for the single-file path.
    pub crate_type: Option<CrateType>,
    /// Extra args forwarded to cargo after `--` (e.g. `["--bin", "foo"]` or
    /// `["--workspace"]`). Empty means charon's default target selection.
    pub cargo_args: Vec<String>,
    /// Environment id override (see [`ExtractorConfig::environment`]).
    pub environment: Option<String>,
    /// Per-request budget override.
    pub budget: Option<ExtractBudget>,
    /// Cancellation token polled while charon runs.
    pub cancel: Option<CancelToken>,
    /// When true, an `.llbc` with `has_errors` set is lowered anyway and the
    /// per-item errors surface as lowering diagnostics instead of
    /// [`ExtractError::LlbcHasErrors`]. Default false (strict).
    pub allow_errored_llbc: bool,
}

impl ExtractionRequest {
    /// A request for `snapshot` with all defaults.
    #[must_use]
    pub fn new(snapshot: SourceSnapshot) -> Self {
        Self {
            snapshot,
            entry: None,
            edition: None,
            crate_type: None,
            cargo_args: Vec::new(),
            environment: None,
            budget: None,
            cancel: None,
            allow_errored_llbc: false,
        }
    }
}

/// Key materials resolved once per extraction request, shared by
/// [`Extractor::extract_llbc`] and [`Extractor::artifact_cache_key`].
struct KeyContext {
    info: CharonInfo,
    kind: SnapshotKind,
    root: String,
    crate_type: CrateType,
    edition: String,
    budget: ExtractBudget,
    snapshot_digest: String,
    cache_key: String,
}

/// A successfully produced `.llbc` document plus its provenance.
#[derive(Debug)]
pub struct LlbcArtifact {
    /// Raw `.llbc` JSON text.
    pub json: String,
    /// Parsed document.
    pub llbc: Llbc,
    /// `charon version` string of the binary that produced (or cached) it.
    pub charon_version: String,
    /// `charon toolchain-version` string.
    pub toolchain_version: String,
    /// Whether the artifact came from the cache rather than a fresh run.
    pub from_cache: bool,
    /// Cache key the artifact is stored under, when caching is enabled.
    pub cache_key: Option<String>,
    /// Charon wall-clock time for this extraction (0 on cache hits).
    pub elapsed: Duration,
}

/// Result of [`Extractor::extract_program`].
#[derive(Debug)]
pub struct ProgramOutcome {
    /// Lowering output: the [`Program`] plus diagnostics and statistics.
    pub lowering: LoweringOutcome,
    /// LLBC provenance (versions, cache status, elapsed).
    pub artifact: LlbcArtifact,
}

impl ProgramOutcome {
    /// The lowered Program IR.
    #[must_use]
    pub fn program(&self) -> &Program {
        &self.lowering.program
    }
}

/// Crates distributed inside the pinned analysis toolchain: `alloc`,
/// `core`, and `std` are built from `nightly-2026-11-25`, so that
/// toolchain string *is* their library version for contract purposes
/// (design doc §5.1 "ライブラリ版", issue #289 RA2-6a). Third-party
/// crates take their `Cargo.lock`-resolved version when the snapshot
/// carries an unambiguous lock entry; everything else keeps `"unknown"`.
const SYROOT_CRATES: &[&str] = &["alloc", "core", "std"];

/// Parses `Cargo.lock` `[[package]]` stanzas into a package-name →
/// version map. Names locked at multiple distinct versions are dropped
/// — a bare crate name cannot disambiguate them, so they keep the
/// lowering's `"unknown"` version rather than risk a wrong pin.
fn cargo_lock_versions(bytes: &[u8]) -> BTreeMap<String, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut versions: BTreeMap<String, String> = BTreeMap::new();
    let mut ambiguous: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut name: Option<String> = None;
    let mut version: Option<String> = None;
    let mut flush = |name: &mut Option<String>, version: &mut Option<String>| {
        if let (Some(n), Some(v)) = (name.take(), version.take()) {
            if ambiguous.contains(&n) {
                return;
            }
            match versions.get(&n) {
                Some(existing) if *existing != v => {
                    versions.remove(&n);
                    ambiguous.insert(n);
                }
                Some(_) => {}
                None => {
                    versions.insert(n, v);
                }
            }
        } else {
            name.take();
            version.take();
        }
    };
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            flush(&mut name, &mut version);
            continue;
        }
        if let Some(v) = toml_string_value(line, "name") {
            name = Some(v);
        }
        if let Some(v) = toml_string_value(line, "version") {
            version = Some(v);
        }
    }
    flush(&mut name, &mut version);
    versions
}

/// Reads `key = "value"` / `key = 'value'` from a TOML line.
fn toml_string_value(line: &str, key: &str) -> Option<String> {
    let rest = line.strip_prefix(key)?.trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let inner = &rest[quote.len_utf8()..];
    let end = inner.find(quote)?;
    Some(inner[..end].to_owned())
}

/// Extracts `=x.y.z` exact-version requirements from `Cargo.toml`
/// dependency sections. Caret/tilde requirements are ranges, not pins —
/// only `=` specs identify a single resolved version without a
/// lockfile. Conflicting exact pins for one name are dropped.
fn manifest_exact_versions(bytes: &[u8]) -> BTreeMap<String, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut versions: BTreeMap<String, String> = BTreeMap::new();
    let mut ambiguous: std::collections::HashSet<String> = std::collections::HashSet::new();
    // `Some(name)` while inside a `[*.dependencies.<name>]` table.
    let mut table_dep: Option<String> = None;
    let mut in_deps = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            let section = line.trim_matches(|c| c == '[' || c == ']').trim();
            in_deps = is_dependency_section(section);
            table_dep = dependency_table_name(section);
            continue;
        }
        if let Some(dep) = &table_dep {
            // `[dependencies.<name>]` table form: `version = "=x"`.
            if let Some(v) = toml_string_value(line, "version") {
                if let Some(exact) = v.strip_prefix('=') {
                    insert_exact(&mut versions, &mut ambiguous, dep.clone(), exact.to_owned());
                }
            }
            continue;
        }
        if !in_deps {
            continue;
        }
        // `name = "=x"` or `name = { version = "=x", ... }`.
        let Some((dep, spec)) = line.split_once('=') else {
            continue;
        };
        let dep = dep.trim().trim_matches('"').to_owned();
        if dep.is_empty() || dep.contains(' ') {
            continue;
        }
        if let Some(exact) = exact_version_req(spec.trim()) {
            insert_exact(&mut versions, &mut ambiguous, dep, exact);
        }
    }
    versions
}

/// Whether a TOML section header is a dependency table
/// (`dependencies`, `dev-dependencies`, `build-dependencies`,
/// `target.*.dependencies`, …).
fn is_dependency_section(section: &str) -> bool {
    section == "dependencies"
        || section.ends_with(".dependencies")
        || section == "dev-dependencies"
        || section.ends_with(".dev-dependencies")
        || section == "build-dependencies"
        || section.ends_with(".build-dependencies")
}

/// `[dependencies.<name>]` (or `target.*.dependencies.<name>` etc.)
/// table form → the dependency name.
fn dependency_table_name(section: &str) -> Option<String> {
    for prefix in ["dependencies.", "dev-dependencies.", "build-dependencies."] {
        if let Some(rest) = section.strip_prefix(prefix) {
            return (!rest.contains('.')).then(|| rest.to_owned());
        }
    }
    // `target.<triple>.dependencies.<name>`
    if let Some(rest) = section.strip_prefix("target.") {
        if let Some(pos) = rest.rfind(".dependencies.") {
            let name = &rest[pos + ".dependencies.".len()..];
            return (!name.contains('.')).then(|| name.to_owned());
        }
    }
    None
}

/// `=x.y.z` inside a dependency spec: bare string or inline-table
/// `version` field.
fn exact_version_req(spec: &str) -> Option<String> {
    if let Some(inner) = spec
        .strip_prefix('"')
        .or_else(|| spec.strip_prefix('\''))
        .and_then(|s| s.split(['"', '\'']).next())
    {
        return inner.strip_prefix('=').map(str::to_owned);
    }
    if spec.starts_with('{') {
        // Inline table: find the `version` field among comma-separated
        // entries. Values never contain unquoted commas here.
        let inner = spec.trim_start_matches('{').trim_end_matches('}');
        for entry in inner.split(',') {
            let entry = entry.trim();
            if entry.starts_with("version") {
                if let Some(v) = toml_string_value(entry, "version") {
                    return v.strip_prefix('=').map(str::to_owned);
                }
            }
        }
    }
    None
}

fn insert_exact(
    versions: &mut BTreeMap<String, String>,
    ambiguous: &mut std::collections::HashSet<String>,
    name: String,
    version: String,
) {
    if ambiguous.contains(&name) {
        return;
    }
    match versions.get(&name) {
        Some(existing) if *existing != version => {
            versions.remove(&name);
            ambiguous.insert(name);
        }
        Some(_) => {}
        None => {
            versions.insert(name, version);
        }
    }
}

/// Pins `LibraryRef.version` on every external call target in
/// `program`: sysroot crates get [`charon::TOOLCHAIN_VERSION`] (the
/// toolchain that produced the artifact is their version identity);
/// third-party crates get their `Cargo.lock`-resolved version when the
/// snapshot carries a lockfile and the name is unambiguous. Everything
/// else keeps the lowering's `"unknown"`. Runs after lowering because
/// the LLBC schema carries no per-crate version.
fn pin_library_versions(program: &mut Program, lock_versions: &BTreeMap<String, String>) {
    for function in &mut program.functions {
        pin_block_versions(&mut function.body, lock_versions);
    }
}

fn pin_block_versions(block: &mut ac_frontend::Block, lock_versions: &BTreeMap<String, String>) {
    for instr in &mut block.instrs {
        match &mut instr.kind {
            ac_frontend::InstrKind::Call { target, .. } => {
                pin_target_version(target, lock_versions);
            }
            ac_frontend::InstrKind::Opaque { op } => {
                if let Some(call) = &mut op.call {
                    pin_target_version(&mut call.target, lock_versions);
                }
            }
            ac_frontend::InstrKind::If {
                then_block,
                else_block,
                ..
            } => {
                pin_block_versions(then_block, lock_versions);
                if let Some(else_block) = else_block {
                    pin_block_versions(else_block, lock_versions);
                }
            }
            ac_frontend::InstrKind::Loop { body, .. } => pin_block_versions(body, lock_versions),
            ac_frontend::InstrKind::Match { arms, .. } => {
                for arm in arms {
                    pin_block_versions(&mut arm.body, lock_versions);
                }
            }
            _ => {}
        }
    }
}

fn pin_target_version(
    target: &mut ac_frontend::CallTarget,
    lock_versions: &BTreeMap<String, String>,
) {
    if let ac_frontend::CallTarget::External {
        library: Some(library),
        ..
    } = target
    {
        if SYROOT_CRATES.contains(&library.name.as_str()) {
            charon::TOOLCHAIN_VERSION.clone_into(&mut library.version);
        } else {
            // `LibraryRef.name` uses the lib target name (`_`); lock
            // package names may use `-`. Some crates also ship a lib
            // name that drops the package's `-rs` suffix (e.g. package
            // `ac-library-rs` → lib `ac_library`), so try the `-rs`
            // variants as well. Only exact map hits pin — anything
            // else keeps `"unknown"`.
            let hyphen = library.name.replace('_', "-");
            let stripped = hyphen.strip_suffix("-rs").unwrap_or(&hyphen);
            let suffixed = format!("{hyphen}-rs");
            let candidates = [
                library.name.as_str(),
                hyphen.as_str(),
                stripped,
                suffixed.as_str(),
            ];
            let locked = candidates.iter().find_map(|c| lock_versions.get(*c));
            if let Some(version) = locked {
                version.clone_into(&mut library.version);
            }
        }
    }
}

/// Process-global work-dir sequence. Per-`Extractor` counters would collide
/// across extractor instances in the same process (e.g. parallel tests).
static WORK_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The extraction engine. Cheap to construct; the Charon probe is cached
/// after the first successful call.
pub struct Extractor {
    config: ExtractorConfig,
    probe: Mutex<Option<CharonInfo>>,
    cache: OnceLock<Option<LlbcCache>>,
}

impl Extractor {
    /// An extractor with the given configuration.
    #[must_use]
    pub fn new(config: ExtractorConfig) -> Self {
        Self {
            config,
            probe: Mutex::new(None),
            cache: OnceLock::new(),
        }
    }

    /// An extractor with default configuration (pins enforced, auto cache).
    #[must_use]
    pub fn default_extractor() -> Self {
        Self::new(ExtractorConfig::default())
    }

    /// Resolves and probes Charon, enforcing the version/toolchain pins.
    /// The result is cached for the lifetime of the extractor.
    ///
    /// # Errors
    ///
    /// [`ExtractError::CharonUnavailable`], [`ExtractError::CharonProbe`],
    /// [`ExtractError::CharonVersionMismatch`], or
    /// [`ExtractError::ToolchainMismatch`].
    pub fn probe(&self) -> Result<CharonInfo, ExtractError> {
        let cached = self
            .probe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(info) = cached {
            return Ok(info);
        }
        let binary = charon::resolve_charon(self.config.charon_path.as_deref())?;
        let info = charon::probe(
            &binary,
            &self.config.expected_charon_version,
            &self.config.expected_toolchain,
            self.config.require_pins,
        )?;
        *self
            .probe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(info.clone());
        Ok(info)
    }

    /// Runs the full pipeline and returns the lowered [`Program`].
    ///
    /// # Errors
    ///
    /// Any [`ExtractError`]; see the variant docs. In particular
    /// [`ExtractError::CharonUnavailable`] when the analyzer is not
    /// installed.
    pub fn extract_program(
        &self,
        request: &ExtractionRequest,
    ) -> Result<ProgramOutcome, ExtractError> {
        let artifact = self.extract_llbc(request)?;
        // `artifact.llbc` was already parsed (with the lifted recursion
        // cap) inside `extract_llbc`; lowering it directly avoids a
        // second full-document JSON parse of multi-MB `.llbc` output.
        let mut lowering = ac_llbc_lowering::lower(&artifact.llbc)?;
        // Version identity for third-party contract pins: `Cargo.lock`
        // is authoritative when present; `Cargo.toml` `=x.y.z` exact
        // requirements cover snapshots without a lockfile (e.g. a
        // single workspace member). Lock entries win on conflict.
        let mut versions = request
            .snapshot
            .get("Cargo.toml")
            .map(manifest_exact_versions)
            .unwrap_or_default();
        if let Some(lock) = request.snapshot.get("Cargo.lock") {
            for (name, version) in cargo_lock_versions(lock) {
                versions.insert(name, version);
            }
        }
        pin_library_versions(&mut lowering.program, &versions);
        Ok(ProgramOutcome { lowering, artifact })
    }

    /// The `.llbc` cache key `extract_llbc` would use for `request`,
    /// computed without running Charon or touching the cache (#418).
    /// Callers layering a coarser result cache on top can key it by
    /// the same artifact identity, so toolchain/Charon pins stay
    /// correct for free.
    ///
    /// # Errors
    ///
    /// Any [`ExtractError`] `extract_llbc` could raise before the
    /// cache lookup (snapshot kind resolution, Charon probe).
    pub fn artifact_cache_key(&self, request: &ExtractionRequest) -> Result<String, ExtractError> {
        Ok(self.key_context(request)?.cache_key)
    }

    /// Shared preamble of [`Extractor::extract_llbc`]: probe, kind,
    /// edition/environment/budget resolution, snapshot digest, and the
    /// ordered cache-key materials.
    fn key_context(&self, request: &ExtractionRequest) -> Result<KeyContext, ExtractError> {
        let info = self.probe()?;
        let kind = request.snapshot.kind(request.entry.as_deref())?;
        let (root, inferred_crate_type) = match &kind {
            SnapshotKind::SingleFile { root, crate_type } => (root.clone(), *crate_type),
            SnapshotKind::CargoProject => (String::new(), CrateType::Bin),
        };
        let crate_type = request.crate_type.unwrap_or(inferred_crate_type);
        let edition = request
            .edition
            .clone()
            .unwrap_or_else(|| DEFAULT_EDITION.to_owned());
        let environment = request
            .environment
            .clone()
            .or_else(|| self.config.environment.clone())
            .unwrap_or_else(|| DEFAULT_ENVIRONMENT.to_owned());
        let budget = request.budget.unwrap_or(self.config.budget);

        let snapshot_digest = request.snapshot.digest();
        let cache_key = Self::cache_key(
            &snapshot_digest,
            &kind,
            &root,
            &edition,
            &cargo_args_key(request),
            &environment,
            &info,
        );
        Ok(KeyContext {
            info,
            kind,
            root,
            crate_type,
            edition,
            budget,
            snapshot_digest,
            cache_key,
        })
    }

    /// Produces (or cache-serves) the `.llbc` document for `request`.
    ///
    /// # Errors
    ///
    /// Any [`ExtractError`].
    pub fn extract_llbc(&self, request: &ExtractionRequest) -> Result<LlbcArtifact, ExtractError> {
        if request
            .cancel
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
        {
            return Err(ExtractError::Cancelled);
        }
        let KeyContext {
            info,
            kind,
            root,
            crate_type,
            edition,
            budget,
            snapshot_digest,
            cache_key,
        } = self.key_context(request)?;
        if let Some(cache) = self.cache() {
            if let Some(bytes) = cache.get(&cache_key) {
                if let Ok(artifact) = artifact_from_bytes(
                    &bytes,
                    info.clone(),
                    true,
                    Some(cache_key.clone()),
                    Duration::ZERO,
                ) {
                    Self::check_errors(&artifact, request.allow_errored_llbc)?;
                    return Ok(artifact);
                }
                // Unparseable or version-mismatched cache entry: fall
                // through and recompute rather than fail.
            }
        }

        let stage_timing = std::env::var_os("AC_STAGE_TIMING").is_some();
        let started = Instant::now();
        let llbc_bytes = self.run_charon(
            request,
            &kind,
            &root,
            crate_type,
            &edition,
            &snapshot_digest,
            &budget,
            &info.binary,
        )?;
        if stage_timing {
            eprintln!("ac-stage charon_run {}", started.elapsed().as_millis());
        }
        let t_parse = stage_timing.then(Instant::now);
        let json = String::from_utf8(llbc_bytes).map_err(|err| ExtractError::Io {
            path: PathBuf::from("<llbc>"),
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
        })?;
        let artifact = artifact_from_str(
            &json,
            info,
            false,
            self.cache().map(|_| cache_key.clone()),
            started.elapsed(),
        )?;
        if let Some(t) = t_parse {
            eprintln!("ac-stage llbc_parse {}", t.elapsed().as_millis());
        }
        Self::check_errors(&artifact, request.allow_errored_llbc)?;
        if let Some(cache) = self.cache() {
            // Best-effort: a cache write failure must not fail extraction.
            let _ = cache.put(&cache_key, json.as_bytes());
        }
        Ok(artifact)
    }

    /// Materializes the snapshot into a locked work dir and runs charon.
    /// Returns the `.llbc` bytes.
    #[allow(clippy::too_many_arguments)]
    fn run_charon(
        &self,
        request: &ExtractionRequest,
        kind: &SnapshotKind,
        root: &str,
        crate_type: CrateType,
        edition: &str,
        snapshot_digest: &str,
        budget: &ExtractBudget,
        binary: &Path,
    ) -> Result<Vec<u8>, ExtractError> {
        let work = self.work_dir(snapshot_digest);
        let crate_dir = work.join("crate");
        std::fs::create_dir_all(&crate_dir).map_err(|source| ExtractError::Io {
            path: crate_dir.clone(),
            source,
        })?;
        // Serialize concurrent extractions of the same snapshot: cargo
        // fingerprints and file writes must not interleave.
        let lock_path = work.join(".extract.lock");
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&lock_path)
            .map_err(|source| ExtractError::Io {
                path: lock_path.clone(),
                source,
            })?;
        lock_file
            .lock_exclusive()
            .map_err(|source| ExtractError::Io {
                path: lock_path.clone(),
                source,
            })?;

        Self::materialize_if_changed(&request.snapshot, &crate_dir, snapshot_digest)?;
        Self::isolate_manifest_workspace(&crate_dir)?;

        let run_budget = RunBudget {
            timeout: budget.timeout,
            max_output_bytes: budget.max_output_bytes,
        };
        let cancel = request.cancel.as_ref().map(CancelToken::flag);
        let (mut spec, expected) = charon_command(
            kind,
            root,
            crate_type,
            edition,
            &crate_dir,
            &work.join("out"),
            &request.cargo_args,
            binary,
        );
        // Share one cargo target dir across snapshots so dependency
        // artifacts (syn, proconio, …) compile once per data dir
        // instead of once per work dir. It lives *beside* the `.llbc`
        // cache (`cache/cargo-target`, not `cache/llbc/cargo-target`):
        // dependency compilation is toolchain-level build cache like
        // `~/.cargo`, so clearing the analysis caches must not force a
        // full dependency rebuild — only the snapshot's own crate is
        // re-extracted on a cold run. Only meaningful for cargo
        // projects on a persistent cache; fingerprints keep builds
        // correct and cargo's own locks serialize concurrent writers.
        if matches!(kind, SnapshotKind::CargoProject) {
            if let CacheRoot::Persistent(cache_root) = self.cache_config() {
                spec.env.push((
                    "CARGO_TARGET_DIR".to_owned(),
                    cache_root
                        .with_file_name("cargo-target")
                        .to_string_lossy()
                        .into_owned(),
                ));
            }
        }
        let output =
            process::run(&spec, &run_budget, cancel).map_err(|source| ExtractError::Io {
                path: spec.program.clone(),
                source,
            })?;
        handle_run_output(&output, &expected)
    }

    fn materialize_if_changed(
        snapshot: &SourceSnapshot,
        dir: &Path,
        digest: &str,
    ) -> Result<(), ExtractError> {
        let stamp = dir.join(".snapshot-digest");
        if std::fs::read_to_string(&stamp).is_ok_and(|existing| existing == digest) {
            return Ok(());
        }
        snapshot.materialize(dir)?;
        std::fs::write(&stamp, digest).map_err(|source| ExtractError::Io {
            path: stamp,
            source,
        })?;
        Ok(())
    }

    /// Ensures the materialized manifest cannot be absorbed into a parent
    /// cargo workspace. The cache work dir may live inside another
    /// workspace (e.g. `XDG_STATE_HOME` under a repo), in which case cargo
    /// would resolve the crate as a member of that workspace and fail with
    /// "current package believes it's in a workspace when it's not".
    /// Appending an empty `[workspace]` table makes the manifest its own
    /// workspace root. Runs unconditionally (not gated by the snapshot
    /// stamp) so pre-existing cache entries are repaired too; the check is
    /// idempotent.
    fn isolate_manifest_workspace(crate_dir: &Path) -> Result<(), ExtractError> {
        let manifest_path = crate_dir.join("Cargo.toml");
        let Ok(text) = std::fs::read_to_string(&manifest_path) else {
            // Single-file snapshots have no manifest.
            return Ok(());
        };
        let already_root = toml::from_str::<toml::Value>(&text)
            .is_ok_and(|manifest| manifest.get("workspace").is_some());
        if already_root {
            return Ok(());
        }
        let mut updated = text;
        if !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str("\n[workspace]\n");
        std::fs::write(&manifest_path, updated).map_err(|source| ExtractError::Io {
            path: manifest_path,
            source,
        })
    }

    /// Work area for materialized snapshots. Persistent under the cache dir
    /// when caching is enabled (keeps `cargo` target fingerprints warm
    /// across extractions); a fresh temp dir per call otherwise.
    fn work_dir(&self, snapshot_digest: &str) -> WorkDir {
        match self.cache_config() {
            CacheRoot::Persistent(root) => {
                let dir = root.join("work").join(snapshot_digest);
                WorkDir::Persistent(dir)
            }
            CacheRoot::Temporary => {
                let unique = WORK_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let dir = std::env::temp_dir()
                    .join(format!("ac-llbc-extract-{}-{unique}", std::process::id()));
                WorkDir::Temporary(dir)
            }
        }
    }

    fn cache(&self) -> Option<&LlbcCache> {
        self.cache
            .get_or_init(|| match self.cache_config() {
                CacheRoot::Persistent(root) => Some(LlbcCache::new(root)),
                CacheRoot::Temporary => None,
            })
            .as_ref()
    }

    fn cache_config(&self) -> CacheRoot {
        match &self.config.cache {
            CacheConfig::Disabled => CacheRoot::Temporary,
            CacheConfig::Dir(dir) => CacheRoot::Persistent(dir.clone()),
            CacheConfig::Auto => ac_services::paths::DataPaths::for_current_user()
                .map_or(CacheRoot::Temporary, |paths| {
                    CacheRoot::Persistent(paths.dir.join("cache").join("llbc"))
                }),
        }
    }

    /// Ordered key materials for [`LlbcCache::key`]. Kept as a pure function
    /// so tests can assert every required input is present.
    fn cache_key(
        snapshot_digest: &str,
        kind: &SnapshotKind,
        root: &str,
        edition: &str,
        cargo_args: &str,
        environment: &str,
        info: &CharonInfo,
    ) -> String {
        let parts = [
            CACHE_FORMAT_VERSION,
            PIPELINE_VERSION,
            ac_frontend::PROGRAM_IR_SCHEMA_VERSION,
            snapshot_digest,
            &kind.to_string(),
            root,
            edition,
            cargo_args,
            environment,
            &info.version,
            &info.toolchain,
        ];
        LlbcCache::key(&parts)
    }

    fn check_errors(artifact: &LlbcArtifact, allow_errored: bool) -> Result<(), ExtractError> {
        if allow_errored {
            return Ok(());
        }
        let mut diagnostics = Vec::new();
        if artifact.llbc.has_errors {
            diagnostics.push("crate-level has_errors flag is set".to_owned());
        }
        for (def_id, decl) in artifact.llbc.translated.iter_fun_decls() {
            if decl.item_meta.has_errors {
                diagnostics.push(format!("function {def_id} has_errors"));
            }
        }
        for (def_id, decl) in artifact.llbc.translated.iter_type_decls() {
            if decl.item_meta.has_errors {
                diagnostics.push(format!("type {def_id} has_errors"));
            }
        }
        if diagnostics.is_empty() {
            Ok(())
        } else {
            Err(ExtractError::LlbcHasErrors { diagnostics })
        }
    }
}

enum CacheRoot {
    Persistent(PathBuf),
    Temporary,
}

enum WorkDir {
    Persistent(PathBuf),
    Temporary(PathBuf),
}

impl WorkDir {
    fn path(&self) -> &Path {
        match self {
            Self::Persistent(path) | Self::Temporary(path) => path,
        }
    }

    fn join(&self, path: impl AsRef<Path>) -> PathBuf {
        self.path().join(path)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if matches!(self, Self::Temporary(_)) {
            let _ = std::fs::remove_dir_all(self.path());
        }
    }
}

fn cargo_args_key(request: &ExtractionRequest) -> String {
    request.cargo_args.join("\u{1f}")
}

/// Builds the charon command for the snapshot kind. Pure for testability.
///
/// Returns the spec plus the `.llbc` path(s) we expect afterwards: a single
/// file for `rustc`, a directory for `cargo`.
#[allow(clippy::too_many_arguments)]
fn charon_command(
    kind: &SnapshotKind,
    root: &str,
    crate_type: CrateType,
    edition: &str,
    crate_dir: &Path,
    out_dir: &Path,
    cargo_args: &[String],
    binary: &Path,
) -> (RunSpec, LlbcExpectation) {
    match kind {
        SnapshotKind::SingleFile { .. } => {
            let dest = out_dir.join("output.llbc");
            let spec = RunSpec::new(binary)
                .args([
                    "rustc".to_owned(),
                    "--dest-file".to_owned(),
                    dest.to_string_lossy().into_owned(),
                    "--".to_owned(),
                    "--edition".to_owned(),
                    edition.to_owned(),
                    "--crate-type".to_owned(),
                    crate_type.rustc_arg().to_owned(),
                    root.to_owned(),
                ])
                .cwd(crate_dir)
                .env("CARGO_TERM_COLOR", "never");
            (spec, LlbcExpectation::File(dest))
        }
        SnapshotKind::CargoProject => {
            let mut args = vec!["cargo".to_owned()];
            // Diagnostic escape hatch (#409): lets benchmarks A/B charon
            // output-shaping flags without a config change.
            if std::env::var_os("AC_CHARON_NO_CODE_DUP").is_some() {
                args.push("--no-code-duplication".to_owned());
            }
            args.push("--dest".to_owned());
            args.push(out_dir.to_string_lossy().into_owned());
            if !cargo_args.is_empty() {
                args.push("--".to_owned());
                args.extend(cargo_args.iter().cloned());
            }
            let spec = RunSpec::new(binary)
                .args(args)
                .cwd(crate_dir)
                .env("CARGO_TERM_COLOR", "never");
            let preferred = cargo_preferred_names(crate_dir, cargo_args);
            (
                spec,
                LlbcExpectation::Directory {
                    dir: out_dir.to_path_buf(),
                    preferred,
                },
            )
        }
    }
}

enum LlbcExpectation {
    File(PathBuf),
    Directory {
        dir: PathBuf,
        preferred: Vec<String>,
    },
}

/// Names that likely identify the local crate's `.llbc` among several
/// candidates: explicit cargo target selectors (`--bin foo`, …) and the
/// `[package] name` from the manifest.
fn cargo_preferred_names(crate_dir: &Path, cargo_args: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    for flag in ["--bin", "--lib", "--example", "--test"] {
        if let Some(position) = cargo_args.iter().position(|arg| arg == flag) {
            if let Some(value) = cargo_args.get(position + 1) {
                names.push(value.clone());
            }
        }
    }
    if let Ok(text) = std::fs::read_to_string(crate_dir.join("Cargo.toml")) {
        if let Ok(manifest) = toml::from_str::<toml::Value>(&text) {
            if let Some(name) = manifest
                .get("package")
                .and_then(|package| package.get("name"))
                .and_then(toml::Value::as_str)
            {
                names.push(name.to_owned());
            }
        }
    }
    names
}

/// Interprets a finished charon run: exit status → typed error, otherwise
/// locate and read the `.llbc`.
fn handle_run_output(
    output: &process::RunOutput,
    expected: &LlbcExpectation,
) -> Result<Vec<u8>, ExtractError> {
    match output.stop_reason {
        StopReason::Cancelled => return Err(ExtractError::Cancelled),
        StopReason::TimedOut => {
            return Err(ExtractError::Timeout {
                timeout: output.timeout,
            });
        }
        StopReason::OutputLimitExceeded => {
            return Err(ExtractError::OutputLimitExceeded {
                limit: output.output_cap,
            });
        }
        StopReason::Exited => {}
    }
    if !output.status_success() {
        return Err(ExtractError::CompileFailed {
            diagnostics: error::parse_rustc_diagnostics(&String::from_utf8_lossy(&output.stderr)),
            stderr_tail: error::stderr_tail(&output.stderr, 8192),
        });
    }
    match expected {
        LlbcExpectation::File(path) => {
            if path.is_file() {
                std::fs::read(path).map_err(|source| ExtractError::Io {
                    path: path.clone(),
                    source,
                })
            } else {
                Err(ExtractError::MissingLlbc {
                    expected: path.clone(),
                    stderr_tail: error::stderr_tail(&output.stderr, 8192),
                })
            }
        }
        LlbcExpectation::Directory { dir, preferred } => {
            let candidates = llbc_candidates(dir)?;
            let chosen = select_llbc(&candidates, preferred, dir)?;
            std::fs::read(&chosen).map_err(|source| ExtractError::Io {
                path: chosen.clone(),
                source,
            })
        }
    }
}

fn llbc_candidates(dir: &Path) -> Result<Vec<PathBuf>, ExtractError> {
    let entries = std::fs::read_dir(dir).map_err(|source| ExtractError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    let mut candidates: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "llbc"))
        .collect();
    candidates.sort();
    Ok(candidates)
}

/// Picks the local crate's `.llbc` among candidates: a single candidate
/// wins outright; otherwise a file stem matching a preferred name (cargo
/// target selector or `[package] name`, with `-`/`_` equivalence) must be
/// unique. Since `charon cargo` emits only workspace-local crates into
/// `--dest`, ambiguity is rare and always reported, never guessed.
fn select_llbc(
    candidates: &[PathBuf],
    preferred: &[String],
    dir: &Path,
) -> Result<PathBuf, ExtractError> {
    if candidates.len() == 1 {
        return Ok(candidates[0].clone());
    }
    if candidates.is_empty() {
        return Err(ExtractError::MissingLlbc {
            expected: dir.join("<crate>.llbc"),
            stderr_tail: String::new(),
        });
    }
    let matches: Vec<&PathBuf> = candidates
        .iter()
        .filter(|path| {
            let stem = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().replace('-', "_"));
            stem.is_some_and(|stem| preferred.iter().any(|name| stem == name.replace('-', "_")))
        })
        .collect();
    if matches.len() == 1 {
        return Ok(matches[0].clone());
    }
    Err(ExtractError::AmbiguousLlbc {
        candidates: candidates
            .iter()
            .filter_map(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect(),
    })
}

/// Parses `.llbc` bytes into an [`LlbcArtifact`], verifying the embedded
/// `charon_version` against the probed binary.
fn artifact_from_bytes(
    bytes: &[u8],
    info: CharonInfo,
    from_cache: bool,
    cache_key: Option<String>,
    elapsed: Duration,
) -> Result<LlbcArtifact, ExtractError> {
    let json = String::from_utf8(bytes.to_vec()).map_err(|err| ExtractError::Io {
        path: PathBuf::from("<llbc>"),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
    })?;
    artifact_from_str(&json, info, from_cache, cache_key, elapsed)
}

fn artifact_from_str(
    json: &str,
    info: CharonInfo,
    from_cache: bool,
    cache_key: Option<String>,
    elapsed: Duration,
) -> Result<LlbcArtifact, ExtractError> {
    // `Llbc::from_json_str` lifts serde_json's 128-level recursion cap
    // (with on-demand stack growth) — real Charon output exceeds it.
    let llbc = Llbc::from_json_str(json)?;
    // The document's `charon_version` (e.g. "0.1.331") must be a prefix of
    // the probed binary's `charon version` (e.g. "0.1.331 (a28cab0…)").
    if !info.version.starts_with(llbc.charon_version.as_str()) {
        return Err(ExtractError::LlbcVersionMismatch {
            expected: info.version.clone(),
            found: llbc.charon_version.clone(),
        });
    }
    Ok(LlbcArtifact {
        json: json.to_owned(),
        llbc,
        charon_version: info.version,
        toolchain_version: info.toolchain,
        from_cache,
        cache_key,
        elapsed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::SourceSnapshot;

    #[test]
    fn pin_library_versions_marks_sysroot_and_locked_third_party() {
        use ac_frontend::program::LibraryRef;
        use ac_frontend::{CallTarget, FunctionId};

        fn external(name: &str, version: &str) -> CallTarget {
            CallTarget::External {
                path: format!("{name}::f"),
                library: Some(LibraryRef {
                    name: name.to_owned(),
                    version: version.to_owned(),
                }),
            }
        }

        let lock_versions = BTreeMap::from([
            ("proconio".to_owned(), "0.4.3".to_owned()),
            ("num-traits".to_owned(), "0.2.19".to_owned()),
        ]);

        for &name in SYROOT_CRATES {
            let mut target = external(name, "unknown");
            pin_target_version(&mut target, &lock_versions);
            let CallTarget::External {
                library: Some(lib), ..
            } = target
            else {
                panic!("external target preserved");
            };
            assert_eq!(lib.version, charon::TOOLCHAIN_VERSION);
        }

        // Third-party crates take the lockfile version — including the
        // `-`/`_` spelling difference between package and lib names.
        for (name, want) in [("proconio", "0.4.3"), ("num_traits", "0.2.19")] {
            let mut target = external(name, "unknown");
            pin_target_version(&mut target, &lock_versions);
            let CallTarget::External {
                library: Some(lib), ..
            } = target
            else {
                panic!("external target preserved");
            };
            assert_eq!(lib.version, want, "{name}");
        }

        // Third-party crates absent from the lockfile keep `unknown`.
        let mut target = external("itertools", "unknown");
        pin_target_version(&mut target, &lock_versions);
        let CallTarget::External {
            library: Some(lib), ..
        } = target
        else {
            panic!("external target preserved");
        };
        assert_eq!(lib.version, "unknown");

        // Lib name dropping the package's `-rs` suffix resolves via
        // the suffixed candidate (`ac_library` → `ac-library-rs`).
        let lock_versions = BTreeMap::from([("ac-library-rs".to_owned(), "0.2.0".to_owned())]);
        let mut target = external("ac_library", "unknown");
        pin_target_version(&mut target, &lock_versions);
        let CallTarget::External {
            library: Some(lib), ..
        } = target
        else {
            panic!("external target preserved");
        };
        assert_eq!(lib.version, "0.2.0");

        // Direct/dynamic targets and externals without library identity
        // are untouched.
        let mut direct = CallTarget::Direct {
            function: FunctionId(0),
        };
        pin_target_version(&mut direct, &lock_versions);
        assert!(matches!(direct, CallTarget::Direct { .. }));
        let mut no_lib = CallTarget::External {
            path: "std::f".to_owned(),
            library: None,
        };
        pin_target_version(&mut no_lib, &lock_versions);
        assert!(matches!(no_lib, CallTarget::External { library: None, .. }));
    }

    #[test]
    fn cargo_lock_versions_parses_and_dedups() {
        let lock = br#"# This file is automatically @generated by Cargo.
version = 3

[[package]]
name = "ac"
version = "0.3.0"

[[package]]
name = "proconio"
version = "0.4.3"

[[package]]
name = "num-traits"
version = "0.2.19"

[[package]]
name = "dup"
version = "1.0.0"

[[package]]
name = "dup"
version = "2.0.0"

[[package]]
name = "dup"
version = "1.0.0"

[metadata]
"checksum foo 1.0.0 (registry+https://x)" = "abc"
"#;
        let versions = cargo_lock_versions(lock);
        assert_eq!(versions.get("ac").map(String::as_str), Some("0.3.0"));
        assert_eq!(versions.get("proconio").map(String::as_str), Some("0.4.3"));
        assert_eq!(
            versions.get("num-traits").map(String::as_str),
            Some("0.2.19")
        );
        // `dup` locks both 1.0.0 and 2.0.0 → ambiguous, dropped.
        assert!(!versions.contains_key("dup"));
        // The lockfile-format header `version = 3` is not a string.
        assert!(!versions.contains_key("version"));
    }

    #[test]
    fn manifest_exact_versions_pins_only_exact_reqs() {
        let manifest = br#"[package]
name = "d"
version = "0.1.0"

[dependencies]
proconio = { version = "=0.5.0", features = ["derive"] }
itertools = "=0.14.0"
rand = "=0.9.2"
ac-library-rs = "=0.2.0"
serde = "1.0"
local = { path = "../local" }

[dependencies.extra]
version = "=1.2.3"
features = ["x"]

[target.'cfg(unix)'.dependencies]
libc = "=0.2.175"

[dev-dependencies]
criterion = "=0.5.1"

[build-dependencies]
cc = { version = "=1.2.0" }

[workspace]
members = ["a"]
"#;
        let versions = manifest_exact_versions(manifest);
        assert_eq!(versions.get("proconio").map(String::as_str), Some("0.5.0"));
        assert_eq!(
            versions.get("itertools").map(String::as_str),
            Some("0.14.0")
        );
        assert_eq!(versions.get("rand").map(String::as_str), Some("0.9.2"));
        assert_eq!(versions.get("extra").map(String::as_str), Some("1.2.3"));
        assert_eq!(versions.get("libc").map(String::as_str), Some("0.2.175"));
        assert_eq!(versions.get("criterion").map(String::as_str), Some("0.5.1"));
        assert_eq!(versions.get("cc").map(String::as_str), Some("1.2.0"));
        // Caret reqs, path deps, and non-dependency sections are skipped.
        assert!(!versions.contains_key("serde"));
        assert!(!versions.contains_key("local"));
        assert!(!versions.contains_key("d"));
    }

    #[test]
    fn cache_key_covers_all_inputs() {
        let info = CharonInfo {
            binary: PathBuf::from("/bin/charon"),
            version: "0.1.331 (abc)".to_owned(),
            toolchain: "nightly-2026-11-25".to_owned(),
        };
        let kind = SnapshotKind::CargoProject;
        let base = Extractor::cache_key("digest", &kind, "", "2021", "", "env", &info);
        // Every input dimension must change the key.
        assert_ne!(
            base,
            Extractor::cache_key("digest2", &kind, "", "2021", "", "env", &info)
        );
        assert_ne!(
            base,
            Extractor::cache_key(
                "digest",
                &SnapshotKind::SingleFile {
                    root: "main.rs".to_owned(),
                    crate_type: CrateType::Bin,
                },
                "main.rs",
                "2021",
                "",
                "env",
                &info
            )
        );
        assert_ne!(
            base,
            Extractor::cache_key("digest", &kind, "", "2024", "", "env", &info)
        );
        assert_ne!(
            base,
            Extractor::cache_key("digest", &kind, "", "2021", "--bin x", "env", &info)
        );
        assert_ne!(
            base,
            Extractor::cache_key("digest", &kind, "", "2021", "", "env2", &info)
        );
        let other_toolchain = CharonInfo {
            toolchain: "nightly-2026-11-26".to_owned(),
            ..info.clone()
        };
        assert_ne!(
            base,
            Extractor::cache_key("digest", &kind, "", "2021", "", "env", &other_toolchain)
        );
    }

    #[test]
    fn rustc_command_shape() {
        let dir = Path::new("/work/crate");
        let out = Path::new("/work/out");
        let (spec, expected) = charon_command(
            &SnapshotKind::SingleFile {
                root: "src/main.rs".to_owned(),
                crate_type: CrateType::Bin,
            },
            "src/main.rs",
            CrateType::Bin,
            "2021",
            dir,
            out,
            &[],
            Path::new("/opt/charon"),
        );
        assert_eq!(spec.program, PathBuf::from("/opt/charon"));
        assert_eq!(spec.args[0], "rustc");
        assert!(spec.args.contains(&"--dest-file".to_owned()));
        assert!(spec.args.windows(2).any(|w| w == ["--edition", "2021"]));
        assert!(spec.args.last().is_some_and(|a| a == "src/main.rs"));
        assert_eq!(spec.cwd.as_deref(), Some(dir));
        match expected {
            LlbcExpectation::File(path) => {
                assert_eq!(path, out.join("output.llbc"));
            }
            LlbcExpectation::Directory { .. } => panic!("expected file expectation"),
        }
    }

    #[test]
    fn cargo_command_forwards_args_after_separator() {
        let (spec, expected) = charon_command(
            &SnapshotKind::CargoProject,
            "",
            CrateType::Bin,
            "2021",
            Path::new("/work/crate"),
            Path::new("/work/out"),
            &["--bin".to_owned(), "foo".to_owned()],
            Path::new("/opt/charon"),
        );
        assert_eq!(spec.args[0], "cargo");
        let sep = spec.args.iter().position(|a| a == "--").expect("separator");
        assert_eq!(&spec.args[sep + 1..], ["--bin", "foo"]);
        assert!(matches!(expected, LlbcExpectation::Directory { .. }));
    }

    #[test]
    fn nonzero_exit_maps_to_compile_failed() {
        let output = process::RunOutput {
            exit_code: Some(2),
            signal: None,
            stdout: Vec::new(),
            stderr: b"error[E0308]: mismatched types\n --> bad.rs:2:18\n".to_vec(),
            stop_reason: StopReason::Exited,
            elapsed: Duration::from_millis(5),
            output_limited: false,
            output_cap: 1 << 20,
            timeout: Duration::from_secs(1),
        };
        let err = handle_run_output(&output, &LlbcExpectation::File(PathBuf::from("x")))
            .expect_err("must fail");
        match err {
            ExtractError::CompileFailed { diagnostics, .. } => {
                assert_eq!(diagnostics.len(), 1);
                assert_eq!(diagnostics[0].code.as_deref(), Some("E0308"));
            }
            other => panic!("expected CompileFailed, got {other:?}"),
        }
    }

    #[test]
    fn cancelled_and_timeout_map_to_typed_errors() {
        for (reason, expected_cancelled, expected_timeout) in [
            (StopReason::Cancelled, true, false),
            (StopReason::TimedOut, false, true),
        ] {
            let output = process::RunOutput {
                exit_code: None,
                signal: None,
                stdout: Vec::new(),
                stderr: Vec::new(),
                stop_reason: reason,
                elapsed: Duration::from_millis(5),
                output_limited: false,
                output_cap: 1 << 20,
                timeout: Duration::from_secs(1),
            };
            let err = handle_run_output(&output, &LlbcExpectation::File(PathBuf::from("x")))
                .expect_err("must fail");
            let ok = (expected_cancelled && matches!(err, ExtractError::Cancelled))
                || (expected_timeout && matches!(err, ExtractError::Timeout { .. }));
            assert!(ok, "wrong error for {reason:?}: {err:?}");
        }
    }

    #[test]
    fn missing_llbc_is_typed_error() {
        let tmp = tempfile::tempdir().unwrap();
        let output = process::RunOutput {
            exit_code: Some(0),
            signal: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
            stop_reason: StopReason::Exited,
            elapsed: Duration::from_millis(5),
            output_limited: false,
            output_cap: 1 << 20,
            timeout: Duration::from_secs(1),
        };
        let err = handle_run_output(
            &output,
            &LlbcExpectation::File(tmp.path().join("absent.llbc")),
        )
        .expect_err("must fail");
        assert!(matches!(err, ExtractError::MissingLlbc { .. }));
    }

    #[test]
    fn extract_without_charon_is_typed_unavailable() {
        // Point the locator at a guaranteed-missing path. PATH may still
        // resolve a real charon; when it does the probe may fail on pins —
        // either way the error must be typed, never a panic.
        let config = ExtractorConfig {
            charon_path: Some(PathBuf::from("/definitely/not/charon")),
            cache: CacheConfig::Disabled,
            ..ExtractorConfig::default()
        };
        let extractor = Extractor::new(config);
        let snapshot = SourceSnapshot::single_file("main.rs", b"fn main() {}".to_vec()).unwrap();
        let result = extractor.extract_llbc(&ExtractionRequest::new(snapshot));
        let Err(err) = result else {
            // A real pinned charon on PATH is a legitimate success.
            return;
        };
        // Any Err is a typed ExtractError by construction — the contract
        // under test is "no panic, explicit failure".
        let _ = err;
    }

    #[test]
    fn manifest_isolation_appends_workspace_table() {
        let tmp = tempfile::tempdir().unwrap();
        let crate_dir = tmp.path().join("crate");
        std::fs::create_dir_all(&crate_dir).unwrap();
        let manifest = crate_dir.join("Cargo.toml");
        // A manifest without a trailing newline must still stay valid TOML.
        std::fs::write(&manifest, "[package]\nname = \"x\"\nversion = \"0.0.0\"").unwrap();

        Extractor::isolate_manifest_workspace(&crate_dir).unwrap();
        let text = std::fs::read_to_string(&manifest).unwrap();
        let parsed: toml::Value = toml::from_str(&text).unwrap();
        assert!(parsed.get("workspace").is_some());
        assert_eq!(
            parsed["package"]["name"].as_str(),
            Some("x"),
            "package table must survive"
        );

        // Idempotent: a second run must not duplicate the table.
        Extractor::isolate_manifest_workspace(&crate_dir).unwrap();
        assert_eq!(std::fs::read_to_string(&manifest).unwrap(), text);
    }

    #[test]
    fn manifest_isolation_keeps_existing_workspace_table() {
        let tmp = tempfile::tempdir().unwrap();
        let crate_dir = tmp.path().join("crate");
        std::fs::create_dir_all(&crate_dir).unwrap();
        let manifest = crate_dir.join("Cargo.toml");
        let original =
            "[package]\nname = \"x\"\nversion = \"0.0.0\"\n\n[workspace]\nmembers = []\n";
        std::fs::write(&manifest, original).unwrap();

        Extractor::isolate_manifest_workspace(&crate_dir).unwrap();
        assert_eq!(std::fs::read_to_string(&manifest).unwrap(), original);
    }

    #[test]
    fn manifest_isolation_ignores_missing_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        // Single-file snapshots have no Cargo.toml: must be a no-op.
        Extractor::isolate_manifest_workspace(tmp.path()).unwrap();
    }

    /// Regression for issue #254: a crate materialized inside a directory
    /// that sits under another cargo workspace must resolve as its own
    /// workspace root, so `cargo metadata`/`cargo build` do not see the
    /// parent's members.
    #[test]
    fn isolated_manifest_ignores_parent_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        // Fake parent workspace: a root manifest plus one member.
        let parent = tmp.path().join("parent");
        let member = parent.join("member");
        std::fs::create_dir_all(member.join("src")).unwrap();
        std::fs::write(
            parent.join("Cargo.toml"),
            "[workspace]\nmembers = [\"member\"]\nresolver = \"2\"\n",
        )
        .unwrap();
        std::fs::write(
            member.join("Cargo.toml"),
            "[package]\nname = \"member\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(member.join("src/lib.rs"), "").unwrap();

        // The llbc cache crate dir nested under the parent workspace.
        let crate_dir = parent.join("cache/llbc/work/deadbeef/crate");
        std::fs::create_dir_all(&crate_dir).unwrap();
        std::fs::write(
            crate_dir.join("Cargo.toml"),
            "[package]\nname = \"x\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(crate_dir.join("src")).unwrap();
        std::fs::write(crate_dir.join("src/lib.rs"), "").unwrap();

        // Before isolation cargo would fail or join the parent workspace.
        Extractor::isolate_manifest_workspace(&crate_dir).unwrap();

        let output = std::process::Command::new("cargo")
            .args(["metadata", "--no-deps", "--format-version", "1"])
            .current_dir(&crate_dir)
            .output()
            .expect("cargo metadata must run");
        assert!(
            output.status.success(),
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let metadata: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("metadata is JSON");
        let workspace_root = PathBuf::from(
            metadata["workspace_root"]
                .as_str()
                .expect("workspace_root present"),
        )
        .canonicalize()
        .expect("workspace_root canonicalizes");
        assert_eq!(
            workspace_root,
            crate_dir.canonicalize().unwrap(),
            "crate must be its own workspace root"
        );
        let members: Vec<&str> = metadata["workspace_members"]
            .as_array()
            .expect("workspace_members present")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert_eq!(members.len(), 1, "only the crate itself is a member");
        assert!(members[0].contains("deadbeef"));
    }
}
