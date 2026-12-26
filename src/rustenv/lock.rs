//! Official `Cargo.lock` verification: package-set parsing and the
//! manifest↔lock cross-check that makes the pair one verified set.
//! Pure parsing — no I/O.

use std::collections::BTreeMap;

use toml_edit::{DocumentMut, Item};

use crate::error::Result;

use super::model::{OfficialLock, OfficialRustEnv};
use super::parse::{HTTPS, ParsedOfficial, env_err};

/// 40-hex git commit segment of a `…/<repo>/<commit>/Cargo.lock`
/// URL — the second-to-last path segment.
pub(crate) fn lock_commit(url: &str) -> Option<String> {
    let path = url.strip_prefix(HTTPS)?;
    let mut segments = path.rsplit('/');
    if segments.next()? != "Cargo.lock" {
        return None;
    }
    let commit = segments.next()?;
    (commit.len() == 40 && commit.chars().all(|c| c.is_ascii_hexdigit())).then(|| commit.to_owned())
}

/// `name -> sorted versions` map from a `Cargo.lock` document.
/// Fails on unparseable TOML or non-string name/version pairs.
pub fn parse_lock_packages(text: &str) -> Result<BTreeMap<String, Vec<String>>> {
    let doc = text
        .parse::<DocumentMut>()
        .map_err(|e| env_err(format!("official Cargo.lock does not parse: {e}")))?;
    let packages = doc
        .get("package")
        .and_then(Item::as_array_of_tables)
        .ok_or_else(|| env_err("official Cargo.lock has no [[package]] entries"))?;
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for package in packages {
        let name = package
            .get("name")
            .and_then(Item::as_str)
            .ok_or_else(|| env_err("Cargo.lock package without `name`"))?;
        let version = package
            .get("version")
            .and_then(Item::as_str)
            .ok_or_else(|| env_err(format!("Cargo.lock package `{name}` without `version`")))?;
        out.entry(name.to_owned())
            .or_default()
            .push(version.to_owned());
    }
    if out.is_empty() {
        return Err(env_err("official Cargo.lock has zero packages"));
    }
    for versions in out.values_mut() {
        versions.sort();
        versions.dedup();
    }
    Ok(out)
}

/// Attaches verified lock content to a [`ParsedOfficial`]: checks
/// the URL's commit, hashes the bytes, parses the package set, and
/// requires every direct dependency to resolve to its exact version
/// inside the lock — the manifest and lock are validated as one set.
///
/// # Errors
///
/// [`AppError::env`](crate::error::AppError::env) on URL/commit/hash/
/// parse problems or any dependency missing from the lock at its
/// declared version.
pub fn attach_lock(mut parsed: ParsedOfficial, lock_content: &str) -> Result<OfficialRustEnv> {
    let commit = lock_commit(&parsed.lock_url).ok_or_else(|| {
        env_err(format!(
            "official lock URL has no commit segment: {}",
            parsed.lock_url
        ))
    })?;
    let sha256 = super::store::sha256_hex(lock_content.as_bytes());
    let packages = parse_lock_packages(lock_content)?;
    for dep in &parsed.env.deps {
        let present = packages
            .get(&dep.name)
            .is_some_and(|versions| versions.iter().any(|v| v == &dep.version));
        if !present {
            return Err(env_err(format!(
                "official lock has no `{}` at exact version {}",
                dep.name, dep.version
            )));
        }
    }
    if packages.len() < parsed.env.deps.len() {
        return Err(env_err(
            "official Cargo.lock has fewer packages than direct dependencies".to_owned(),
        ));
    }
    parsed.env.lock = OfficialLock {
        url: parsed.lock_url.clone(),
        commit,
        sha256,
        content: lock_content.to_owned(),
    };
    Ok(parsed.env)
}
