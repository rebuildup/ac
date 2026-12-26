//! Pure parsers for the official `AtCoder` Rust environment
//! definition: the contest rules page, the dated language list, the
//! install-script TOML, its embedded manifests, and the official
//! `Cargo.lock`. No I/O — every format assumption is unit-testable
//! against fixtures, and every rejection is fail-closed so an
//! unknown official change is never treated as verified.

use std::collections::BTreeMap;

use scraper::{Html, Selector};
use toml_edit::{DocumentMut, Item, Value};

use crate::error::{AppError, Result};

use super::model::{OfficialDep, OfficialLock, OfficialRustEnv};

/// `https://` URL prefix every fetched official resource must keep.
pub(crate) const HTTPS: &str = "https://";

fn usage(msg: impl Into<String>) -> AppError {
    AppError::usage(msg.into())
}

pub(crate) fn env_err(msg: impl Into<String>) -> AppError {
    AppError::env(msg.into())
}

/// Dated `language-update/<dir>/language-list.html` links found on a
/// contest rules page, deduplicated, in document order. The legacy
/// stable `language-update/language-list.html` (empty `<dir>`) is
/// excluded — it predates the install-script format.
#[must_use]
pub fn parse_rules_language_list_urls(html: &str) -> Vec<String> {
    let doc = Html::parse_document(html);
    let sel = Selector::parse("a[href]").expect("static selector");
    let mut out: Vec<String> = Vec::new();
    for link in doc.select(&sel) {
        let Some(href) = link.value().attr("href") else {
            continue;
        };
        if is_dated_language_list_url(href) && !out.iter().any(|u| u == href) {
            out.push(href.to_owned());
        }
    }
    out
}

/// `true` for `https://<host>/file/language-update/<dir>/
/// language-list.html` where `<dir>` is non-empty and contains a
/// digit (the dated update directory, e.g. `2025-10`). The legacy
/// stable `language-update/language-list.html` has no `<dir>`
/// segment and is excluded.
fn is_dated_language_list_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix(HTTPS) else {
        return false;
    };
    let Some((_, path)) = rest.split_once('/') else {
        return false;
    };
    let segments: Vec<&str> = path.split('/').collect();
    segments.len() == 4
        && segments[0] == "file"
        && segments[1] == "language-update"
        && segments[3] == "language-list.html"
        && !segments[2].is_empty()
        && segments[2].chars().any(|c| c.is_ascii_digit())
}

/// Rust section of the dated language list: the install-script TOML
/// URL plus the section's display text (for cross-checks). `None`
/// when no `Rust …` section carries a `.toml` link.
#[must_use]
pub fn parse_language_list_rust(html: &str) -> Option<(String, String)> {
    let doc = Html::parse_document(html);
    let details_sel = Selector::parse("details").expect("static selector");
    let summary_sel = Selector::parse("summary").expect("static selector");
    let code_sel = Selector::parse("code").expect("static selector");
    let link_sel = Selector::parse("a[href$=\".toml\"]").expect("static selector");
    for details in doc.select(&details_sel) {
        let Some(summary) = details.select(&summary_sel).next() else {
            continue;
        };
        let display = summary
            .select(&code_sel)
            .next()
            .map_or_else(
                || summary.text().collect::<String>(),
                |c| c.text().collect(),
            )
            .trim()
            .to_owned();
        if !is_rust_display(&display) {
            continue;
        }
        for link in details.select(&link_sel) {
            if let Some(href) = link.value().attr("href") {
                if href.starts_with(HTTPS) && href.contains("/language-update/") {
                    return Some((href.to_owned(), display));
                }
            }
        }
    }
    None
}

/// `true` when a language-list section title names the Rust
/// language (`Rust (rustc 1.89.0)`), not e.g. `Rust-script`.
fn is_rust_display(display: &str) -> bool {
    display
        .strip_prefix("Rust")
        .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('('))
}

