use std::collections::BTreeMap;

use toml_edit::{DocumentMut, Item, TableLike};

use crate::error::Result;

use super::invalid;

pub(super) struct Definition<'a> {
    pub version: String,
    pub manifest: String,
    pub lock_url: String,
    pub digest: String,
    pub cfg: &'a str,
}

pub(super) fn parse_definition(text: &str) -> Result<Definition<'static>> {
    let doc = document(text, "construction definition")?;
    let install = doc
        .get("install")
        .and_then(Item::as_str)
        .ok_or_else(|| invalid("missing install declaration"))?;
    let version = doc
        .get("display")
        .and_then(Item::as_str)
        .and_then(display_version)
        .ok_or_else(|| invalid("unrecognized Rust language display"))?;
    if doc.get("language").and_then(Item::as_str) != Some("Rust")
        || one(install
            .lines()
            .filter_map(|line| line.strip_prefix("rust_version=")))
            != Some(version)
        || one(install
            .lines()
            .filter_map(|line| line.strip_prefix("rust_channel=")))
            != Some(version)
    {
        return Err(invalid(
            "display, installed compiler and Cargo release disagree",
        ));
    }
    let config = document(heredoc(install, ".cargo/config.toml")?, "Cargo config")?;
    let build = table(&config, "build")?;
    let flags = build
        .get("rustflags")
        .and_then(Item::as_array)
        .ok_or_else(|| invalid("missing Rust cfg flags"))?;
    if config.as_table().len() != 1
        || build.len() != 1
        || flags.len() != 2
        || flags.get(0).and_then(toml_edit::Value::as_str) != Some("--cfg")
        || flags.get(1).and_then(toml_edit::Value::as_str) != Some("atcoder")
    {
        return Err(invalid("unrecognized Cargo cfg declaration"));
    }
    let lock_url = one(install.lines().filter_map(|line| {
        line.strip_prefix("curl ")?
            .strip_suffix(" -fO")
            .filter(|url| url.ends_with("/Cargo.lock"))
    }))
    .ok_or_else(|| invalid("missing or ambiguous Cargo.lock reference"))?;
    Ok(Definition {
        version: version.to_owned(),
        manifest: heredoc(install, "Cargo.toml")?.to_owned(),
        lock_url: lock_url.to_owned(),
        digest: super::sha256(text.as_bytes()),
        cfg: "atcoder",
    })
}

fn heredoc<'a>(install: &'a str, path: &str) -> Result<&'a str> {
    let header = format!("\ncat > ./{path} << EOF\n");
    let tail = one(install.split(&header).skip(1))
        .ok_or_else(|| invalid(format!("missing or ambiguous declaration for {path}")))?;
    let (content, _) = tail
        .split_once("\nEOF\n")
        .ok_or_else(|| invalid(format!("unterminated declaration for {path}")))?;
    Ok(content)
}

pub(super) fn document(text: &str, description: &str) -> Result<DocumentMut> {
    text.parse()
        .map_err(|_| invalid(format!("invalid TOML in {description}")))
}

pub(super) fn table<'a>(doc: &'a DocumentMut, key: &str) -> Result<&'a dyn TableLike> {
    doc.get(key)
        .and_then(Item::as_table_like)
        .ok_or_else(|| invalid(format!("missing [{key}]")))
}

pub(super) fn manifest_versions(doc: &DocumentMut) -> Result<BTreeMap<String, String>> {
    if doc
        .iter()
        .any(|(key, _)| !matches!(key, "package" | "dependencies" | "profile"))
    {
        return Err(invalid("unexpected manifest table"));
    }
    let package = table(doc, "package")?;
    if package
        .iter()
        .any(|(key, _)| !matches!(key, "name" | "version" | "edition" | "publish"))
        || !matches!(
            package.get("edition").and_then(Item::as_str),
            Some("2015" | "2018" | "2021" | "2024")
        )
    {
        return Err(invalid("unexpected package keys or edition"));
    }
    dependency_versions(table(doc, "dependencies")?)
}

pub(super) fn dependency_versions(
    dependencies: &dyn TableLike,
) -> Result<BTreeMap<String, String>> {
    dependencies
        .iter()
        .map(|(name, item)| {
            if !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                || name.is_empty()
            {
                return Err(invalid("invalid dependency name"));
            }
            let exact = if let Some(dep) = item.as_inline_table() {
                if dep
                    .iter()
                    .any(|(key, _)| !matches!(key, "version" | "features" | "default-features"))
                    || dep
                        .get("default-features")
                        .is_some_and(|v| v.as_bool().is_none())
                    || dep.get("features").is_some_and(|v| {
                        v.as_array()
                            .is_none_or(|a| a.iter().any(|v| v.as_str().is_none_or(str::is_empty)))
                    })
                {
                    return Err(invalid(format!("unsupported declaration for {name}")));
                }
                dep.get("version").and_then(toml_edit::Value::as_str)
            } else {
                item.as_str()
            };
            let version = exact
                .and_then(|v| v.strip_prefix('='))
                .filter(|v| exact_version(v))
                .ok_or_else(|| invalid(format!("missing exact version for {name}")))?;
            Ok((name.to_owned(), version.to_owned()))
        })
        .collect()
}

pub(super) fn display_version(display: &str) -> Option<&str> {
    display
        .trim()
        .strip_prefix("Rust (rustc ")?
        .strip_suffix(')')
        .filter(|s| exact_version(s))
}

pub(crate) fn exact_version(version: &str) -> bool {
    let mut parts = version.split('.');
    (0..3).all(|_| {
        parts
            .next()
            .is_some_and(|p| p.parse::<u64>().is_ok_and(|n| n.to_string() == p))
    }) && parts.next().is_none()
}

pub(super) fn one<T>(mut iter: impl Iterator<Item = T>) -> Option<T> {
    let item = iter.next()?;
    iter.next().is_none().then_some(item)
}
