//! Read-only manifest, lock and local registry diagnostics.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::json;
use toml_edit::{DocumentMut, Item};

use crate::error::{AppError, Result, io};
use crate::state::WorkspaceRoot;
use crate::workspace::boundary::reject_linked_components;

use super::super::{Check, PROBE_TIMEOUT, output_bounded, without_tool_install};

pub(super) fn checks(
    root: &WorkspaceRoot,
    dir: &Path,
    can_probe_cargo: bool,
) -> Result<Vec<Check>> {
    let manifest_path = dir.join("Cargo.toml");
    let manifest = read_doc(dir, &manifest_path)?;
    let package_name = manifest
        .get("package")
        .and_then(|package| package.get("name"))
        .and_then(Item::as_str)
        .ok_or_else(|| AppError::usage("contest manifest has no package name"))?;
    let (desired, expected_lock) = crate::rust_env::expected_cargo_files(root, package_name)?;
    let expected = direct_dependencies(&desired);
    let actual = direct_dependencies(&manifest);
    let changed: Vec<_> = expected
        .keys()
        .chain(actual.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|name| expected.get(*name) != actual.get(*name))
        .copied()
        .collect();

    let manifest_result = if changed.is_empty() {
        Check::ok(
            "rust-dependencies",
            format!("{} configured direct dependencies", actual.len()),
        )
    } else {
        Check::warn(
            "rust-dependencies",
            format!(
                "different versions, features or entries from the workspace selection: {}",
                changed.join(", ")
            ),
        )
    };
    let mut rows = vec![manifest_result.with_data(json!({"changed_dependencies": changed}))];

    let path = dir.join("Cargo.lock");
    reject_linked_components(dir, &path)?;
    if !path.is_file() {
        rows.push(Check::warn("rust-lock", "Cargo.lock is missing".to_owned()));
        return Ok(rows);
    }
    let actual_lock = read_doc(dir, &path)?;
    let lock_matches = expected_lock.as_ref().map_or_else(
        || {
            crate::rust_env::lock_matches_selection(&manifest, &desired, &actual_lock.to_string())
                .is_ok()
        },
        |expected| resolved(&actual_lock) == resolved(expected),
    );
    rows.push(if lock_matches {
        Check::ok(
            "rust-lock",
            "resolved packages match the selected environment".to_owned(),
        )
    } else {
        Check::warn(
            "rust-lock",
            "resolved packages differ from the selected environment".to_owned(),
        )
    });

    if can_probe_cargo {
        rows.push(offline_status(dir));
    }
    Ok(rows)
}

fn read_doc(dir: &Path, path: &Path) -> Result<DocumentMut> {
    reject_linked_components(dir, path)?;
    let text = fs::read_to_string(path).map_err(|error| io(path, error))?;
    text.parse().map_err(|error| io(path, error))
}

#[derive(PartialEq, Eq)]
struct Dependency<'a> {
    version: Option<&'a str>,
    features: BTreeSet<&'a str>,
    default_features: bool,
    extra_fields: BTreeSet<(&'a str, String)>,
}

fn direct_dependencies(manifest: &DocumentMut) -> BTreeMap<&str, Dependency<'_>> {
    let dependencies = manifest.get("dependencies").and_then(Item::as_table_like);
    dependencies
        .into_iter()
        .flat_map(|table| table.iter())
        .map(|(name, entry)| {
            let table = entry.as_table_like();
            let version = entry.as_str().or_else(|| table?.get("version")?.as_str());
            let features = table
                .and_then(|t| t.get("features"))
                .and_then(Item::as_array);
            let features = features
                .into_iter()
                .flat_map(|array| array.iter())
                .filter_map(toml_edit::Value::as_str)
                .collect();
            let default_features = table
                .and_then(|t| t.get("default-features"))
                .and_then(Item::as_bool)
                .unwrap_or(true);
            let extra_fields = table
                .into_iter()
                .flat_map(|t| t.iter())
                .filter(|(key, _)| !matches!(*key, "version" | "features" | "default-features"))
                .map(|(key, val)| (key, val.to_string().trim().to_owned()))
                .collect();
            (
                name,
                Dependency {
                    version,
                    features,
                    default_features,
                    extra_fields,
                },
            )
        })
        .collect()
}

/// Include registry origins, checksums and resolved edges, ignoring ordering.
fn resolved(lock: &DocumentMut) -> BTreeSet<Vec<&str>> {
    lock.get("package")
        .and_then(Item::as_array_of_tables)
        .into_iter()
        .flat_map(|arr| arr.iter())
        .map(|p| {
            let mut fields: Vec<_> = ["name", "version", "source", "checksum"]
                .iter()
                .map(|field| p.get(field).and_then(Item::as_str).unwrap_or_default())
                .collect();
            let edges = p.get("dependencies").and_then(Item::as_array);
            let edges: BTreeSet<_> = edges
                .into_iter()
                .flat_map(|arr| arr.iter())
                .filter_map(toml_edit::Value::as_str)
                .collect();
            fields.extend(edges);
            fields
        })
        .collect()
}

fn offline_status(dir: &Path) -> Check {
    let mut cmd = Command::new("cargo");
    let cmd = without_tool_install(
        cmd.current_dir(dir)
            .args(["fetch", "--offline", "--locked"]),
    );
    match output_bounded(cmd, PROBE_TIMEOUT) {
        Ok(Some(output)) if output.status.success() => Check::ok(
            "rust-cache",
            "locked dependencies are available offline".to_owned(),
        ),
        Ok(Some(output)) => {
            let err = String::from_utf8_lossy(&output.stderr);
            if err.contains("needs to be updated") {
                Check::warn(
                    "rust-cache",
                    "the lockfile needs updating before offline verification".to_owned(),
                )
            } else if err.contains("no matching package named")
                || err.contains("failed to download")
                || err.contains("--offline was specified")
            {
                let detail = err
                    .lines()
                    .find(|line| line.starts_with("error:"))
                    .unwrap_or_default();
                Check::warn(
                    "rust-cache",
                    format!(
                        "locked dependencies are missing locally; run atc test --prepare --dependencies-only for this contest ({detail})"
                    ),
                )
            } else {
                let detail = err
                    .lines()
                    .find(|line| line.starts_with("error:"))
                    .unwrap_or_default();
                Check::warn(
                    "rust-cache",
                    format!("Cargo could not verify offline availability ({detail})"),
                )
            }
        }
        _ => Check::warn(
            "rust-cache",
            "Cargo did not complete the offline cache check".to_owned(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_comparison_considers_versions_and_features_in_any_order() {
        let manifest = |features| {
            format!(
                "[dependencies]\nproconio = {{ version = \"=0.5.0\", features = {features} }}\n"
            )
            .parse::<DocumentMut>()
            .unwrap()
        };
        let left = manifest(r#"["derive", "test"]"#);
        let reordered = manifest(r#"["test", "derive"]"#);
        let missing = manifest(r#"["test"]"#);
        assert!(direct_dependencies(&left) == direct_dependencies(&reordered));
        assert!(direct_dependencies(&left) != direct_dependencies(&missing));
    }

    #[test]
    fn lock_comparison_detects_a_changed_indirect_package() {
        let lock = |version| {
            format!("[[package]]\nname = \"syn\"\nversion = \"{version}\"\n")
                .parse::<DocumentMut>()
                .unwrap()
        };
        assert_ne!(resolved(&lock("2.0.0")), resolved(&lock("2.0.1")));
    }
}