/// Everything extracted from the install-script TOML *before* the
/// lock fetch: the verified-minus-lock environment plus the lock
/// reference that still needs its content.
#[derive(Debug)]
pub struct ParsedOfficial {
    /// Environment fields independent of the lock content.
    pub env: OfficialRustEnv,
    /// Lock URL still needing fetch+verify.
    pub lock_url: String,
}

/// Parses the official install-script TOML (`088-…_rustc.toml`) into
/// a [`ParsedOfficial`]. Fails closed on any structural surprise:
/// missing keys, non-Rust `language`, unparseable embedded manifests,
/// non-exact dependency requirements, or `git`/`path`/`workspace`
/// dependency sources.
///
/// # Errors
///
/// [`AppError::usage`] describing the first contract violation.
pub fn parse_official_toml(text: &str) -> Result<ParsedOfficial> {
    let doc = text
        .parse::<DocumentMut>()
        .map_err(|e| usage(format!("official install TOML does not parse: {e}")))?;
    let language = doc
        .get("language")
        .and_then(Item::as_str)
        .ok_or_else(|| usage("official TOML has no `language` string"))?;
    if language != "Rust" {
        return Err(usage(format!(
            "official TOML declares language `{language}`, expected `Rust`"
        )));
    }
    let display = doc
        .get("display")
        .and_then(Item::as_str)
        .ok_or_else(|| usage("official TOML has no `display` string"))?;
    let display_version = rustc_version_in(display).ok_or_else(|| {
        usage(format!(
            "official `display` has no rustc version: {display}"
        ))
    })?;
    let install = doc
        .get("install")
        .and_then(Item::as_str)
        .ok_or_else(|| usage("official TOML has no `install` script"))?;
    let compile = doc
        .get("compile")
        .and_then(Item::as_str)
        .ok_or_else(|| usage("official TOML has no `compile` script"))?;
    let object = doc
        .get("object")
        .and_then(Item::as_str)
        .ok_or_else(|| usage("official TOML has no `object` path"))?;
    let env_overrides = table_str_map(doc.get("environment"))?;
    let execution = string_array(doc.get("execution"), "execution")?;

    let script = parse_install_script(install)?;
    if script.rust_version != display_version {
        return Err(usage(format!(
            "official sources contradict: `display` says rustc {display_version} but the install script pins {}",
            script.rust_version
        )));
    }
    let manifest = parse_embedded_cargo_toml(&script.cargo_toml)?;
    let rustflags = parse_cargo_config_rustflags(&script.cargo_config)?;
    Ok(ParsedOfficial {
        env: OfficialRustEnv {
            rustc_version: script.rust_version.clone(),
            channel: script.channel,
            edition: manifest.edition,
            release_lto: manifest.release_lto,
            rustflags,
            deps: manifest.deps,
            env: env_overrides,
            compile: compile.to_owned(),
            object: object.to_owned(),
            execution,
            lock: OfficialLock {
                url: script.lock_url.clone(),
                commit: String::new(),
                sha256: String::new(),
                content: String::new(),
            },
        },
        lock_url: script.lock_url,
    })
}

