//! Charon runner: Rust source snapshot → `.llbc` → Program IR (RA2-1d).
//!
//! This crate is the execution layer between raw submission sources and the
//! static resource analyzer's input contract (design doc
//! `docs/requirements/static-resource-analysis-design-v0.2.1.md` §5.2/§13,
//! ADR-0008/0009/0010, issue #198, spike evidence
//! `docs/spikes/analysis/188-ra2-charon-entrance.md`). It owns:
//!
//! - **Pinned toolchain** ([`charon`]): Charon `0.1.331` prebuilt asset
//!   `nightly-2026.11.28` and the `nightly-2026-11-25` toolchain it
//!   resolves, encoded as constants and enforced at probe time.
//! - **Environment separation**: analysis never touches the competitive
//!   stable `1.100.0` toolchain, and Charon is lazily required — absence
//!   yields [`ExtractError::CharonUnavailable`], not a panic.
//! - **Snapshot + cache** ([`snapshot`], [`cache`]): every input file
//!   (sources, `Cargo.toml`, `Cargo.lock`) feeds a SHA-256 cache key
//!   together with the Charon/toolchain versions, environment id, and
//!   pipeline versions; stale results cannot be served as current.
//! - **Budgets/cancel** ([`process`], [`ExtractBudget`], [`CancelToken`]):
//!   timeout, output cap, and a shareable cancel flag shaped for the
//!   existing job substrate — wiring into `JobManager` is RA2-4 scope.
//! - **Diagnostics** ([`error`]): compile failure, `has_errors`, and
//!   missing `.llbc` all surface as typed [`ExtractError`] variants with
//!   best-effort rustc-style spans. User code is never executed; only
//!   compiled (see the build-script caveat in [`extract`] module docs).
//!
//! # CI policy for Charon-dependent tests
//!
//! Unit tests (snapshot hashing, cache keys, arg construction, diagnostic
//! parsing, process supervision) run everywhere. End-to-end tests that need
//! a real Charon binary self-skip with an explicit reason when none is
//! resolvable; set `AC_CHARON=/path/to/charon` (or have it on `PATH`) and
//! `AC_LLBC_EXTRACT_E2E=1` to require it — CI without Charon simply skips.

pub mod cache;
pub mod charon;
pub mod error;
pub mod extract;
pub mod process;
pub mod snapshot;

pub use cache::{CACHE_FORMAT_VERSION, LlbcCache};
pub use charon::{
    CHARON_ENV_VAR, CHARON_RELEASE, CHARON_REPO, CHARON_VERSION, CharonInfo, TOOLCHAIN_VERSION,
    release_asset_name, release_url, resolve_charon,
};
pub use error::{
    CompileDiagnostic, DiagnosticSeverity, ExtractError, SourceLocation, parse_rustc_diagnostics,
    stderr_tail,
};
pub use extract::{
    CacheConfig, CancelToken, DEFAULT_EDITION, DEFAULT_ENV, ExtractBudget, ExtractionRequest,
    Extractor, ExtractorConfig, LlbcArtifact, PIPELINE_VERSION, ProgramOutcome,
};
pub use process::{RunBudget, RunOutput, RunSpec, StopReason};
pub use snapshot::{CrateType, SnapshotError, SnapshotKind, SourceSnapshot};
