//! `atc env`: official Rust environment sync status and refresh.
//!
//! `sync` re-discovers and re-verifies the official definition now;
//! `status` reports the effective environment with honest provenance
//! (fresh / stale / bundled) — a failed latest fetch is never
//! reported as matching official.

use serde_json::json;

use crate::commands::emit;
use crate::error::Result;
use crate::rustenv::{self, EnvProvenance, HttpFetch};
use crate::ui::Ui;

/// `atc env sync` arguments.
pub struct SyncArgs {
    /// Contest whose rules page anchors discovery (default: latest
    /// public contest).
    pub contest: Option<String>,
    /// Explicit install-script TOML URL — recovery path when normal
    /// discovery cannot reach the official list.
    pub url: Option<String>,
}

/// Runs `atc env sync`.
///
/// # Errors
///
/// Workspace discovery, fetch/verification, or persistence failures.
pub fn sync(args: SyncArgs, json: bool) -> Result<()> {
    let root = crate::workspace::require_root()?;
    let fetch = HttpFetch;
    let snapshot = match &args.url {
        Some(url) => rustenv::sync_from_toml_url(&root, &fetch, url)?,
        None => rustenv::sync_now(&root, &fetch, args.contest.as_deref())?,
    };
    let value = json!({
        "verified_at_ms": snapshot.verified_at_ms,
        "rustc_version": snapshot.env.rustc_version,
        "edition": snapshot.env.edition,
        "deps": snapshot.env.deps.len(),
        "digest": snapshot.digest,
        "install_toml_url": snapshot.sources.install_toml_url,
    });
    emit(json, &value, || {
        let ui = Ui::detect(false);
        println!(
            "{} official Rust env verified: rustc {} (edition {}), {} direct deps",
            ui.ok("sync"),
            snapshot.env.rustc_version,
            snapshot.env.edition,
            snapshot.env.deps.len()
        );
        println!("  source: {}", snapshot.sources.install_toml_url);
        println!("  digest: {}", snapshot.digest);
    });
    Ok(())
}

/// Runs `atc env status`.
///
/// # Errors
///
/// Workspace discovery or bundled-snapshot defects.
pub fn status(json: bool) -> Result<()> {
    let root = crate::workspace::require_root()?;
    let effective = rustenv::status(&root, &HttpFetch)?;
    let provenance = match &effective.provenance {
        EnvProvenance::Fresh => "fresh".to_owned(),
        EnvProvenance::Stale { age_ms, error } => format!(
            "stale (verified {} ago; last refresh failed: {})",
            human_age(*age_ms),
            error.as_deref().unwrap_or("unknown")
        ),
        EnvProvenance::Bundled { verified_at_ms } => format!(
            "bundled (verified {}, never fetched on this machine)",
            human_age(crate::activity::now_ms().saturating_sub(*verified_at_ms))
        ),
    };
    let value = json!({
        "provenance": provenance,
        "rustc_version": effective.env.rustc_version,
        "channel": effective.env.channel,
        "edition": effective.env.edition,
        "deps": effective.env.deps.len(),
        "lock_commit": effective.env.lock.commit,
        "lock_sha256": effective.env.lock.sha256,
        "digest": effective.digest,
        "sources": effective.sources,
        "last_error": effective.last_error,
    });
    emit(json, &value, || {
        let ui = Ui::detect(false);
        println!(
            "official Rust env: rustc {} (edition {}, channel {}) — {}",
            effective.env.rustc_version, effective.env.edition, effective.env.channel, provenance
        );
        println!(
            "  deps: {} direct, lock @ {}",
            effective.env.deps.len(),
            &effective.env.lock.commit[..12.min(effective.env.lock.commit.len())]
        );
        if let Some(error) = &effective.last_error {
            println!("  last sync error: {error}");
        }
        let _ = ui;
    });
    Ok(())
}

/// `3h12m`-style compact age for display.
fn human_age(age_ms: u64) -> String {
    let secs = age_ms / 1000;
    if secs < 90 {
        return format!("{secs}s");
    }
    let mins = secs / 60;
    if mins < 90 {
        return format!("{mins}m");
    }
    let hours = mins / 60;
    if hours < 48 {
        return format!("{hours}h{}m", mins % 60);
    }
    format!("{}d{}h", hours / 24, hours % 24)
}