/// `rustc X.Y.Z` inside free text (`Rust (rustc 1.89.0)`).
fn rustc_version_in(text: &str) -> Option<String> {
    let idx = text.find("rustc ")? + "rustc ".len();
    let rest = &text[idx..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(rest.len());
    let version = &rest[..end];
    valid_exact_version(version).then(|| version.to_owned())
}

/// Fields pulled out of the install bash script *textually* — the
/// script is never executed.
pub struct ScriptParts {
    /// `rust_version=` value.
    pub rust_version: String,
    /// `rust_channel=` value.
    pub channel: String,
    /// `./Cargo.toml` heredoc body.
    pub cargo_toml: String,
    /// `./.cargo/config.toml` heredoc body.
    pub cargo_config: String,
    /// `curl … Cargo.lock` URL.
    pub lock_url: String,
}

/// Extracts the declared data from the official install script:
/// toolchain pins, the two manifest heredocs, and the lock URL.
///
/// # Errors
///
/// [`AppError::usage`] when a required declaration is absent or a
/// heredoc/URL is malformed.
pub fn parse_install_script(script: &str) -> Result<ScriptParts> {
    let script = script.replace("\r\n", "\n");
    let rust_version = script_assignment(&script, "rust_version")?;
    let channel = script_assignment(&script, "rust_channel")?;
    if !valid_exact_version(&rust_version) {
        return Err(usage(format!(
            "official `rust_version` is not an exact x.y.z: {rust_version}"
        )));
    }
    let cargo_toml = heredoc(&script, "./Cargo.toml")?;
    let cargo_config = heredoc(&script, "./.cargo/config.toml")?;
    let lock_url = script
        .lines()
        .filter_map(|line| line.trim().strip_prefix("curl "))
        .flat_map(|rest| rest.split_whitespace())
        .find(|tok| tok.starts_with(HTTPS) && tok.contains("Cargo.lock"))
        .ok_or_else(|| usage("official install script has no Cargo.lock URL"))?
        .to_owned();
    if !lock_url.starts_with(HTTPS) {
        return Err(usage(format!("official lock URL is not https: {lock_url}")));
    }
    Ok(ScriptParts {
        rust_version,
        channel,
        cargo_toml,
        cargo_config,
        lock_url,
    })
}

/// `name=value` shell assignment, first occurrence.
fn script_assignment(script: &str, name: &str) -> Result<String> {
    for line in script.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix(name) {
            if let Some(value) = value.strip_prefix('=') {
                let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
                if !value.is_empty() {
                    return Ok(value.to_owned());
                }
            }
        }
    }
    Err(usage(format!(
        "official install script has no `{name}=` assignment"
    )))
}

/// Body of `cat > <path> << EOF … EOF` for the exact target path.
fn heredoc(script: &str, path: &str) -> Result<String> {
    let marker = format!("cat > {path} << EOF");
    let mut lines = script.lines();
    while let Some(line) = lines.next() {
        if line.trim() == marker {
            let mut body = String::new();
            for body_line in lines.by_ref() {
                if body_line.trim_end() == "EOF" {
                    return Ok(body);
                }
                body.push_str(body_line);
                body.push('\n');
            }
            return Err(usage(format!(
                "unterminated heredoc for `{path}` in official install script"
            )));
        }
    }
    Err(usage(format!(
        "official install script has no `{path}` heredoc"
    )))
}

/// Fields extracted from the embedded `Cargo.toml` heredoc.
struct EmbeddedManifest {
    edition: String,
    release_lto: serde_json::Value,
    deps: Vec<OfficialDep>,
}

/// Parses the embedded `[package]`/`[profile.release]`/
/// `[dependencies]` of the official `Cargo.toml` heredoc.
fn parse_embedded_cargo_toml(text: &str) -> Result<EmbeddedManifest> {
    let doc = text
        .parse::<DocumentMut>()
        .map_err(|e| usage(format!("embedded Cargo.toml does not parse: {e}")))?;
    let edition = doc
        .get("package")
        .and_then(|p| p.get("edition"))
        .and_then(Item::as_str)
        .ok_or_else(|| usage("embedded Cargo.toml has no `package.edition`"))?
        .to_owned();
    let release_lto = doc
        .get("profile")
        .and_then(|p| p.get("release"))
        .and_then(|r| r.get("lto"))
        .and_then(Item::as_value)
        .map(toml_value_to_json)
        .ok_or_else(|| usage("embedded Cargo.toml has no `profile.release.lto`"))?;
    let deps_table = doc
        .get("dependencies")
        .and_then(Item::as_table_like)
        .ok_or_else(|| usage("embedded Cargo.toml has no `[dependencies]`"))?;
    let mut deps = Vec::new();
    for (key, item) in deps_table.iter() {
        deps.push(parse_dep(key, item)?);
    }
    if deps.is_empty() {
        return Err(usage("embedded Cargo.toml `[dependencies]` is empty"));
    }
    Ok(EmbeddedManifest {
        edition,
        release_lto,
        deps,
    })
}

