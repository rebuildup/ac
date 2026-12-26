//! Data model for the official Rust environment snapshot.
//!
//! Everything here is *declared* data parsed out of `AtCoder`'s
//! published install definition — never executed. The shape is the
//! contract shared by discovery (#872), user settings (#871),
//! contest generation (#871), and doctor (#870).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Schema version of [`EnvSnapshot`]; bump on any breaking change.
pub const SNAPSHOT_SCHEMA: u32 = 1;

/// One direct dependency exactly as the official manifest declares
/// it. `version` is the bare `x.y.z` (the manifest req is always the
/// exact `=x.y.z` form — partial requirements are rejected).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfficialDep {
    /// Crate name as written in `[dependencies]`.
    pub name: String,
    /// Exact version (`0.5.0` for req `=0.5.0`).
    pub version: String,
    /// Explicit `features = [...]` list (empty when absent).
    pub features: Vec<String>,
    /// `default-features` value; `true` when the key is absent.
    pub default_features: bool,
}

/// The official `Cargo.lock` reference plus its verified content.
/// `url` pins the immutable commit; `sha256`/`content` are the
/// fetched bytes — the pair is stored and validated as one unit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfficialLock {
    /// Absolute `https://` URL the lock was fetched from.
    pub url: String,
    /// 40-hex git commit extracted from `url`.
    pub commit: String,
    /// SHA-256 of `content`, lowercase hex.
    pub sha256: String,
    /// Full `Cargo.lock` text.
    pub content: String,
}

/// The verified official Rust judge environment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfficialRustEnv {
    /// `rustc --version` release (`1.89.0`), from the install
    /// script's `rust_version` and cross-checked against `display`.
    pub rustc_version: String,
    /// Install channel (`1.89.0`); recorded verbatim.
    pub channel: String,
    /// Cargo `[package] edition` (`2024`).
    pub edition: String,
    /// `[profile.release] lto` as declared (`true` today).
    pub release_lto: serde_json::Value,
    /// `.cargo/config.toml` `[build] rustflags` entries verbatim
    /// (`["--cfg", "atcoder"]`).
    pub rustflags: Vec<String>,
    /// `[dependencies]` direct deps, in official declaration order.
    pub deps: Vec<OfficialDep>,
    /// `[environment]` table verbatim (`RUST_BACKTRACE = "0"`).
    pub env: BTreeMap<String, String>,
    /// `compile` script text (`cargo build --release --quiet
    /// --offline`).
    pub compile: String,
    /// `object` path the judge checks for build success.
    pub object: String,
    /// `execution` argv template.
    pub execution: Vec<String>,
    /// Verified official lock reference + content.
    pub lock: OfficialLock,
}

/// Where a verified snapshot came from — provenance shown to users
/// so a bundled or stale definition is never mistaken for a fresh
/// official fetch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncSources {
    /// Contest whose `/rules` page anchored discovery (`None` when
    /// the contests listing picked the reference contest, or when
    /// the install TOML URL was given explicitly).
    #[serde(default)]
    pub contest: Option<String>,
    /// `https://atcoder.jp/contests/<id>/rules` URL fetched (`None`
    /// on the explicit-TOML-URL path).
    #[serde(default)]
    pub rules_url: Option<String>,
    /// Dated `language-update/<dir>/language-list.html` URL fetched
    /// (`None` on the explicit-TOML-URL path).
    #[serde(default)]
    pub language_list_url: Option<String>,
    /// Install-script TOML URL fetched.
    pub install_toml_url: String,
    /// `Cargo.lock` URL fetched.
    pub lock_url: String,
}

/// Outcome of the most recent sync *attempt*, kept separate from the
/// verified payload so a failed refresh never masquerades as fresh
/// official data.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncAttempt {
    /// Attempt time, unix ms.
    pub at_ms: u64,
    /// Whether discovery+verification succeeded.
    pub ok: bool,
    /// Failure description on `!ok`.
    #[serde(default)]
    pub error: Option<String>,
}

/// `.atc/cache/rust-env.json` content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvSnapshot {
    /// [`SNAPSHOT_SCHEMA`].
    pub schema: u32,
    /// When the payload was verified against official sources,
    /// unix ms. TTL freshness is measured from this, not mtime.
    pub verified_at_ms: u64,
    /// Discovery provenance.
    pub sources: SyncSources,
    /// SHA-256 of the canonical `env` serialization.
    pub digest: String,
    /// The verified official environment.
    pub env: OfficialRustEnv,
    /// Most recent sync attempt (success or failure).
    #[serde(default)]
    pub last_attempt: Option<SyncAttempt>,
}

/// How fresh the [`EffectiveEnv`] payload is allowed to claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvProvenance {
    /// Verified within the freshness TTL.
    Fresh,
    /// Verified earlier but the TTL elapsed and the latest refresh
    /// attempt failed — usable, but explicitly stale.
    Stale {
        /// Age of the verified payload at read time, unix ms.
        age_ms: u64,
        /// Why the refresh failed, when known.
        error: Option<String>,
    },
    /// No verified cache exists; the snapshot bundled into this
    /// `atc` build is in use. Never reported as officially fresh.
    Bundled {
        /// When the bundled snapshot was verified, unix ms.
        verified_at_ms: u64,
    },
}

/// The environment definition consumers actually resolve: payload +
/// honest provenance. A failed latest fetch is never folded into
/// "matches official".
#[derive(Clone, Debug)]
pub struct EffectiveEnv {
    /// Official environment payload.
    pub env: OfficialRustEnv,
    /// Freshness/provenance of `env`.
    pub provenance: EnvProvenance,
    /// Discovery provenance when a verified snapshot exists.
    pub sources: Option<SyncSources>,
    /// Payload digest when a verified snapshot exists.
    pub digest: Option<String>,
    /// Failure of the most recent refresh attempt, when the payload
    /// in use is stale/bundled because of it.
    pub last_error: Option<String>,
}
