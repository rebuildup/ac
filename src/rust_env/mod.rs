//! Validated `AtCoder` Rust declarations and their workspace-local provenance.

use std::fmt::Write as _;
use std::fs;
use std::io::{ErrorKind, Read};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;
use toml_edit::Item;

use crate::error::{AppError, Result, io};
use crate::state::{WorkspaceRoot, atomic_write, lock_state};

mod declaration;
mod lock;
mod official;
mod project;
mod selection;
pub(crate) mod update;

pub(crate) use declaration::exact_version;
pub(crate) use project::{ContestEnv, initialize};

const BUNDLED_LIST_URL: &str =
    "https://img.atcoder.jp/file/language-update/2025-10/language-list.html";
const BUNDLED_DEFINITION_URL: &str =
    "https://img.atcoder.jp/file/language-update/2025-10/088-1-82-0_rustc.toml";
const BUNDLED_LOCK_URL: &str = "https://raw.githubusercontent.com/rust-lang-ja/atcoder-proposal/7a724cdf84202ce3bef84527676e2c398bca7b6e/Cargo.lock";
const BUNDLED_LOCK_DIGEST: &str =
    "048cc72a33e7ad848794bfbd0e8044ce18a2fe57bd2ec34143febff26727075e";
const CACHE_PATH: &str = "cache/rust-environment.json";
const CACHE_LIMIT: u64 = 5 * 1024 * 1024;
const REFRESH_AFTER_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Sources {
    list_url: String,
    definition_url: String,
    definition_digest: String,
    lock_url: String,
    lock_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Snapshot {
    version: String,
    manifest: String,
    lockfile: String,
    cfg: String,
    sources: Sources,
}

impl Snapshot {
    fn validate(&self) -> Result<()> {
        if !declaration::exact_version(&self.version) || self.cfg != "atcoder" {
            return Err(invalid("invalid compiler version or cfg"));
        }
        official::language_url(&self.sources.list_url, "html")?;
        official::language_url(&self.sources.definition_url, "toml")?;
        official::pinned_lock_url(&self.sources.lock_url)?;
        if !lock::hex(&self.sources.definition_digest, 64)
            || sha256(self.lockfile.as_bytes()) != self.sources.lock_digest
        {
            return Err(invalid("invalid source digest"));
        }
        let manifest = declaration::document(&self.manifest, "snapshot manifest")?;
        let direct = declaration::manifest_versions(&manifest)?;
        let package = declaration::table(&manifest, "package")?;
        let field = |key| {
            package
                .get(key)
                .and_then(Item::as_str)
                .ok_or_else(|| invalid(format!("missing package {key}")))
        };
        lock::validate(&self.lockfile, (field("name")?, field("version")?), &direct)
    }
}

fn bundled() -> Snapshot {
    Snapshot {
        version: "1.89.0".to_owned(),
        manifest: include_str!("fixtures/manifest.toml").to_owned(),
        lockfile: include_str!("fixtures/Cargo.lock").to_owned(),
        cfg: "atcoder".to_owned(),
        sources: Sources {
            list_url: BUNDLED_LIST_URL.to_owned(),
            definition_url: BUNDLED_DEFINITION_URL.to_owned(),
            definition_digest: "5ee20aef18ce71fb24d3ecc2423d39ac05bc0ae6bc1c31eb286a1bed549efafb"
                .to_owned(),
            lock_url: BUNDLED_LOCK_URL.to_owned(),
            lock_digest: BUNDLED_LOCK_DIGEST.to_owned(),
        },
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Verified {
    checked_at: u64,
    contest: Option<String>,
    snapshot: Snapshot,
}

#[derive(Debug, Serialize, Deserialize)]
struct Failure {
    attempted_at: u64,
    reason: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Cache {
    verified: Option<Verified>,
    failure: Option<Failure>,
}

impl Cache {
    fn read(root: &WorkspaceRoot) -> Result<Self> {
        let path = root.atc_dir.join(CACHE_PATH);
        root.check_state_path(&path)?;
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_file() => return Err(invalid("Rust cache is not a regular file")),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(io(&path, e)),
            Ok(_) => (),
        }
        let mut bytes = Vec::new();
        fs::File::open(&path)
            .and_then(|file| file.take(CACHE_LIMIT + 1).read_to_end(&mut bytes))
            .map_err(|e| io(&path, e))?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > CACHE_LIMIT {
            return Err(invalid("Rust cache exceeds size limit"));
        }
        let cache: Self =
            serde_json::from_slice(&bytes).map_err(|_| invalid("invalid Rust cache JSON"))?;
        if let Some(verified) = &cache.verified {
            verified.snapshot.validate()?;
        }
        Ok(cache)
    }

    fn save(&self, root: &WorkspaceRoot) -> Result<()> {
        let path = root.atc_dir.join(CACHE_PATH);
        root.check_state_path(&path)?;
        let bytes =
            serde_json::to_vec(self).map_err(|_| invalid("could not serialize Rust cache"))?;
        atomic_write(&path, &bytes, false)
    }

    fn selected(&self) -> (Snapshot, &'static str) {
        self.verified.as_ref().map_or_else(
            || (bundled(), "bundled"),
            |source| (source.snapshot.clone(), "cache"),
        )
    }

    fn fresh(&self, time: u64) -> Option<&Verified> {
        self.verified.as_ref().filter(|entry| {
            self.failure.is_none()
                && time
                    .checked_sub(entry.checked_at)
                    .is_some_and(|age| age < REFRESH_AFTER_SECS)
        })
    }
}

pub(crate) struct DoctorExpectation {
    pub official: String,
    pub collection: String,
    pub confirmed: bool,
    pub source: String,
}

pub(crate) fn doctor_expectation(root: &WorkspaceRoot) -> Result<DoctorExpectation> {
    let settings = project::Settings::read(root)?;
    let cache = Cache::read(root)?;
    let (known, _) = cache.selected();
    let confirmed = cache.fresh(now()?).is_some();
    let source = cache.verified.as_ref().map_or_else(
        || format!("bundled snapshot, {}", known.sources.definition_url),
        |verified| {
            format!(
                "{} (checked at Unix {})",
                known.sources.definition_url, verified.checked_at
            )
        },
    );
    let collection = settings.toolchain.unwrap_or_else(|| {
        if settings.bundled {
            bundled().version
        } else {
            known.version.clone()
        }
    });
    Ok(DoctorExpectation {
        official: known.version,
        collection,
        confirmed,
        source,
    })
}

/// The configuration's expected manifest and lock for diagnostics only.
pub(crate) fn expected_cargo_files(
    root: &WorkspaceRoot,
    package_name: &str,
) -> Result<(toml_edit::DocumentMut, Option<toml_edit::DocumentMut>)> {
    let settings = project::Settings::read(root)?;
    let snapshot = if settings.bundled {
        bundled()
    } else {
        Cache::read(root)?.selected().0
    };
    snapshot.validate()?;
    let original = declaration::document(&snapshot.manifest, "construction manifest")?;
    let dependencies = settings.dependencies(&original["dependencies"])?;
    let custom = dependencies
        .as_table_like()
        .is_some_and(|table| !table.is_empty())
        && dependencies.to_string() != original["dependencies"].to_string();
    if custom {
        let mut desired = toml_edit::DocumentMut::new();
        desired["dependencies"] = dependencies;
        return Ok((desired, None));
    }
    let ContestEnv(files) = ContestEnv::resolve(&snapshot, &settings, package_name, |_| {
        Err(invalid("diagnostics do not resolve a new lockfile"))
    })?;
    let lock = declaration::document(&files.lockfile, "expected contest lockfile")?;
    Ok((files.manifest, Some(lock)))
}

pub(crate) fn lock_matches_selection(
    manifest: &toml_edit::DocumentMut,
    desired: &toml_edit::DocumentMut,
    actual_lock: &str,
) -> Result<()> {
    let package = declaration::table(manifest, "package")?;
    let field = |name| {
        package
            .get(name)
            .and_then(toml_edit::Item::as_str)
            .ok_or_else(|| invalid(format!("missing package {name}")))
    };
    let direct = declaration::dependency_versions(declaration::table(desired, "dependencies")?)?;
    lock::validate(actual_lock, (field("name")?, field("version")?), &direct)
}

/// Selects the environment for a new contest. All upstream work runs before
/// join takes the workspace lock and before any contest files are written.
pub(crate) fn for_join(
    root: &WorkspaceRoot,
    contest: &str,
    note: &(dyn Fn(&str) + Sync),
) -> Result<ContestEnv> {
    let settings = project::Settings::read(root)?;
    let snapshot = if settings.bundled {
        note("using the bundled Rust environment pinned in .atc/rust.toml");
        bundled()
    } else {
        let cache = Cache::read(root)?;
        let matches = cache.fresh(now()?).is_some_and(|entry| {
            entry.contest.as_deref() == Some(contest)
                || official::contest_version(contest)
                    .is_ok_and(|actual| actual == entry.snapshot.version)
        });
        let cache = if matches {
            cache
        } else {
            refresh(root, Some(contest), || {
                official::fetch_snapshot(settings.language_list.as_deref(), Some(contest))
            })?
        };
        let (snapshot, source) = cache.selected();
        if let Some(failure) = cache.failure {
            note(&format!(
                "warning: {contest} Rust unverified; using Rust {} from {source}: {}",
                snapshot.version, failure.reason
            ));
        } else {
            note(&format!(
                "official Rust {} verified for {contest}: {}",
                snapshot.version, snapshot.sources.definition_url
            ));
        }
        snapshot
    };
    snapshot.validate()?;
    ContestEnv::new(
        root,
        &snapshot,
        &settings,
        &crate::workspace::manifest::package_name(contest),
    )
}

/// Selects a package for an explicit dependency preparation before join.
pub(crate) fn for_preparation(root: &WorkspaceRoot) -> Result<(ContestEnv, String)> {
    let settings = project::Settings::read(root)?;
    let (snapshot, status) = if settings.bundled {
        (bundled(), "workspace-pinned snapshot".to_owned())
    } else {
        let cache = Cache::read(root)?;
        let cache = if cache.fresh(now()?).is_some() {
            cache
        } else {
            refresh(root, None, || {
                official::fetch_snapshot(settings.language_list.as_deref(), None)
            })?
        };
        let (snapshot, source) = cache.selected();
        let status = if let Some(failure) = cache.failure {
            format!("{source}; refresh failed: {}", failure.reason)
        } else {
            format!("verified {source}")
        };
        (snapshot, status)
    };
    snapshot.validate()?;
    let version = settings.toolchain.as_deref().unwrap_or(&snapshot.version);
    let description = format!("Rust {version} ({status})");
    Ok((
        ContestEnv::new(root, &snapshot, &settings, "atc-preparation")?,
        description,
    ))
}

fn refresh(
    root: &WorkspaceRoot,
    contest: Option<&str>,
    retrieve: impl FnOnce() -> Result<Snapshot>,
) -> Result<Cache> {
    let started = now()?;
    let result = retrieve();
    let _lock = lock_state(root)?;
    let mut cache = Cache::read(root)?;
    let last = cache
        .verified
        .as_ref()
        .map_or(0, |entry| entry.checked_at)
        .max(cache.failure.as_ref().map_or(0, |entry| entry.attempted_at));
    if last > started {
        return Ok(cache);
    }
    let finished = now()?;
    match result {
        Ok(snapshot) => {
            cache.verified = Some(Verified {
                snapshot,
                checked_at: finished,
                contest: contest.map(str::to_owned),
            });
            cache.failure = None;
        }
        Err(err) => {
            cache.failure = Some(Failure {
                attempted_at: finished,
                reason: err.to_string(),
            });
        }
    }
    cache.save(root)?;
    Ok(cache)
}

fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| invalid("system clock precedes the Unix epoch"))
}

pub(crate) fn run_sync(
    list_override: Option<&str>,
    contest: Option<&str>,
    json: bool,
) -> Result<()> {
    let root = crate::workspace::require_root()?;
    let cache = sync(&root, list_override, contest)?;
    let (snapshot, fallback) = cache.selected();
    let status = if cache.failure.is_some() {
        "unverified"
    } else {
        "verified"
    };
    let version = snapshot.version;
    let value = json!({
        "status": status,
        "rustc": version,
        "cargo": version,
        "source": fallback,
        "sources": snapshot.sources,
        "checked_at_unix": cache.verified.as_ref().map(|entry| entry.checked_at),
        "verified_contest": cache.verified.as_ref().and_then(|entry| entry.contest.as_ref()),
        "failure": cache.failure,
    });
    crate::commands::emit(json, &value, || {
        println!("official Rust {version}: {status} ({fallback})");
        println!("definition: {}", snapshot.sources.definition_url);
        println!("Cargo.lock SHA-256: {}", snapshot.sources.lock_digest);
        if let Some(failure) = &cache.failure {
            println!("{}", failure.reason);
        }
    });
    if cache.failure.is_some() {
        return Err(invalid("could not revalidate official Rust"));
    }
    Ok(())
}

pub(crate) fn sync_from_tui(root: &WorkspaceRoot) -> Result<String> {
    let cache = sync(root, None, None)?;
    let (selected, source) = cache.selected();
    if let Some(failure) = cache.failure {
        return Err(invalid(format!(
            "{}; using Rust {} from {source}",
            failure.reason, selected.version
        )));
    }
    Ok(format!(
        "official Rust {} verified: {}",
        selected.version, selected.sources.definition_url
    ))
}

fn sync(root: &WorkspaceRoot, list_override: Option<&str>, contest: Option<&str>) -> Result<Cache> {
    let settings = project::Settings::read(root)?;
    refresh(root, contest, || {
        official::fetch_snapshot(list_override.or(settings.language_list.as_deref()), contest)
    })
}

fn invalid(detail: impl std::fmt::Display) -> AppError {
    AppError::env(format!("official Rust environment: {detail}"))
}

fn sha256(bytes: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest.as_ref() {
        write!(hex, "{byte:02x}").expect("writing to String");
    }
    hex
}

#[cfg(test)]
mod tests;
