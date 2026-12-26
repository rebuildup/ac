use std::collections::{BTreeMap, BTreeSet};

use toml_edit::{Item, Table};

use crate::error::Result;

use super::{declaration, invalid};

const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";

pub(super) fn validate(
    text: &str,
    root: (&str, &str),
    direct: &BTreeMap<String, String>,
) -> Result<()> {
    let doc = declaration::document(text, "Cargo.lock")?;
    if doc.as_table().len() != 2 || doc.get("version").and_then(Item::as_integer) != Some(4) {
        return Err(invalid("expected Cargo.lock format 4"));
    }
    let packages = doc
        .get("package")
        .and_then(Item::as_array_of_tables)
        .ok_or_else(|| invalid("missing Cargo.lock packages"))?;
    let mut versions: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut root_package = None;
    for package in packages {
        let id = (field(package, "name")?, field(package, "version")?);
        if package.iter().any(|(key, _)| {
            !matches!(
                key,
                "name" | "version" | "source" | "checksum" | "dependencies"
            )
        }) || !id
            .0
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || !id
                .1
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'+'))
        {
            return Err(invalid("unexpected Cargo.lock package entry"));
        }
        if id == root && !package.contains_key("source") && !package.contains_key("checksum") {
            if root_package.replace(package).is_some() {
                return Err(invalid("duplicate Cargo.lock root"));
            }
        } else if field(package, "source")? != REGISTRY
            || !hex(field(package, "checksum")?, 64)
            || !versions.entry(id.0).or_default().insert(id.1)
        {
            return Err(invalid(
                "unexpected source, checksum, or duplicate in Cargo.lock",
            ));
        }
    }
    let root_package =
        root_package.ok_or_else(|| invalid("Cargo.lock is missing the manifest root package"))?;
    for package in packages {
        let dependencies = dependency_refs(package, &versions)?;
        if std::ptr::eq(package, root_package)
            && (dependencies.len() != direct.len()
                || dependencies.iter().any(|(name, version)| {
                    direct
                        .get(*name)
                        .is_none_or(|expected| expected != *version)
                }))
        {
            return Err(invalid(
                "Cargo.lock root dependencies differ from the construction manifest",
            ));
        }
    }
    Ok(())
}

fn field<'a>(table: &'a Table, key: &str) -> Result<&'a str> {
    table
        .get(key)
        .and_then(Item::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("missing Cargo.lock package {key}")))
}

fn dependency_refs<'a>(
    package: &'a Table,
    versions: &BTreeMap<&str, BTreeSet<&'a str>>,
) -> Result<BTreeSet<(&'a str, &'a str)>> {
    let Some(deps) = package.get("dependencies") else {
        return Ok(BTreeSet::new());
    };
    let deps = deps
        .as_array()
        .ok_or_else(|| invalid("invalid Cargo.lock dependency array"))?;
    let mut resolved = BTreeSet::new();
    for reference in deps {
        let reference = reference
            .as_str()
            .ok_or_else(|| invalid("invalid Cargo.lock dependency reference"))?;
        let (name, version) = reference
            .split_once(' ')
            .map_or((reference, None), |(n, v)| (n, Some(v)));
        let found = versions.get(name).and_then(|available| match version {
            Some(version) => available.get(version).copied(),
            None => declaration::one(available.iter().copied()),
        });
        let version =
            found.ok_or_else(|| invalid(format!("unresolved Cargo.lock dependency {name}")))?;
        resolved.insert((name, version));
    }
    if resolved.len() != deps.len() {
        return Err(invalid("duplicate Cargo.lock dependency reference"));
    }
    Ok(resolved)
}

pub(super) fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
