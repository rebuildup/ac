//! Per-unit filesystem layout resolution (issue #522).
//!
//! A work unit's stable identity lives in its `unit.json` binding; the
//! concrete locations of its source, cases, config, analysis assets,
//! package manifest, and bin target are derived here so every consumer
//! (runner, watcher, TUI, submit, case discovery) resolves the same
//! [`UnitPaths`] instead of re-deriving `problem_dir` joins.
//!
//! Two layouts exist:
//!
//! - [`UnitLayout::PerProblem`] — the pre-#522 layout: each unit is its
//!   own directory holding `Cargo.toml`, `src/`, `testcases/`,
//!   `analysis/`, `problem.toml`, and `.ac/unit.json`.
//! - [`UnitLayout::SinglePackage`] — the #522 default for new Algorithm
//!   workspaces: one Cargo package per contest workspace with
//!   `src/<unit>.rs` (or adopted `src/bin/<unit>.rs`),
//!   `testcases/<unit>/`, and per-unit records under `.ac/units/<unit>/`.

use std::path::{Path, PathBuf};

use crate::work_unit::{self, LocatedBinding};

/// Filesystem layout a unit's assets follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnitLayout {
    /// Legacy per-problem directory layout.
    PerProblem,
    /// Single Cargo package shared by all units of the workspace.
    SinglePackage,
}

/// Resolved filesystem locations of one work unit. Every path is
/// absolute; `meta_dir` is the directory that owns the unit's
/// human-editable config (`problem.toml`, `spec.toml`) and analysis
/// output, `record_dir` owns the `unit.json` binding record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitPaths {
    /// Unit label (workspace metadata / CLI selector name).
    pub name: String,
    /// Layout the unit's assets follow.
    pub layout: UnitLayout,
    /// Workspace root the unit belongs to. For [`UnitLayout::PerProblem`]
    /// this is the directory that contains `<name>/`; for
    /// [`UnitLayout::SinglePackage`] it is the shared package root. For
    /// standalone units (no workspace) it equals `unit_root`.
    pub workspace_root: PathBuf,
    /// Problem-directory-equivalent root reported to clients and used
    /// as run/automation cwd: `<ws>/<name>` for per-problem units, the
    /// shared workspace root for single-package units.
    pub unit_root: PathBuf,
    /// Directory owning the unit's config and analysis assets:
    /// the unit directory itself for per-problem units,
    /// `<ws>/.ac/units/<name>` for single-package units.
    pub meta_dir: PathBuf,
    /// Directory holding this unit's `unit.json` record.
    pub record_dir: PathBuf,
    /// Editable solution source file (may not exist yet).
    pub source: PathBuf,
    /// Case root owning this unit's `.in`/`.out` cases and the
    /// `samples/`/`system/`/`generated/`/`interactive/` subtrees.
    pub case_root: PathBuf,
    /// Package `Cargo.toml` the unit builds through.
    pub manifest: PathBuf,
    /// Cargo `[[bin]]` target name, when the unit is one binary of a
    /// shared package (or a named bin of a legacy manifest).
    pub bin: Option<String>,
    /// `[package] name` of `manifest`, when it declares one.
    pub package: Option<String>,
}

impl UnitPaths {
    /// `<meta_dir>/analysis` — spec projections, bounds, io skeletons.
    #[must_use]
    pub fn analysis_dir(&self) -> PathBuf {
        self.meta_dir.join("analysis")
    }

    /// `<meta_dir>/problem.toml` — human-editable unit settings.
    #[must_use]
    pub fn problem_toml(&self) -> PathBuf {
        self.meta_dir.join("problem.toml")
    }

    /// `<meta_dir>/spec.toml` — human-editable manual spec.
    #[must_use]
    pub fn spec_toml(&self) -> PathBuf {
        self.meta_dir.join("spec.toml")
    }
}

/// Workspace layout declared by `<root>/.ac/workspace.json`, falling
/// back to filesystem evidence when metadata is absent: a root
/// `Cargo.toml` that is itself a `[package]` (not a virtual
/// `[workspace]`) with `src/` or `.ac/units/` means single-package;
/// per-problem directories mean the legacy layout.
#[must_use]
pub fn workspace_layout(workspace_root: &Path) -> UnitLayout {
    let meta_path = workspace_root.join(".ac").join("workspace.json");
    if let Ok(text) = std::fs::read_to_string(&meta_path) {
        if let Ok(meta) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(layout) = meta.get("layout").and_then(serde_json::Value::as_str) {
                return match layout {
                    "single_package" => UnitLayout::SinglePackage,
                    _ => UnitLayout::PerProblem,
                };
            }
        }
    }
    detect_layout(workspace_root)
}