/// One `[dependencies]` entry: `"=x.y.z"` or an inline table with an
/// exact `version`, optional `features`, optional `default-features`.
/// `git`/`path`/`workspace` sources are refused outright.
fn parse_dep(name: &str, item: &Item) -> Result<OfficialDep> {
    let value = item
        .as_value()
        .ok_or_else(|| usage(format!("dependency `{name}` is not a value")))?;
    let (req, features, default_features) = match value {
        Value::String(s) => (s.value().as_str(), Vec::new(), true),
        Value::InlineTable(t) => {
            for forbidden in ["git", "path", "workspace"] {
                if t.contains_key(forbidden) {
                    return Err(usage(format!(
                        "dependency `{name}` uses forbidden `{forbidden}` source"
                    )));
                }
            }
            let req = t.get("version").and_then(|v| v.as_str()).ok_or_else(|| {
                usage(format!("dependency `{name}` has no `version` requirement"))
            })?;
            let features = t
                .get("features")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let default_features = t
                .get("default-features")
                .and_then(toml_edit::Value::as_bool)
                .unwrap_or(true);
            (req, features, default_features)
        }
        _ => {
            return Err(usage(format!(
                "dependency `{name}` has unsupported value form"
            )));
        }
    };
    let Some(version) = req.strip_prefix('=') else {
        return Err(usage(format!(
            "dependency `{name}` requirement `{req}` is not exact (`=x.y.z`)"
        )));
    };
    if !valid_exact_version(version) {
        return Err(usage(format!(
            "dependency `{name}` version `{version}` is not x.y.z"
        )));
    }
    Ok(OfficialDep {
        name: name.to_owned(),
        version: version.to_owned(),
        features,
        default_features,
    })
}

/// `[build] rustflags` string array from the embedded
/// `.cargo/config.toml` heredoc.
fn parse_cargo_config_rustflags(text: &str) -> Result<Vec<String>> {
    let doc = text
        .parse::<DocumentMut>()
        .map_err(|e| usage(format!("embedded .cargo/config.toml does not parse: {e}")))?;
    let rustflags = doc
        .get("build")
        .and_then(|b| b.get("rustflags"))
        .and_then(Item::as_array)
        .ok_or_else(|| usage("embedded config.toml has no `build.rustflags` array"))?;
    Ok(rustflags
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect())
}

/// `x.y.z` with an optional pre-release/build suffix — the exact
/// shape every official `=x.y.z` requirement uses.
fn valid_exact_version(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// String→string entries of an optional TOML table (`environment`
/// is 任意 in the official schema; absent means no overrides).
fn table_str_map(item: Option<&Item>) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    if let Some(table) = item.and_then(Item::as_table_like) {
        for (key, value) in table.iter() {
            match value.as_str() {
                Some(s) => {
                    out.insert(key.to_owned(), s.to_owned());
                }
                None => {
                    return Err(usage(format!(
                        "official TOML `environment.{key}` is not a string"
                    )));
                }
            }
        }
    }
    Ok(out)
}

/// String array from a TOML item (`execution`).
fn string_array(item: Option<&Item>, what: &str) -> Result<Vec<String>> {
    item.and_then(Item::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .ok_or_else(|| usage(format!("official TOML has no `{what}` string array")))
}

/// Converts a `toml_edit` scalar to `serde_json::Value` (lto may be
/// bool or string depending on the official declaration).
fn toml_value_to_json(value: &Value) -> serde_json::Value {
    match value {
        Value::Boolean(b) => serde_json::Value::Bool(*b.value()),
        Value::String(s) => serde_json::Value::String(s.value().clone()),
        Value::Integer(i) => serde_json::Value::from(*i.value()),
        Value::Float(f) => serde_json::json!(f.value()),
        _ => serde_json::Value::Null,
    }
}

#[cfg(test)]
mod tests;