/// Filesystem-only layout detection (no metadata required).
fn detect_layout(workspace_root: &Path) -> UnitLayout {
    let manifest = workspace_root.join("Cargo.toml");
    let is_package = std::fs::read_to_string(&manifest)
        .is_ok_and(|text| text.lines().any(|line| line.trim() == "[package]"));
    if is_package
        && (workspace_root.join("src").is_dir()
            || work_unit::shared_units_dir(workspace_root).is_dir())
    {
        return UnitLayout::SinglePackage;
    }
    UnitLayout::PerProblem
}

/// Resolves the [`UnitPaths`] of unit `name` inside `workspace_root`.
///
/// Per-problem detection wins when `<ws>/<name>/` is a real directory
/// (legacy workspaces and adopted cargo-compete trees keep working);
/// otherwise the single-package conventions apply when evidence exists
/// (`src/<name>.rs`, `src/bin/<name>.rs`, `testcases/<name>/`,
/// `.ac/units/<name>/`, or a `single_package` workspace metadata
/// layout). Returns `None` when neither layout accounts for `name`.
#[must_use]
pub fn unit_paths(workspace_root: &Path, name: &str) -> Option<UnitPaths> {
    let workspace_root = crate::paths::canonicalize(workspace_root);
    let unit_dir = workspace_root.join(name);
    if unit_dir.is_dir() {
        return Some(per_problem_paths(&workspace_root, name));
    }
    let single = workspace_layout(&workspace_root) == UnitLayout::SinglePackage
        || work_unit::shared_unit_record_dir(&workspace_root, name).is_dir()
        || workspace_root
            .join("src")
            .join(format!("{name}.rs"))
            .is_file()
        || workspace_root
            .join("src")
            .join("bin")
            .join(format!("{name}.rs"))
            .is_file()
        || workspace_root.join("testcases").join(name).is_dir();
    if single {
        return Some(single_package_paths(&workspace_root, name));
    }
    None
}

/// [`UnitPaths`] for a standalone unit directory — a work unit with no
/// contest workspace around it (sessionless local units, #504). `unit_dir`
/// is the unit directory itself; it acts as its own workspace root and
/// problem directory under the per-problem conventions.
#[must_use]
pub fn standalone_paths(unit_dir: &Path, name: &str) -> UnitPaths {
    let unit_dir = crate::paths::canonicalize(unit_dir);
    let source = if unit_dir.join("src/main.rs").is_file() {
        unit_dir.join("src/main.rs")
    } else if unit_dir.join("main.rs").is_file() {
        unit_dir.join("main.rs")
    } else {
        unit_dir.join("src/main.rs")
    };
    let manifest = unit_dir.join("Cargo.toml");
    let package = manifest_package_name(&manifest);
    UnitPaths {
        name: name.to_owned(),
        layout: UnitLayout::PerProblem,
        workspace_root: unit_dir.clone(),
        unit_root: unit_dir.clone(),
        meta_dir: unit_dir.clone(),
        record_dir: work_unit::unit_record_dir(&unit_dir),
        source,
        case_root: unit_dir.join("testcases"),
        manifest,
        bin: package.clone(),
        package,
    }
}

/// [`UnitPaths`] under explicit layout conventions, without filesystem
/// probing — the fallback when [`unit_paths`] finds no evidence but the
/// caller already knows the layout (e.g. `workspace.json`).
#[must_use]
pub fn layout_paths(workspace_root: &Path, name: &str, layout: UnitLayout) -> UnitPaths {
    let workspace_root = crate::paths::canonicalize(workspace_root);
    match layout {
        UnitLayout::PerProblem => per_problem_paths(&workspace_root, name),
        UnitLayout::SinglePackage => single_package_paths(&workspace_root, name),
    }
}

/// [`UnitPaths`] derived from a located binding: shared units carry
/// their package/case/config locations in `source`, legacy units fall
/// back to the per-problem conventions under `unit_root`.
#[must_use]
pub fn paths_for_located(located: &LocatedBinding) -> UnitPaths {
    let name = located.unit_name().unwrap_or_else(|| {
        located
            .unit_root
            .file_name()
            .map_or_else(|| "unit".to_owned(), |n| n.to_string_lossy().into_owned())
    });
    let shared = located.record_dir != work_unit::unit_record_dir(&located.unit_root);
    if shared {
        if let Some(source) = &located.binding.source {
            let project_root = crate::paths::ProjectPaths::discover(&located.unit_root)
                .map_or_else(|_| located.unit_root.clone(), |paths| paths.root);
            let join = |rel: &Path| project_root.join(rel);
            let manifest = source
                .manifest
                .as_ref()
                .map_or_else(|| located.unit_root.join("Cargo.toml"), |m| join(m));
            let case_root = source.case_root.as_ref().map_or_else(
                || located.unit_root.join("testcases").join(&name),
                |rel| join(rel),
            );
            return UnitPaths {
                name,
                layout: UnitLayout::SinglePackage,
                workspace_root: located.unit_root.clone(),
                unit_root: located.unit_root.clone(),
                meta_dir: located.record_dir.clone(),
                record_dir: located.record_dir.clone(),
                source: join(&source.path),
                case_root,
                package: manifest_package_name(&manifest),
                manifest,
                bin: source.bin.clone(),
            };
        }
        // A shared-layout record without a source binding still owns
        // its record area; derive the conventional locations.
        return single_package_paths(&located.unit_root, &name);
    }
    // Legacy per-problem unit: `unit_root` is the unit directory
    // itself, so the containing workspace root is its parent.
    let workspace_root = located
        .unit_root
        .parent()
        .map_or_else(|| located.unit_root.clone(), Path::to_path_buf);
    per_problem_paths(&workspace_root, &name)
}

fn per_problem_paths(workspace_root: &Path, name: &str) -> UnitPaths {
    let unit_root = workspace_root.join(name);
    let source = if unit_root.join("src/main.rs").is_file() {
        unit_root.join("src/main.rs")
    } else if unit_root.join("main.rs").is_file() {
        unit_root.join("main.rs")
    } else {
        unit_root.join("src/main.rs")
    };
    let manifest = unit_root.join("Cargo.toml");
    let package = manifest_package_name(&manifest);
    UnitPaths {
        name: name.to_owned(),
        layout: UnitLayout::PerProblem,
        workspace_root: workspace_root.to_path_buf(),
        unit_root: unit_root.clone(),
        meta_dir: unit_root.clone(),
        record_dir: work_unit::unit_record_dir(&unit_root),
        source,
        case_root: unit_root.join("testcases"),
        manifest,
        bin: package.clone(),
        package,
    }
}

fn single_package_paths(workspace_root: &Path, name: &str) -> UnitPaths {
    let direct = workspace_root.join("src").join(format!("{name}.rs"));
    let binned = workspace_root
        .join("src")
        .join("bin")
        .join(format!("{name}.rs"));
    let source = if direct.is_file() {
        direct
    } else if binned.is_file() {
        binned
    } else {
        direct
    };
    let manifest = workspace_root.join("Cargo.toml");
    let package = manifest_package_name(&manifest);
    let record_dir = work_unit::shared_unit_record_dir(workspace_root, name);
    UnitPaths {
        name: name.to_owned(),
        layout: UnitLayout::SinglePackage,
        workspace_root: workspace_root.to_path_buf(),
        unit_root: workspace_root.to_path_buf(),
        meta_dir: record_dir.clone(),
        record_dir,
        source,
        case_root: workspace_root.join("testcases").join(name),
        manifest,
        bin: Some(name.to_owned()),
        package,
    }
}

/// `[package] name = "..."` of a Cargo manifest, when present.
fn manifest_package_name(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut in_package = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            continue;
        }
        if in_package {
            if let Some(rest) = trimmed.strip_prefix("name") {
                if let Some(value) = rest.trim_start().strip_prefix('=') {
                    let value = value.trim();
                    return value
                        .strip_prefix('"')
                        .and_then(|v| v.strip_suffix('"'))
                        .map(str::to_owned);
                }
            }
        }
    }
    None
}
