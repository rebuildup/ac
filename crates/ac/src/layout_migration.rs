//! Explicit, non-destructive migration of per-problem workspaces to the
//! single-package layout (issue #522).
//!
//! A workspace generated before #522 keeps one Cargo package per problem
//! directory (`<unit>/Cargo.toml`, `<unit>/src/main.rs`,
//! `<unit>/testcases/`, `<unit>/analysis/`, `<unit>/.ac/unit.json`) under a
//! virtual root manifest. [`migrate_layout`] rewrites that tree into the
//! #522 layout — `src/<unit>.rs`, `testcases/<unit>/`,
//! `.ac/units/<unit>/`, one root `[package]` manifest — without deleting
//! or overwriting user files:
//!
//! - every relocated file is *moved* (rename), never copied or deleted;
//!   the leftover per-problem directory (manifests, `target/`, misc)
//!   moves intact into the backup directory;
//! - destination paths that already exist with different content are
//!   reported as conflicts and abort the migration before any write;
//! - `.ac/workspace.json` gains `"layout": "single_package"`, unit
//!   bindings are rewritten under `.ac/units/<unit>/unit.json` keeping
//!   their `unit_id`, and `analysis/`/`problem.toml`/`spec.toml` move to
//!   the per-unit record area;
//! - the workspace `.ac/automation.json` records stay keyed by problem
//!   key, so `test_history`/generation history survives. Source digests
//!   are path-sensitive, so the first post-migration watcher scan queues
//!   one fresh generation per unit — a deliberate, documented recompute,
//!   never a loss;
//! - a journal plus before-images of `Cargo.toml`/`workspace.json` are
//!   written into the backup directory for manual rollback (git is the
//!   recommended rollback; see `docs/migration.md`);
//! - the root manifest rewrite preserves build semantics instead of
//!   regenerating from the project template alone: dependency specs
//!   from every unit manifest, the template, and the old root manifest
//!   are merged per section (features union, identical requirements
//!   collapse), `edition`/`rust-version` must agree across units,
//!   `[profile.*]`/`[patch.*]`/`[replace]` tables are carried verbatim,
//!   and declarations the single package cannot honor — build scripts,
//!   lib targets, per-unit features, extra cargo targets, divergent
//!   `[[bin]]` paths, workspace-inherited deps — are plan conflicts
//!   that refuse the migration before any write. For user-managed
//!   `[package]` roots, already-satisfied deps are kept verbatim,
//!   missing ones are appended, and stale `[[bin]]` paths are
//!   rewritten to the new source locations.
//!
//! Bare invocation previews; [`MigrateOptions::apply`] performs.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};

use ac_services::paths::ProjectPaths;
use ac_services::problem_ref::ProblemRef;
use ac_services::work_unit::{
    self, OfficialAttachment, SourceBinding, UNIT_FORMAT_VERSION, UnitKind, WorkUnitBinding,
    derive_unit_id, relative_unit_path,
};

use crate::workspace::{self, WorkspaceError, WorkspaceLayout, WorkspaceMeta};

/// Options for [`migrate_layout`].
#[derive(Clone, Debug, Default)]
pub struct MigrateOptions {
    /// `false` (default) computes and returns the plan without touching
    /// the filesystem; `true` executes it.
    pub apply: bool,
    /// Backup root for moved unit directories and rollback artifacts.
    /// Defaults to `<workspace>/.ac/migration/<timestamp>`; may point
    /// outside the workspace (e.g. a sibling directory).
    pub backup_dir: Option<PathBuf>,
}

/// One planned file relocation (workspace-absolute paths).
#[derive(Clone, Debug, Serialize)]
pub struct PlannedMove {
    /// Current absolute path (inside a per-problem unit directory).
    pub from: PathBuf,
    /// Target absolute path under the single-package layout.
    pub to: PathBuf,
}

/// Per-unit migration summary for preview/report output.
#[derive(Clone, Debug, Serialize)]
pub struct PlannedUnit {
    /// Official task screen name (`abc351_a`).
    pub task: String,
    /// Unit label / directory name (`a`).
    pub unit: String,
    /// Old workspace-relative source path, when one existed.
    pub source_from: Option<String>,
    /// New workspace-relative source path, when the unit has a source.
    pub source_to: Option<String>,
    /// Old binding record path, when a persisted `unit.json` existed.
    pub record_from: Option<PathBuf>,
    /// New binding record path (`.ac/units/<unit>/unit.json`).
    pub record_to: PathBuf,
    /// `unit_id` the migrated binding keeps (stable identity).
    pub unit_id: String,
    /// SHA-256 of the source bytes before the move — identical after,
    /// proving content preservation (paths, not bytes, change).
    pub source_sha256: Option<String>,
}

/// What happens to the root `Cargo.toml`.
#[derive(Clone, Debug, Serialize)]
pub struct ManifestPlan {
    /// `rewrite` (ac-generated or absent), `append_bins` (user-managed
    /// `[package]` manifest gaining `[[bin]]` entries),
    /// `merge_dependencies` (user-managed manifest already covers every
    /// bin but gains dependency entries), or `keep`.
    pub action: String,
    /// `[[bin]]` entries the migration ensures exist (rewrite writes
    /// every Rust unit; append adds only the missing ones).
    pub bins: Vec<BinSpec>,
    /// Human-readable note (e.g. bins left to cargo autodiscovery).
    pub note: Option<String>,
    /// Dependency entries written into the merged manifest, keyed by
    /// TOML section (`dependencies`, `dev-dependencies`,
    /// `build-dependencies`). `rewrite` carries the fully merged set
    /// (unit manifests + project template + old root tables);
    /// `append_bins`/`merge_dependencies` carry only the entries the
    /// user-managed manifest does not already satisfy.
    pub dependencies: BTreeMap<String, Vec<DependencyEntry>>,
    /// `[package] edition` resolved across the unit manifests; `None`
    /// when no unit manifest contributed one (rewrite keeps `2021`).
    pub edition: Option<String>,
    /// `rust-version` when every contributing manifest agrees on one.
    pub rust_version: Option<String>,
    /// Verbatim TOML table snippets (`[profile.*]`/`[patch.*]`/
    /// `[replace]`) carried from the old root manifest that a rewrite
    /// would otherwise drop.
    pub preserved_tables: Vec<String>,
    /// `[[bin]]` path corrections for a user-managed manifest whose
    /// entries point into the per-problem directories being moved.
    pub bin_path_fixes: Vec<BinPathFix>,
}

/// One `[[bin]]` path correction applied to a user-managed manifest.
#[derive(Clone, Debug, Serialize)]
pub struct BinPathFix {
    /// Bin name (the unit directory name).
    pub name: String,
    /// Path the manifest currently declares (inside the old unit dir).
    pub from: String,
    /// Post-migration workspace-relative source path.
    pub to: String,
}

/// One `[[bin]]` target the shared manifest must declare.
#[derive(Clone, Debug, Serialize)]
pub struct BinSpec {
    /// Cargo bin name (the unit label).
    pub name: String,
    /// Workspace-relative source path (`src/a.rs`, `src/bin/a.rs`).
    pub path: String,
}

/// One dependency entry merged into the single-package manifest.
#[derive(Clone, Debug, Serialize)]
pub struct DependencyEntry {
    /// Dependency key inside the TOML table.
    pub name: String,
    /// Rendered TOML value, e.g. `"1"` or
    /// `{ version = "1", features = ["derive"] }`.
    pub spec: String,
}

/// The full migration plan; `conflicts` non-empty means apply refuses.
#[derive(Clone, Debug, Serialize)]
pub struct MigrationPlan {
    /// Canonical workspace root.
    pub workspace_root: PathBuf,
    /// Backup directory planned for this run.
    pub backup_dir: PathBuf,
    /// `true` when the workspace already records `single_package` —
    /// migration is then a no-op (idempotent).
    pub already_single_package: bool,
    /// Per-unit summaries in `workspace.json` task order.
    pub units: Vec<PlannedUnit>,
    /// File relocations to perform.
    pub moves: Vec<PlannedMove>,
    /// Destination directories to create (preserves empty case dirs).
    pub dirs: Vec<PathBuf>,
    /// Leftover per-problem directories moved into `backup_dir/units/`.
    pub unit_dir_moves: Vec<(PathBuf, PathBuf)>,
    /// Root manifest plan.
    pub manifest: ManifestPlan,
    /// Files that already exist at their destination with identical
    /// bytes — skipped, not conflicts.
    pub identical: Vec<PathBuf>,
    /// Blocking problems; apply refuses while any exist.
    pub conflicts: Vec<String>,
    /// Non-fatal notes.
    pub warnings: Vec<String>,
}

/// Outcome of [`migrate_layout`].
#[derive(Clone, Debug, Serialize)]
pub struct MigrationReport {
    /// Whether the plan was executed (`options.apply` and no conflicts).
    pub applied: bool,
    /// The computed plan.
    pub plan: MigrationPlan,
    /// Number of file relocations performed (0 for previews).
    pub files_moved: usize,
    /// Journal path inside the backup directory after apply.
    pub journal: Option<PathBuf>,
}

/// Runs layout migration planning (and optionally application).
///
/// # Errors
///
/// [`WorkspaceError::Incompatible`] when `root` is not an ac workspace,
/// uses an unsupported format version, or serves a Heuristic contest
/// (AHC keeps the per-problem layout). [`WorkspaceError::Conflict`] when
/// `apply` is set while the plan has conflicts, or the backup directory
/// is unsafe. [`WorkspaceError::Io`] on filesystem failure.
#[allow(clippy::too_many_lines)] // Plan construction keeps every relocation decision in one auditable pass.
pub fn migrate_layout(
    root: &Path,
    options: &MigrateOptions,
) -> Result<MigrationReport, WorkspaceError> {
    let root = ac_services::paths::canonicalize(root);
    let meta = workspace::read_meta(&root).ok_or_else(|| {
        WorkspaceError::Incompatible(format!(
            "{} has no .ac/workspace.json; not an ac contest workspace",
            root.display()
        ))
    })?;
    if meta.format_version != workspace::WORKSPACE_FORMAT_VERSION {
        return Err(WorkspaceError::Incompatible(format!(
            "workspace format {} is not supported (expected {})",
            meta.format_version,
            workspace::WORKSPACE_FORMAT_VERSION
        )));
    }
    if meta.layout == WorkspaceLayout::SinglePackage {
        return Ok(MigrationReport {
            applied: false,
            plan: MigrationPlan {
                workspace_root: root.clone(),
                backup_dir: options
                    .backup_dir
                    .clone()
                    .unwrap_or_else(|| default_backup_dir(&root)),
                already_single_package: true,
                units: Vec::new(),
                moves: Vec::new(),
                dirs: Vec::new(),
                unit_dir_moves: Vec::new(),
                manifest: ManifestPlan {
                    action: "keep".to_owned(),
                    bins: Vec::new(),
                    note: Some("workspace already uses the single-package layout".to_owned()),
                    dependencies: BTreeMap::new(),
                    edition: None,
                    rust_version: None,
                    preserved_tables: Vec::new(),
                    bin_path_fixes: Vec::new(),
                },
                identical: Vec::new(),
                conflicts: Vec::new(),
                warnings: Vec::new(),
            },
            files_moved: 0,
            journal: None,
        });
    }
    if workspace::unit_kind_for_contest(&meta.contest) == UnitKind::Heuristic {
        return Err(WorkspaceError::Incompatible(
            "heuristic (AHC) workspaces keep the per-problem layout; \
             layout migration applies to Algorithm workspaces only"
                .to_owned(),
        ));
    }

    let identity_root = match ProjectPaths::discover(&root) {
        Ok(project) => project.root,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => root.clone(),
        Err(err) => return Err(WorkspaceError::Io(err)),
    };
    let rel_workspace = if ac_services::paths::canonicalize(&root)
        == ac_services::paths::canonicalize(&identity_root)
    {
        String::new()
    } else {
        relative_unit_path(&identity_root, &root).map_err(|err| {
            WorkspaceError::Incompatible(format!("workspace root escapes the project root: {err}"))
        })?
    };
    let backup_dir = options.backup_dir.clone().map_or_else(
        || default_backup_dir(&root),
        |dir| ac_services::paths::canonicalize(&dir),
    );
    validate_backup_dir(&root, &backup_dir)?;

    let mut plan = MigrationPlan {
        workspace_root: root.clone(),
        backup_dir,
        already_single_package: false,
        units: Vec::new(),
        moves: Vec::new(),
        dirs: Vec::new(),
        unit_dir_moves: Vec::new(),
        manifest: ManifestPlan {
            action: "keep".to_owned(),
            bins: Vec::new(),
            note: None,
            dependencies: BTreeMap::new(),
            edition: None,
            rust_version: None,
            preserved_tables: Vec::new(),
            bin_path_fixes: Vec::new(),
        },
        identical: Vec::new(),
        conflicts: Vec::new(),
        warnings: Vec::new(),
    };

    // Bindings to write after the metadata flip; every workspace task
    // gets one — persisted records keep their `unit_id`, units that
    // never had a record get a synthesized binding mirroring
    // `migrate_shared_units`.
    let mut bindings: Vec<(String, WorkUnitBinding)> = Vec::new();

    for (task, dir_name) in &meta.tasks {
        if !workspace::is_safe_workspace_dir(dir_name) {
            plan.conflicts.push(format!(
                "workspace task directory `{dir_name}` is not a safe relative path"
            ));
            continue;
        }
        let mut unit = plan_unit(&root, task, dir_name, &mut plan)?;
        let unit_dir = root.join(dir_name);
        let old_record_dir = work_unit::unit_record_dir(&unit_dir);
        let old_binding = work_unit::read_record_checked(&old_record_dir)?;
        let official = old_binding
            .as_ref()
            .and_then(|b| b.official.clone())
            .or_else(|| {
                ProblemRef::new(meta.contest.clone(), task.clone())
                    .ok()
                    .map(OfficialAttachment::atcoder)
            });
        let source = unit_source_binding(&rel_workspace, dir_name, &unit, old_binding.as_ref());
        let binding = if let Some(old) = &old_binding {
            WorkUnitBinding {
                format_version: UNIT_FORMAT_VERSION,
                unit_id: old.unit_id.clone(),
                kind: old.kind,
                display_name: old.display_name.clone(),
                official: old.official.clone().or(official),
                source,
                template_pin: old
                    .template_pin
                    .clone()
                    .or_else(|| Some(template_pin_record(&meta))),
            }
        } else {
            let id_key = if rel_workspace.is_empty() {
                dir_name.clone()
            } else {
                format!("{rel_workspace}#{dir_name}")
            };
            WorkUnitBinding {
                format_version: UNIT_FORMAT_VERSION,
                unit_id: derive_unit_id(&id_key, official.as_ref().map(|o| &o.problem_ref)),
                kind: workspace::unit_kind_for_contest(&meta.contest),
                display_name: None,
                official,
                source,
                template_pin: Some(template_pin_record(&meta)),
            }
        };
        unit.unit_id.clone_from(&binding.unit_id);
        plan.units.push(unit);
        bindings.push((dir_name.clone(), binding));
        if unit_dir.is_dir() {
            plan.unit_dir_moves.push((
                unit_dir.clone(),
                plan.backup_dir.join("units").join(dir_name),
            ));
        }
    }

    plan.manifest = plan_manifest(&root, &plan.units, &mut plan.conflicts, &mut plan.warnings);
    plan.conflicts.sort();
    plan.conflicts.dedup();

    let report = MigrationReport {
        applied: false,
        plan,
        files_moved: 0,
        journal: None,
    };
    if !options.apply {
        return Ok(report);
    }
    if !report.plan.conflicts.is_empty() {
        return Err(WorkspaceError::Conflict(format!(
            "migration refused; resolve these conflicts first:\n{}",
            report
                .plan
                .conflicts
                .iter()
                .map(|c| format!("  - {c}"))
                .collect::<Vec<_>>()
                .join("\n")
        )));
    }
    apply_layout_migration(&root, &meta, report.plan, &bindings)
}

/// Per-unit plan: source relocation, case/meta merges, and record move.
#[allow(clippy::too_many_lines)]
fn plan_unit(
    root: &Path,
    task: &str,
    dir_name: &str,
    plan: &mut MigrationPlan,
) -> Result<PlannedUnit, WorkspaceError> {
    let unit_dir = root.join(dir_name);
    let mut unit = PlannedUnit {
        task: task.to_owned(),
        unit: dir_name.to_owned(),
        source_from: None,
        source_to: None,
        record_from: None,
        record_to: work_unit::unit_record_path(&work_unit::shared_unit_record_dir(root, dir_name)),
        unit_id: String::new(),
        source_sha256: None,
    };
    let old_record = work_unit::unit_binding_path(&unit_dir);
    if old_record.is_file() {
        unit.record_from = Some(old_record);
    }

    // --- source -----------------------------------------------------
    // Preferred final spelling: `src/<unit>.rs`, then an already
    // adopted `src/bin/<unit>.rs`, then whatever the unit directory
    // held (`src/main.*` preferred over root `main.*`).
    let src_dir = root.join("src");
    let direct = src_dir.join(format!("{dir_name}.rs"));
    let binned = src_dir.join("bin").join(format!("{dir_name}.rs"));
    // The unit directory's `main.*` is the logical source whenever it
    // exists — even when `src/<unit>.rs`/`src/bin/<unit>.rs` already
    // hold the relocated copy (adopted or partially migrated trees).
    // It is always excluded from the `src/<unit>/` module merge so a
    // stray `src/<unit>/main.rs` can never appear.
    let old_main = find_unit_main(&unit_dir);
    if direct.is_file() {
        unit.source_from = Some(format!("src/{dir_name}.rs"));
        unit.source_to = Some(format!("src/{dir_name}.rs"));
        unit.source_sha256 = sha256_file(&direct);
        note_predropted_source(&direct, old_main.as_deref(), plan);
    } else if binned.is_file() {
        unit.source_from = Some(format!("src/bin/{dir_name}.rs"));
        unit.source_to = Some(format!("src/bin/{dir_name}.rs"));
        unit.source_sha256 = sha256_file(&binned);
        note_predropted_source(&binned, old_main.as_deref(), plan);
    } else if let Some(main) = &old_main {
        let ext = main
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("rs")
            .to_owned();
        let rel = format!("src/{dir_name}.{ext}");
        unit.source_from = Some(
            main.strip_prefix(root)
                .unwrap_or(main)
                .to_string_lossy()
                .replace('\\', "/"),
        );
        unit.source_sha256 = sha256_file(main);
        unit.source_to = Some(rel.clone());
        plan_file_move(main, &src_dir.join(format!("{dir_name}.{ext}")), plan)?;
    }
    // Remaining files of the unit's `src/` tree become the unit's
    // module directory `src/<unit>/` (Rust 2018 submodule layout).
    let unit_src = unit_dir.join("src");
    if unit_src.is_dir() {
        plan_tree_merge(
            &unit_src,
            &src_dir.join(dir_name),
            main_excluded(old_main.as_deref(), &unit_src).as_deref(),
            plan,
        )?;
    }
    // Root-level `main.*` siblings (rustc-style layouts) map the same
    // way when the source lived outside `src/`.
    if old_main
        .as_ref()
        .is_some_and(|m| m.parent() == Some(unit_dir.as_path()))
    {
        if let Ok(entries) = std::fs::read_dir(&unit_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name == "main.rs" || name == "build.rs" || !name.ends_with(".rs") {
                    continue;
                }
                let dst = src_dir.join(dir_name).join(name.as_ref());
                plan_file_move(&path, &dst, plan)?;
            }
        }
    } else if unit_dir.join("main.rs").is_file() || unit_dir.join("main.cpp").is_file() {
        plan.warnings.push(format!(
            "unit `{dir_name}` keeps a root-level main.* beside src/main.*; \
             it travels to the backup directory unchanged"
        ));
    }
    if unit.source_to.is_none() && unit_dir.is_dir() {
        plan.warnings.push(format!(
            "unit `{dir_name}` has no source file; its binding records no source"
        ));
    }

    // `src/<unit>/main.rs` would be autodiscovered by cargo as a bin
    // named `<unit>` and collide with the declared `[[bin]]`.
    let module_main = src_dir.join(dir_name).join("main.rs");
    if module_main.is_file() || plan.moves.iter().any(|m| m.to == module_main) {
        plan.conflicts.push(format!(
            "{} would create src/{dir_name}/main.rs, which cargo autodiscovers \
             as a duplicate `{dir_name}` bin; move it manually",
            module_main.display()
        ));
    }

    // --- cases -------------------------------------------------------
    let cases_from = unit_dir.join("testcases");
    if cases_from.is_dir() {
        plan_tree_merge(
            &cases_from,
            &root.join("testcases").join(dir_name),
            None,
            plan,
        )?;
    }
    // --- per-unit config / analysis ----------------------------------
    let meta_to = work_unit::shared_unit_record_dir(root, dir_name);
    let analysis_from = unit_dir.join("analysis");
    if analysis_from.is_dir() {
        plan_tree_merge(&analysis_from, &meta_to.join("analysis"), None, plan)?;
    }
    for name in ["problem.toml", "spec.toml"] {
        let from = unit_dir.join(name);
        if from.is_file() {
            plan_file_move(&from, &meta_to.join(name), plan)?;
        }
    }
    // unit.json itself is rewritten, not moved: the record directory
    // changes, the binding content is rebuilt by the caller.
    Ok(unit)
}

/// The unit's main source inside its legacy directory:
/// `<unit>/src/main.*` first, then `<unit>/main.*`.
fn find_unit_main(unit_dir: &Path) -> Option<PathBuf> {
    let src = unit_dir.join("src");
    if let Some(found) = find_main_named(&src) {
        return Some(found);
    }
    find_main_named(unit_dir)
}

/// First `main.*` file directly inside `dir` (sorted for determinism).
fn find_main_named(dir: &Path) -> Option<PathBuf> {
    let mut mains: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.file_stem().is_some_and(|s| s == "main"))
        .collect();
    mains.sort();
    mains.into_iter().next()
}

/// The already-relocated `main.*` inside the merged `src/` tree, when
/// the chosen source lived there — skipped during the module merge.
fn main_excluded(excluded: Option<&Path>, root: &Path) -> Option<PathBuf> {
    excluded
        .filter(|p| p.starts_with(root))
        .map(Path::to_path_buf)
}

/// When the final source already sits at `src/<unit>.rs` (or
/// `src/bin/<unit>.rs`) while the unit directory still holds its
/// `main.*`, identical bytes are recorded as skipped; divergent bytes
/// are a conflict — silently binding the unit to unrelated content
/// would corrupt its history.
fn note_predropted_source(existing: &Path, old_main: Option<&Path>, plan: &mut MigrationPlan) {
    let Some(old) = old_main else { return };
    let same = std::fs::read(existing)
        .ok()
        .zip(std::fs::read(old).ok())
        .is_some_and(|(a, b)| a == b);
    if same {
        plan.identical.push(existing.to_path_buf());
    } else {
        plan.conflicts.push(format!(
            "{} already exists with different content than {}",
            existing.display(),
            old.display()
        ));
    }
}

/// Plans moving one file, recording a conflict when the destination
/// exists with different content (identical bytes are skipped).
fn plan_file_move(from: &Path, to: &Path, plan: &mut MigrationPlan) -> Result<(), WorkspaceError> {
    check_move_target(from, to, plan)?;
    plan.moves.push(PlannedMove {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
    });
    Ok(())
}

/// Plans merging every file below `src_dir` into `dst_dir`, preserving
/// the relative structure. `excluded` (the relocated `main.*`) is
/// skipped. Empty source directories are preserved via `plan.dirs`.
fn plan_tree_merge(
    src_dir: &Path,
    dst_dir: &Path,
    excluded: Option<&Path>,
    plan: &mut MigrationPlan,
) -> Result<(), WorkspaceError> {
    check_dir_ancestors(dst_dir, plan)?;
    let mut pending = vec![src_dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let rel = dir.strip_prefix(src_dir).unwrap_or(Path::new(""));
        plan.dirs.push(dst_dir.join(rel));
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).map_err(WorkspaceError::Io)?;
            if meta.file_type().is_symlink() {
                plan.conflicts
                    .push(format!("refusing to migrate symlink {}", path.display()));
                continue;
            }
            if meta.is_dir() {
                pending.push(path);
                continue;
            }
            if !meta.is_file() {
                plan.conflicts.push(format!(
                    "refusing to migrate non-regular file {}",
                    path.display()
                ));
                continue;
            }
            if excluded == Some(path.as_path()) {
                continue;
            }
            let rel_path = path.strip_prefix(src_dir).unwrap_or(&path);
            let to = dst_dir.join(rel_path);
            check_move_target(&path, &to, plan)?;
            plan.moves.push(PlannedMove { from: path, to });
        }
    }
    Ok(())
}

/// Shared destination check for [`plan_file_move`]/[`plan_tree_merge`]:
/// identical existing files are recorded and skipped; anything else
/// that would be overwritten is a conflict.
fn check_move_target(
    from: &Path,
    to: &Path,
    plan: &mut MigrationPlan,
) -> Result<(), WorkspaceError> {
    check_dir_ancestors(to, plan)?;
    let meta = match std::fs::symlink_metadata(to) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(WorkspaceError::Io(err)),
    };
    if meta.file_type().is_symlink() || meta.is_dir() {
        plan.conflicts.push(format!(
            "destination {} already exists and is not a regular file",
            to.display()
        ));
        return Ok(());
    }
    let same = std::fs::read(from)
        .ok()
        .zip(std::fs::read(to).ok())
        .is_some_and(|(a, b)| a == b);
    if same {
        plan.identical.push(to.to_path_buf());
        // Do not move: the source file stays behind and travels to the
        // backup directory with the rest of the unit dir.
        return Ok(());
    }
    plan.conflicts.push(format!(
        "destination {} already exists with different content",
        to.display()
    ));
    Ok(())
}

/// Every existing ancestor of `path` must be a real directory — a file
/// (or symlink) sitting where a directory is needed would make the
/// planned write fail or escape the workspace.
fn check_dir_ancestors(path: &Path, plan: &mut MigrationPlan) -> Result<(), WorkspaceError> {
    for ancestor in path.ancestors().skip(1) {
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    plan.conflicts.push(format!(
                        "{} blocks the migration path; expected a directory",
                        ancestor.display()
                    ));
                }
                break; // nearest existing ancestor decides
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(WorkspaceError::Io(err)),
        }
    }
    Ok(())
}

/// `true` for `.rs` sources (case-insensitive extension check).
fn is_rust_source(rel: &str) -> bool {
    Path::new(rel)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
}

/// Dependency sections merged from unit manifests, the project
/// template, and the old root manifest, in canonical emission order.
const DEPENDENCY_SECTIONS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

/// `[[bin]]` entries the shared manifest must declare, plus the
/// rewrite/append/merge-deps/keep decision for the root `Cargo.toml`,
/// the dependency entries merged from the legacy unit manifests, and
/// the package settings resolved across them.
#[allow(clippy::too_many_lines)]
fn plan_manifest(
    root: &Path,
    units: &[PlannedUnit],
    conflicts: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> ManifestPlan {
    let manifest_path = root.join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest_path).unwrap_or_default();
    let ac_generated = text.starts_with("# Generated by ac");
    let has_package = text.lines().any(|line| line.trim() == "[package]");
    let has_workspace = text.lines().any(|line| line.trim() == "[workspace]");
    let autobins_disabled = manifest_autobins_disabled(&text);
    let declared_bins = manifest_bin_names(&text);

    // Legacy unit manifests still sit inside their per-problem
    // directories at plan time; their dependencies, edition, and build
    // settings decide what the single package can preserve.
    let mut infos = Vec::new();
    for unit in units {
        if let Some(info) = inspect_unit_manifest(root, unit, conflicts) {
            infos.push(info);
        }
    }
    let (edition, rust_version) = resolve_package_settings(&infos, conflicts);
    let contributions = dep_contributions(&infos);

    // `src/<unit>.rs` is never cargo-autodiscovered — every Rust unit
    // at that spelling needs an explicit [[bin]]. `src/bin/<unit>.rs`
    // is autodiscovered unless autobins is off or a [[bin]] claims it.
    let mut needed = Vec::new();
    for unit in units {
        let Some(source) = &unit.source_to else {
            continue;
        };
        if !is_rust_source(source) {
            warnings.push(format!(
                "unit `{}` has a non-Rust source ({source}); no [[bin]] is declared for it",
                unit.unit
            ));
            continue;
        }
        let under_bin = source.starts_with("src/bin/");
        let needs_explicit = !under_bin || autobins_disabled || declared_bins.contains(&unit.unit);
        if needs_explicit && !declared_bins.contains(&unit.unit) {
            needed.push(BinSpec {
                name: unit.unit.clone(),
                path: source.clone(),
            });
        }
    }

    let keep = |action: &str, bins: Vec<BinSpec>, note: Option<String>| ManifestPlan {
        action: action.to_owned(),
        bins,
        note,
        dependencies: BTreeMap::new(),
        edition: None,
        rust_version: None,
        preserved_tables: Vec::new(),
        bin_path_fixes: Vec::new(),
    };

    if !manifest_path.exists() || ac_generated {
        // Canonical rewrite: one [package] + [[bin]] per Rust unit,
        // including src/bin spellings (explicit paths are unambiguous).
        let bins = units
            .iter()
            .filter_map(|unit| {
                unit.source_to.as_ref().and_then(|source| {
                    is_rust_source(source).then(|| BinSpec {
                        name: unit.unit.clone(),
                        path: source.clone(),
                    })
                })
            })
            .collect();
        // Unit manifests, the project template, and any dependency
        // tables left in the old ac-generated root all contribute specs;
        // merge_dep_specs unions compatible declarations (features
        // merge, identical requirements collapse) and conflicts on
        // anything the single package cannot honor.
        let mut merged_contributions = contributions.clone();
        for (name, spec) in template_dependencies(root, warnings) {
            merged_contributions
                .entry("dependencies".to_owned())
                .or_default()
                .entry(name)
                .or_default()
                .push(("template".to_owned(), spec));
        }
        if let Ok(root_value) = toml::from_str::<toml::Value>(&text) {
            for (section, deps) in manifest_dep_tables(&root_value) {
                for (name, spec) in deps {
                    merged_contributions
                        .entry(section.clone())
                        .or_default()
                        .entry(name)
                        .or_default()
                        .push(("manifest".to_owned(), spec));
                }
            }
        }
        let mut dependencies: BTreeMap<String, Vec<DependencyEntry>> = BTreeMap::new();
        for section in DEPENDENCY_SECTIONS {
            let Some(names) = merged_contributions.get(section) else {
                continue;
            };
            let mut entries = Vec::new();
            for (name, specs) in names {
                let Some(spec) = merge_dep_specs(section, name, specs, conflicts) else {
                    continue;
                };
                match render_dep_spec(&spec) {
                    Some(spec_text) => entries.push(DependencyEntry {
                        name: name.clone(),
                        spec: spec_text,
                    }),
                    None => conflicts.push(format!(
                        "dependency `{name}` in [{section}] has no version or source; \
                         reconcile the manifests and re-run"
                    )),
                }
            }
            if !entries.is_empty() {
                dependencies.insert(section.to_owned(), entries);
            }
        }
        return ManifestPlan {
            action: "rewrite".to_owned(),
            bins,
            note: None,
            dependencies,
            edition,
            rust_version,
            preserved_tables: carried_root_tables(&text, warnings),
            bin_path_fixes: Vec::new(),
        };
    }
    if !has_package {
        conflicts.push(format!(
            "{} is a virtual [workspace] manifest without [package]; \
             convert it manually or regenerate the workspace",
            manifest_path.display()
        ));
        return keep(
            "keep",
            needed,
            Some("virtual manifest cannot host [[bin]] targets".to_owned()),
        );
    }
    // User-managed [package] manifest: its own declarations are
    // preserved verbatim. Unit dependency specs it already satisfies
    // are skipped; missing ones are appended; `[[bin]]` paths into the
    // per-problem directories are rewritten to the new source
    // locations; anything incompatible is a conflict rather than a
    // silent semantic change.
    let mut additions: BTreeMap<String, Vec<DependencyEntry>> = BTreeMap::new();
    let mut bin_path_fixes: Vec<BinPathFix> = Vec::new();
    match toml::from_str::<toml::Value>(&text) {
        Ok(root_value) => {
            check_root_package_settings(&root_value, &infos, conflicts, warnings);
            if let Some(toml::Value::Array(bins)) = root_value.get("bin") {
                for bin in bins {
                    let name = bin.get("name").and_then(toml::Value::as_str);
                    let path = bin.get("path").and_then(toml::Value::as_str);
                    let (Some(name), Some(path)) = (name, path) else {
                        continue;
                    };
                    let Some(unit) = units.iter().find(|unit| unit.unit == name) else {
                        continue;
                    };
                    if unit.source_to.as_deref() == Some(path) {
                        continue;
                    }
                    match (&unit.source_from, &unit.source_to) {
                        (Some(from), Some(to)) if from == path => {
                            bin_path_fixes.push(BinPathFix {
                                name: name.to_owned(),
                                from: path.to_owned(),
                                to: to.clone(),
                            });
                        }
                        _ => conflicts.push(format!(
                            "root manifest bin `{name}` points at `{path}`, which is not the \
                             unit's post-migration source; reconcile and re-run"
                        )),
                    }
                }
            }
            let root_deps = manifest_dep_tables(&root_value);
            for (section, names) in &contributions {
                for (name, specs) in names {
                    let Some(unit_spec) = merge_dep_specs(section, name, specs, conflicts) else {
                        continue;
                    };
                    match root_deps.get(section).and_then(|deps| deps.get(name)) {
                        None => match render_dep_spec(&unit_spec) {
                            Some(spec_text) => additions.entry(section.clone()).or_default().push(
                                DependencyEntry {
                                    name: name.clone(),
                                    spec: spec_text,
                                },
                            ),
                            None => conflicts.push(format!(
                                "dependency `{name}` in [{section}] has no version or source; \
                                 reconcile the manifests and re-run"
                            )),
                        },
                        Some(root_spec) => match DepSpec::parse(root_spec) {
                            Ok(root_spec) => {
                                if !dep_spec_covers(&root_spec, &unit_spec) {
                                    conflicts.push(format!(
                                        "dependency `{name}` in [{section}] is declared in the \
                                         root manifest with a different spec; reconcile it with \
                                         the unit manifests and re-run"
                                    ));
                                }
                            }
                            Err(reason) => conflicts.push(format!(
                                "dependency `{name}` in [{section}] in the root manifest cannot \
                                 be compared: {reason}"
                            )),
                        },
                    }
                }
            }
        }
        Err(err) => conflicts.push(format!(
            "root Cargo.toml is not valid TOML ({err}); the dependency merge cannot be verified"
        )),
    }
    // Prove at plan time that the edits produce a parseable manifest —
    // apply runs after the file moves, so a failure there would leave
    // a half-migrated tree.
    if !additions.is_empty() || !bin_path_fixes.is_empty() {
        let mut trial = match rewrite_bin_paths(&text, &bin_path_fixes) {
            Ok(trial) => trial,
            Err(err) => {
                conflicts.push(format!(
                    "cannot rewrite [[bin]] paths in {}: {err}",
                    manifest_path.display()
                ));
                text.clone()
            }
        };
        for section in DEPENDENCY_SECTIONS {
            let Some(entries) = additions.get(section) else {
                continue;
            };
            trial = insert_dependency_entries(&trial, section, entries);
        }
        if toml::from_str::<toml::Value>(&trial).is_err() {
            conflicts.push(format!(
                "merged {} would not parse as TOML",
                manifest_path.display()
            ));
        }
    }
    let deps_note = if additions.is_empty() {
        String::new()
    } else {
        "; missing dependency entries added".to_owned()
    };
    let fixes_note = if bin_path_fixes.is_empty() {
        String::new()
    } else {
        "; stale [[bin]] paths rewritten".to_owned()
    };
    if needed.is_empty() && additions.is_empty() && bin_path_fixes.is_empty() {
        return keep(
            "keep",
            needed,
            Some(if has_workspace {
                "user-managed manifest already covers every unit bin; left untouched".to_owned()
            } else {
                "user-managed [package] manifest; src/bin units rely on cargo autodiscovery"
                    .to_owned()
            }),
        );
    }
    let (action, note) = if needed.is_empty() {
        (
            "merge_dependencies",
            format!("user-managed manifest preserved{deps_note}{fixes_note}"),
        )
    } else {
        (
            "append_bins",
            format!(
                "user-managed manifest preserved; missing [[bin]] entries appended{deps_note}{fixes_note}"
            ),
        )
    };
    ManifestPlan {
        action: action.to_owned(),
        bins: needed,
        note: Some(note),
        dependencies: additions,
        edition: None,
        rust_version: None,
        preserved_tables: Vec::new(),
        bin_path_fixes,
    }
}

/// Facts extracted from one legacy `<unit>/Cargo.toml` while the
/// per-problem directory still exists.
struct UnitManifestInfo {
    /// Unit directory name (also the cargo bin name after migration).
    unit: String,
    /// Section -> dependency name -> spec value.
    deps: BTreeMap<String, BTreeMap<String, toml::Value>>,
    /// Resolved `[package] edition` (`"2015"` when undeclared).
    edition: String,
    /// `[package] rust-version`, when declared.
    rust_version: Option<String>,
}

/// Reads one legacy `<unit>/Cargo.toml` and checks every
/// build-semantics declaration the single package cannot preserve.
/// Un-preservable declarations become plan conflicts — apply refuses
/// before any write — rather than silent semantic changes. Returns
/// `None` when the unit has no manifest (non-Rust or absent).
#[allow(clippy::too_many_lines)] // Every un-preservable declaration is checked in one auditable pass.
fn inspect_unit_manifest(
    root: &Path,
    unit: &PlannedUnit,
    conflicts: &mut Vec<String>,
) -> Option<UnitManifestInfo> {
    let unit_dir = root.join(&unit.unit);
    let manifest_path = unit_dir.join("Cargo.toml");
    if !manifest_path.is_file() {
        return None;
    }
    let unit_name = unit.unit.clone();
    let text = match std::fs::read_to_string(&manifest_path) {
        Ok(text) => text,
        Err(err) => {
            conflicts.push(format!("cannot read {}: {err}", manifest_path.display()));
            return None;
        }
    };
    let value = match toml::from_str::<toml::Value>(&text) {
        Ok(value) => value,
        Err(err) => {
            conflicts.push(format!(
                "unit `{unit_name}` Cargo.toml is not valid TOML: {err}"
            ));
            return None;
        }
    };
    let Some(table) = value.as_table() else {
        conflicts.push(format!("unit `{unit_name}` Cargo.toml is not a TOML table"));
        return None;
    };
    for key in ["workspace", "lib", "lints"] {
        if table.contains_key(key) {
            conflicts.push(format!(
                "unit `{unit_name}` Cargo.toml declares [{key}]; it cannot be preserved \
                 in the single package — reconcile manually and re-run"
            ));
        }
    }
    if table
        .get("features")
        .and_then(toml::Value::as_table)
        .is_some_and(|features| !features.is_empty())
    {
        conflicts.push(format!(
            "unit `{unit_name}` Cargo.toml declares [features]; per-unit features cannot \
             be preserved — reconcile manually and re-run"
        ));
    }
    let package = table.get("package").and_then(toml::Value::as_table);
    if package.is_some_and(|p| p.contains_key("build")) || unit_dir.join("build.rs").is_file() {
        conflicts.push(format!(
            "unit `{unit_name}` has a build script; build scripts cannot be preserved in \
             the single package — reconcile manually and re-run"
        ));
    }
    let mut extra_targets = Vec::new();
    for rel in ["src/bin", "tests", "examples", "benches"] {
        if unit_dir.join(rel).is_dir() {
            extra_targets.push(rel);
        }
    }
    if !extra_targets.is_empty() {
        conflicts.push(format!(
            "unit `{unit_name}` has extra cargo targets ({}); they cannot be preserved \
             — reconcile manually and re-run",
            extra_targets.join(", ")
        ));
    }
    // Cargo target names are user-facing (`cargo run --bin <name>`):
    // the merged package names every bin after the unit directory.
    let package_name = package
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)
        .unwrap_or(&unit_name);
    if package_name != unit_name {
        conflicts.push(format!(
            "unit `{unit_name}` package name `{package_name}` differs from its directory; \
             the merged bin would be renamed — reconcile manually and re-run"
        ));
    }
    match table.get("bin") {
        Some(toml::Value::Array(bins)) => {
            let expected = find_unit_main(&unit_dir).and_then(|main| {
                main.strip_prefix(&unit_dir)
                    .ok()
                    .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            });
            for bin in bins {
                let name = bin.get("name").and_then(toml::Value::as_str);
                let path = bin.get("path").and_then(toml::Value::as_str);
                match (name, path, expected.as_deref()) {
                    (Some(name), Some(path), Some(expected))
                        if name == unit_name && path == expected => {}
                    (Some(name), _, _) if name != unit_name => {
                        conflicts.push(format!(
                            "unit `{unit_name}` declares bin `{name}`; only the unit's own \
                             bin can be preserved — reconcile manually and re-run"
                        ));
                    }
                    _ => {
                        conflicts.push(format!(
                            "unit `{unit_name}` declares a [[bin]] that does not match its \
                             source (expected path `{}`); reconcile manually and re-run",
                            expected.as_deref().unwrap_or("<none>")
                        ));
                    }
                }
            }
        }
        Some(_) => conflicts.push(format!(
            "unit `{unit_name}` Cargo.toml [[bin]] is not an array of tables"
        )),
        None => {}
    }
    let mut deps = BTreeMap::new();
    for section in DEPENDENCY_SECTIONS {
        match table.get(section) {
            Some(toml::Value::Table(entries)) => {
                deps.insert(
                    section.to_owned(),
                    entries
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                );
            }
            Some(_) => conflicts.push(format!(
                "unit `{unit_name}` Cargo.toml [{section}] is not a table"
            )),
            None => {}
        }
    }
    let edition = package
        .and_then(|p| p.get("edition"))
        .and_then(toml::Value::as_str)
        .unwrap_or("2015")
        .to_owned();
    let rust_version = package
        .and_then(|p| p.get("rust-version"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned);
    Some(UnitManifestInfo {
        unit: unit_name,
        deps,
        edition,
        rust_version,
    })
}

/// Per-section dependency specs contributed by unit manifests:
/// section -> dep name -> [(unit, spec)].
fn dep_contributions(
    infos: &[UnitManifestInfo],
) -> BTreeMap<String, BTreeMap<String, Vec<(String, toml::Value)>>> {
    let mut out: BTreeMap<String, BTreeMap<String, Vec<(String, toml::Value)>>> = BTreeMap::new();
    for info in infos {
        for (section, deps) in &info.deps {
            for (name, spec) in deps {
                out.entry(section.clone())
                    .or_default()
                    .entry(name.clone())
                    .or_default()
                    .push((info.unit.clone(), spec.clone()));
            }
        }
    }
    out
}

/// Resolves `[package]` settings that must be uniform across the
/// merged units: `edition` (undeclared means the cargo default 2015)
/// and `rust-version` (undeclared imposes no floor). Divergence is a
/// conflict — the single package can only carry one value.
fn resolve_package_settings(
    infos: &[UnitManifestInfo],
    conflicts: &mut Vec<String>,
) -> (Option<String>, Option<String>) {
    let editions: BTreeSet<&str> = infos.iter().map(|info| info.edition.as_str()).collect();
    if editions.len() > 1 {
        conflicts.push(format!(
            "unit manifests declare different editions ({}); the single package needs one \
             — reconcile and re-run",
            infos
                .iter()
                .map(|info| format!("`{}`: {}", info.unit, info.edition))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let rust_versions: BTreeSet<&str> = infos
        .iter()
        .filter_map(|info| info.rust_version.as_deref())
        .collect();
    if rust_versions.len() > 1 {
        conflicts.push(format!(
            "unit manifests declare different rust-version values ({}); the single package \
             needs one — reconcile and re-run",
            infos
                .iter()
                .filter_map(|info| {
                    info.rust_version
                        .as_deref()
                        .map(|v| format!("`{}`: {v}", info.unit))
                })
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    for value in editions.iter().chain(rust_versions.iter()) {
        if !manifest_scalar_safe(value) {
            conflicts.push(format!(
                "manifest value `{value}` is not a safe TOML scalar; reconcile and re-run"
            ));
        }
    }
    let edition = (editions.len() == 1).then(|| editions.iter().next().unwrap().to_string());
    let rust_version =
        (rust_versions.len() == 1).then(|| rust_versions.iter().next().unwrap().to_string());
    (edition, rust_version)
}

/// `true` for values safe to embed in a generated `key = "value"`
/// manifest line (edition, rust-version).
fn manifest_scalar_safe(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
}

/// For a user-managed `[package]` manifest the root edition and
/// rust-version govern every merged unit; mismatches are conflicts,
/// while an undeclared rust-version is only a warning.
fn check_root_package_settings(
    root: &toml::Value,
    infos: &[UnitManifestInfo],
    conflicts: &mut Vec<String>,
    warnings: &mut Vec<String>,
) {
    let package = root.get("package").and_then(toml::Value::as_table);
    let root_edition = package
        .and_then(|p| p.get("edition"))
        .and_then(toml::Value::as_str)
        .unwrap_or("2015");
    for info in infos {
        if info.edition != root_edition {
            conflicts.push(format!(
                "unit `{}` uses edition {} but the root manifest uses {root_edition}; the \
                 single package needs one edition — reconcile and re-run",
                info.unit, info.edition
            ));
        }
    }
    let root_rust_version = package
        .and_then(|p| p.get("rust-version"))
        .and_then(toml::Value::as_str);
    let unit_versions: BTreeSet<&str> = infos
        .iter()
        .filter_map(|info| info.rust_version.as_deref())
        .collect();
    if unit_versions.len() == 1 {
        let version = unit_versions.iter().next().unwrap();
        match root_rust_version {
            Some(root) if root != *version => conflicts.push(format!(
                "units declare rust-version {version} but the root manifest declares {root}; \
                 reconcile and re-run"
            )),
            None => warnings.push(format!(
                "units declare rust-version {version} but the root manifest does not; \
                 cargo will not enforce it"
            )),
            _ => {}
        }
    }
}

/// Reads `.ac/template/dependencies.toml` (or the legacy
/// `.ac/dependencies.toml`) and parses it into dependency specs
/// labelled for conflict messages. Invalid bodies warn and contribute
/// nothing — the same outcome the previous verbatim insert produced.
fn template_dependencies(root: &Path, warnings: &mut Vec<String>) -> BTreeMap<String, toml::Value> {
    let Ok(project_root) = workspace::project_config_root(root) else {
        return BTreeMap::new();
    };
    let deps_path = workspace::dependencies_path(&project_root);
    let legacy_deps = project_root.join(".ac").join("dependencies.toml");
    let text = std::fs::read_to_string(&deps_path)
        .ok()
        .or_else(|| std::fs::read_to_string(&legacy_deps).ok());
    let Some(text) = text else {
        return BTreeMap::new();
    };
    let Some(body) = workspace::normalize_dependencies_body(&text) else {
        warnings.push(
            "template dependencies.toml is not a valid [dependencies] body; \
             it is not carried into the migration"
                .to_owned(),
        );
        return BTreeMap::new();
    };
    let wrapped = format!("[dependencies]\n{body}");
    let Ok(value) = toml::from_str::<toml::Value>(&wrapped) else {
        return BTreeMap::new();
    };
    value
        .get("dependencies")
        .and_then(toml::Value::as_table)
        .map(|table| {
            table
                .iter()
                .map(|(name, spec)| (name.clone(), spec.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// Top-level `[dependencies]`/`[dev-dependencies]`/`[build-dependencies]`
/// tables of a parsed manifest.
fn manifest_dep_tables(value: &toml::Value) -> BTreeMap<String, BTreeMap<String, toml::Value>> {
    let mut out = BTreeMap::new();
    for section in DEPENDENCY_SECTIONS {
        if let Some(toml::Value::Table(entries)) = value.get(section) {
            out.insert(
                section.to_owned(),
                entries
                    .iter()
                    .map(|(name, spec)| (name.clone(), spec.clone()))
                    .collect(),
            );
        }
    }
    out
}

/// Verbatim `[profile.*]`/`[patch.*]`/`[replace]` tables from the old
/// root manifest, re-serialized so a rewrite does not silently drop
/// build-affecting settings.
fn carried_root_tables(text: &str, warnings: &mut Vec<String>) -> Vec<String> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let Ok(value) = toml::from_str::<toml::Value>(text) else {
        warnings.push(
            "old root Cargo.toml is not valid TOML; profile/patch/replace tables cannot \
             be carried into the migration"
                .to_owned(),
        );
        return Vec::new();
    };
    let Some(table) = value.as_table() else {
        return Vec::new();
    };
    let mut carried = Vec::new();
    for key in ["profile", "patch", "replace"] {
        let Some(sub) = table.get(key) else {
            continue;
        };
        let snippet = toml::to_string(&toml::Value::Table(toml::map::Map::from_iter([(
            key.to_owned(),
            sub.clone(),
        )])))
        .unwrap_or_default();
        if snippet.trim().is_empty() {
            warnings.push(format!(
                "old root Cargo.toml [{key}] could not be carried into the migration"
            ));
        } else {
            carried.push(snippet.trim_end().to_owned());
        }
    }
    if table
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(toml::Value::as_table)
        .is_some_and(|deps| !deps.is_empty())
    {
        warnings.push(
            "old root Cargo.toml [workspace.dependencies] is not carried; units using \
             workspace-inherited dependencies already conflict"
                .to_owned(),
        );
    }
    carried
}

/// Normalized view of one dependency spec for cross-manifest merging.
#[derive(Clone, Debug)]
struct DepSpec {
    /// Version requirement (`None` for git/path/registry-only specs).
    version: Option<String>,
    /// Union of `features` across contributing specs.
    features: BTreeSet<String>,
    /// `default-features = false` on every contributor.
    default_features_off: bool,
    /// `optional = true` on every contributor.
    optional: bool,
    /// `package = "..."` rename, when declared identically everywhere.
    package: Option<String>,
    /// Remaining keys (`git`, `path`, `registry`, ...) that must be
    /// identical across contributors.
    other: BTreeMap<String, toml::Value>,
}

impl DepSpec {
    /// Parses a TOML dependency spec. Returns `Err` with a reason for
    /// shapes that cannot be merged safely (workspace inheritance,
    /// non-table/non-string specs, malformed fields).
    fn parse(value: &toml::Value) -> Result<Self, String> {
        match value {
            toml::Value::String(version) => Ok(Self {
                version: Some(version.clone()),
                features: BTreeSet::new(),
                default_features_off: false,
                optional: false,
                package: None,
                other: BTreeMap::new(),
            }),
            toml::Value::Table(table) => {
                if table.contains_key("workspace") {
                    return Err(
                        "workspace-inherited dependency cannot be resolved during migration"
                            .to_owned(),
                    );
                }
                let mut spec = Self {
                    version: None,
                    features: BTreeSet::new(),
                    default_features_off: false,
                    optional: false,
                    package: None,
                    other: BTreeMap::new(),
                };
                for (key, val) in table {
                    match key.as_str() {
                        "version" => {
                            spec.version = Some(
                                val.as_str()
                                    .ok_or_else(|| "version must be a string".to_owned())?
                                    .to_owned(),
                            );
                        }
                        "features" => {
                            let items = val
                                .as_array()
                                .ok_or_else(|| "features must be an array".to_owned())?;
                            for item in items {
                                spec.features.insert(
                                    item.as_str()
                                        .ok_or_else(|| "features must be strings".to_owned())?
                                        .to_owned(),
                                );
                            }
                        }
                        "default-features" => {
                            spec.default_features_off = !val
                                .as_bool()
                                .ok_or_else(|| "default-features must be a bool".to_owned())?;
                        }
                        "optional" => {
                            spec.optional = val
                                .as_bool()
                                .ok_or_else(|| "optional must be a bool".to_owned())?;
                        }
                        "package" => {
                            spec.package = Some(
                                val.as_str()
                                    .ok_or_else(|| "package must be a string".to_owned())?
                                    .to_owned(),
                            );
                        }
                        _ => {
                            spec.other.insert(key.clone(), val.clone());
                        }
                    }
                }
                Ok(spec)
            }
            _ => Err("dependency spec must be a string or table".to_owned()),
        }
    }
}

/// Merges one dependency name's specs from every contributing
/// manifest. Compatible declarations union (features merge); version
/// requirements, sources, optional/default-features flags, renames,
/// and remaining keys must agree or the merge is a plan conflict.
fn merge_dep_specs(
    section: &str,
    name: &str,
    specs: &[(String, toml::Value)],
    conflicts: &mut Vec<String>,
) -> Option<DepSpec> {
    let mut parsed = Vec::with_capacity(specs.len());
    for (source, value) in specs {
        match DepSpec::parse(value) {
            Ok(spec) => parsed.push((source.clone(), spec)),
            Err(reason) => {
                conflicts.push(format!(
                    "dependency `{name}` in [{section}] declared by {source} cannot be \
                     merged: {reason}"
                ));
                return None;
            }
        }
    }
    let (_, first) = parsed.first()?;
    for (_, spec) in &parsed[1..] {
        if spec.version != first.version
            || spec.default_features_off != first.default_features_off
            || spec.optional != first.optional
            || spec.package != first.package
            || spec.other != first.other
        {
            conflicts.push(format!(
                "dependency `{name}` in [{section}] has incompatible specs ({}); \
                 reconcile the manifests and re-run",
                parsed
                    .iter()
                    .map(|(source, spec)| {
                        format!(
                            "{source}: {}",
                            render_dep_spec(spec).unwrap_or_else(|| "?".to_owned())
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            return None;
        }
    }
    let mut merged = first.clone();
    for (_, spec) in &parsed[1..] {
        merged.features.extend(spec.features.iter().cloned());
    }
    Some(merged)
}

/// `true` when `root` already satisfies every requirement `unit`
/// declares: same version/source, optional flag, default-features
/// choice, rename, and remaining keys, plus a feature superset.
fn dep_spec_covers(root: &DepSpec, unit: &DepSpec) -> bool {
    root.version == unit.version
        && root.default_features_off == unit.default_features_off
        && root.optional == unit.optional
        && root.package == unit.package
        && root.other == unit.other
        && unit.features.is_subset(&root.features)
}

/// Renders a merged spec as TOML value text: a bare `"req"` string
/// for the common case, otherwise an inline table. `None` when the
/// spec carries no version and no source keys.
fn render_dep_spec(spec: &DepSpec) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(version) = &spec.version {
        parts.push(format!("version = {}", toml_basic_string(version)));
    }
    if !spec.features.is_empty() {
        let items = spec
            .features
            .iter()
            .map(|f| toml_basic_string(f))
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(format!("features = [{items}]"));
    }
    if spec.default_features_off {
        parts.push("default-features = false".to_owned());
    }
    if spec.optional {
        parts.push("optional = true".to_owned());
    }
    if let Some(package) = &spec.package {
        parts.push(format!("package = {}", toml_basic_string(package)));
    }
    for (key, value) in &spec.other {
        parts.push(format!("{key} = {}", toml_value_repr(value)?));
    }
    if parts.is_empty() {
        return None;
    }
    if spec.version.is_some()
        && spec.features.is_empty()
        && !spec.default_features_off
        && !spec.optional
        && spec.package.is_none()
        && spec.other.is_empty()
    {
        return spec.version.as_ref().map(|v| toml_basic_string(v));
    }
    Some(format!("{{ {} }}", parts.join(", ")))
}

/// TOML basic-string quoting for values emitted into the manifest.
fn toml_basic_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// TOML key rendering: bare when the name allows it, quoted otherwise.
fn toml_key(name: &str) -> String {
    if !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        name.to_owned()
    } else {
        toml_basic_string(name)
    }
}

/// Renders a TOML value (scalar or array) by round-tripping a
/// single-key table through the serializer. Table-shaped values
/// return `None` — they cannot appear inside an inline table.
fn toml_value_repr(value: &toml::Value) -> Option<String> {
    let table = toml::Value::Table(toml::map::Map::from_iter([("v".to_owned(), value.clone())]));
    let text = toml::to_string(&table).ok()?;
    let rest = text.strip_prefix("v = ")?;
    Some(rest.trim_end().to_owned())
}

/// The TOML section header name of a line (`[dependencies]` ->
/// `dependencies`), or `None` for non-header lines, array-of-tables
/// headers, and headers with trailing non-comment text.
fn toml_section_name(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.starts_with('[') || trimmed.starts_with("[[") {
        return None;
    }
    let end = trimmed.find(']')?;
    let rest = trimmed[end + 1..].trim();
    if !rest.is_empty() && !rest.starts_with('#') {
        return None;
    }
    Some(trimmed[1..end].trim().to_owned())
}

/// Inserts `name = spec` lines into `manifest` under `[section]`,
/// creating the section at the end when absent. The caller validates
/// the result parses as TOML.
fn insert_dependency_entries(manifest: &str, section: &str, entries: &[DependencyEntry]) -> String {
    if entries.is_empty() {
        return manifest.to_owned();
    }
    let lines: Vec<&str> = manifest.lines().collect();
    let mut header_at = None;
    let mut insert_at = lines.len();
    for (index, line) in lines.iter().enumerate() {
        if toml_section_name(line).is_some() {
            if header_at.is_some() {
                insert_at = index;
                break;
            }
            if toml_section_name(line).as_deref() == Some(section) {
                header_at = Some(index);
            }
        }
    }
    let entry_lines: Vec<String> = entries
        .iter()
        .map(|entry| format!("{} = {}", toml_key(&entry.name), entry.spec))
        .collect();
    let mut out = String::with_capacity(manifest.len() + 256);
    if header_at.is_some() {
        // Insert before the next section header, keeping trailing
        // blank lines at the section's end.
        let mut pos = insert_at;
        while pos > 0 && lines[pos - 1].trim().is_empty() {
            pos -= 1;
        }
        for (index, line) in lines.iter().enumerate() {
            if index == pos {
                for entry in &entry_lines {
                    out.push_str(entry);
                    out.push('\n');
                }
            }
            out.push_str(line);
            out.push('\n');
        }
        if pos >= lines.len() {
            for entry in &entry_lines {
                out.push_str(entry);
                out.push('\n');
            }
        }
    } else {
        out.push_str(manifest);
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        let _ = writeln!(out, "[{section}]");
        for entry in &entry_lines {
            out.push_str(entry);
            out.push('\n');
        }
    }
    out
}

/// The array-of-tables header name of a line (`[[bin]]` -> `bin`).
fn toml_array_section_name(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.starts_with("[[") {
        return None;
    }
    let end = trimmed.find("]]")?;
    let rest = trimmed[end + 2..].trim();
    if !rest.is_empty() && !rest.starts_with('#') {
        return None;
    }
    Some(trimmed[2..end].trim().to_owned())
}

/// Parses a TOML `key = value` line's string value (`name = "a"`).
fn toml_kv_string(line: &str, key: &str) -> Option<String> {
    let (name, value) = line.split_once('=')?;
    if name.trim() != key {
        return None;
    }
    let parsed = toml::from_str::<toml::Table>(&format!("v = {}", value.trim())).ok()?;
    parsed
        .get("v")
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
}

/// Rewrites `path = "..."` inside each `[[bin]]` block whose name and
/// current path match a [`BinPathFix`]. Every fix must apply exactly
/// once; anything else is an error so the caller can refuse at plan
/// time rather than write a half-edited manifest.
fn rewrite_bin_paths(manifest: &str, fixes: &[BinPathFix]) -> Result<String, String> {
    if fixes.is_empty() {
        return Ok(manifest.to_owned());
    }
    let mut applied: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut out_lines: Vec<String> = Vec::new();
    let mut bin_block: Vec<String> = Vec::new();
    let mut in_bin = false;
    let flush = |block: &[String],
                 applied: &mut BTreeMap<(String, String), usize>,
                 out: &mut Vec<String>|
     -> Result<(), String> {
        if block.is_empty() {
            return Ok(());
        }
        let name = block.iter().find_map(|line| toml_kv_string(line, "name"));
        let path = block.iter().find_map(|line| toml_kv_string(line, "path"));
        let replacement = name.zip(path).and_then(|(name, path)| {
            fixes
                .iter()
                .find(|fix| fix.name == name && fix.from == path)
                .map(|fix| (name, path, fix.to.clone()))
        });
        if let Some((name, path, to)) = replacement {
            *applied.entry((name, path)).or_insert(0) += 1;
            for line in block {
                if toml_kv_string(line, "path").is_some() {
                    let indent = line.len() - line.trim_start().len();
                    out.push(format!(
                        "{}path = {}",
                        &line[..indent],
                        toml_basic_string(&to)
                    ));
                } else {
                    out.push(line.clone());
                }
            }
        } else {
            out.extend(block.iter().cloned());
        }
        Ok(())
    };
    for line in manifest.lines() {
        if toml_array_section_name(line).as_deref() == Some("bin") {
            flush(&bin_block, &mut applied, &mut out_lines)?;
            bin_block.clear();
            in_bin = true;
            bin_block.push(line.to_owned());
        } else if toml_section_name(line).is_some() || toml_array_section_name(line).is_some() {
            flush(&bin_block, &mut applied, &mut out_lines)?;
            bin_block.clear();
            in_bin = false;
            out_lines.push(line.to_owned());
        } else if in_bin {
            bin_block.push(line.to_owned());
        } else {
            out_lines.push(line.to_owned());
        }
    }
    flush(&bin_block, &mut applied, &mut out_lines)?;
    for fix in fixes {
        let count = applied
            .get(&(fix.name.clone(), fix.from.clone()))
            .copied()
            .unwrap_or(0);
        if count != 1 {
            return Err(format!(
                "bin `{}` path `{}` matched {count} [[bin]] blocks",
                fix.name, fix.from
            ));
        }
    }
    let mut out = out_lines.join("\n");
    out.push('\n');
    Ok(out)
}

/// `[package] autobins = false` detection via TOML parse; unparsable
/// manifests are treated as autobins-enabled.
fn manifest_autobins_disabled(text: &str) -> bool {
    let Ok(value) = toml::from_str::<toml::Value>(text) else {
        return false;
    };
    value
        .get("package")
        .and_then(|p| p.get("autobins"))
        .and_then(toml::Value::as_bool)
        == Some(false)
}

/// All `name = "..."` values inside `[[bin]]` sections.
fn manifest_bin_names(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut in_bin = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_bin = trimmed == "[[bin]]";
            continue;
        }
        if in_bin {
            if let Some(name) = trimmed
                .strip_prefix("name")
                .and_then(|rest| rest.trim_start().strip_prefix('='))
            {
                let value = name.trim();
                if let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
                    names.insert(inner.to_owned());
                }
            }
        }
    }
    names
}

/// Builds the migrated [`SourceBinding`] for one unit.
fn unit_source_binding(
    rel_workspace: &str,
    dir_name: &str,
    unit: &PlannedUnit,
    old: Option<&WorkUnitBinding>,
) -> Option<SourceBinding> {
    let source_rel = unit.source_to.clone()?;
    let is_rust = is_rust_source(&source_rel);
    let join = |parts: &[&str]| {
        parts
            .iter()
            .fold(PathBuf::from(rel_workspace), |mut p, part| {
                p.push(part);
                p
            })
    };
    Some(SourceBinding {
        path: PathBuf::from(rel_workspace).join(&source_rel),
        language: old
            .and_then(|b| b.source.as_ref())
            .and_then(|s| s.language.clone())
            .or_else(|| is_rust.then(|| "rust".to_owned())),
        manifest: Some(join(&["Cargo.toml"])),
        bin: is_rust.then(|| dir_name.to_owned()),
        case_root: Some(join(&["testcases", dir_name])),
        config_dir: Some(join(&[".ac", "units", dir_name])),
        analysis_dir: Some(join(&[".ac", "units", dir_name, "analysis"])),
    })
}

/// Template pin recorded on migrated bindings, mirroring
/// `migrate_shared_units`.
fn template_pin_record(meta: &WorkspaceMeta) -> ac_services::work_unit::TemplatePinRecord {
    ac_services::work_unit::TemplatePinRecord {
        source: meta.template.name.clone(),
        version: meta.template.version.clone(),
        sha256: meta.template.sha256.clone(),
        applied_at_ms: Some(meta.updated_at),
    }
}

/// Default backup root: `<workspace>/.ac/migration/<utc-millis>`.
fn default_backup_dir(root: &Path) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    root.join(".ac").join("migration").join(format!("{stamp}"))
}

/// The backup directory must not swallow workspace content: it cannot
/// be the workspace root, an ancestor of it, or sit inside the
/// single-package asset roots the migration writes.
fn validate_backup_dir(root: &Path, backup: &Path) -> Result<(), WorkspaceError> {
    if backup == root || root.starts_with(backup) {
        return Err(WorkspaceError::Conflict(format!(
            "backup directory {} must not contain the workspace {}",
            backup.display(),
            root.display()
        )));
    }
    for protected in [
        root.join("src"),
        root.join("testcases"),
        work_unit::shared_units_dir(root),
    ] {
        if backup.starts_with(&protected) {
            return Err(WorkspaceError::Conflict(format!(
                "backup directory {} must not live inside {}",
                backup.display(),
                protected.display()
            )));
        }
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(format!("{:x}", Sha256::digest(&bytes)))
}

/// Executes a conflict-free plan. Order matters: every user file move
/// happens before the metadata flip so resolution never sees a
/// half-migrated tree for longer than necessary; the journal records
/// the run for manual rollback.
#[allow(clippy::too_many_lines)]
fn apply_layout_migration(
    root: &Path,
    meta: &WorkspaceMeta,
    plan: MigrationPlan,
    bindings: &[(String, WorkUnitBinding)],
) -> Result<MigrationReport, WorkspaceError> {
    let backup = plan.backup_dir.clone();
    std::fs::create_dir_all(backup.join("units"))?;
    // Before-images for manual rollback.
    for (name, src) in [
        ("Cargo.toml.before", root.join("Cargo.toml")),
        ("workspace.json.before", root.join(".ac/workspace.json")),
    ] {
        if src.is_file() {
            std::fs::copy(&src, backup.join(name))?;
        }
    }
    write_journal(&backup, "in_progress", &plan, &[])?;

    let mut files_moved = 0usize;
    for mv in &plan.moves {
        if !mv.from.exists() {
            continue; // already relocated by an earlier partial run
        }
        if mv.to.exists() {
            // Re-verify: identical leftovers stay put, anything else
            // aborts rather than overwriting user content.
            let same = std::fs::read(&mv.from)
                .ok()
                .zip(std::fs::read(&mv.to).ok())
                .is_some_and(|(a, b)| a == b);
            if !same {
                return Err(WorkspaceError::Conflict(format!(
                    "destination {} appeared during migration; refusing to overwrite",
                    mv.to.display()
                )));
            }
            continue;
        }
        if let Some(parent) = mv.to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(&mv.from, &mv.to).map_err(|err| {
            WorkspaceError::Io(std::io::Error::new(
                err.kind(),
                format!(
                    "cannot move {} -> {}: {err}",
                    mv.from.display(),
                    mv.to.display()
                ),
            ))
        })?;
        files_moved += 1;
    }
    for dir in &plan.dirs {
        if !dir.exists() {
            std::fs::create_dir_all(dir)?;
        }
    }
    // Leftover per-problem directories move intact into the backup —
    // manifests, lockfiles, target/, and any unmigrated files survive.
    for (from, to) in &plan.unit_dir_moves {
        if !from.exists() {
            continue;
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(from, to)?;
    }

    // Root manifest: rewrite ac-generated/absent manifests, append
    // [[bin]] entries to user-managed [package] manifests.
    apply_manifest(root, meta, &plan.manifest)?;

    // Metadata flip: layout marker is the resolution switch.
    let mut new_meta = meta.clone();
    new_meta.layout = WorkspaceLayout::SinglePackage;
    new_meta.updated_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let meta_file = root.join(".ac/workspace.json");
    let meta_json = serde_json::to_string_pretty(&new_meta)
        .map_err(|err| WorkspaceError::Conflict(format!("cannot encode metadata: {err}")))?;
    std::fs::write(&meta_file, format!("{meta_json}\n"))?;

    // Migrated bindings keep their unit_id; units that never had a
    // persisted record get synthesized shared records.
    for (unit, binding) in bindings {
        let record_dir = work_unit::shared_unit_record_dir(root, unit);
        let record_path = work_unit::unit_record_path(&record_dir);
        if record_path.exists() {
            return Err(WorkspaceError::Conflict(format!(
                "{} already exists; refusing to overwrite a unit record",
                record_path.display()
            )));
        }
        work_unit::write_record(&record_dir, binding)?;
    }

    let journal_entries: Vec<serde_json::Value> = plan
        .units
        .iter()
        .map(|unit| {
            serde_json::json!({
                "task": unit.task,
                "unit": unit.unit,
                "unit_id": unit.unit_id,
                "source_from": unit.source_from,
                "source_to": unit.source_to,
                "source_sha256": unit.source_sha256,
                "record_from": unit.record_from,
                "record_to": unit.record_to,
            })
        })
        .collect();
    write_journal(&backup, "completed", &plan, &journal_entries)?;
    Ok(MigrationReport {
        applied: true,
        plan,
        files_moved,
        journal: Some(backup.join("journal.json")),
    })
}

/// Writes/rewrites the root `Cargo.toml` per the manifest plan.
fn apply_manifest(
    root: &Path,
    meta: &WorkspaceMeta,
    plan: &ManifestPlan,
) -> Result<(), WorkspaceError> {
    let path = root.join("Cargo.toml");
    match plan.action.as_str() {
        "rewrite" => {
            let mut manifest = format!(
                "# Generated by ac — single Cargo package; one [[bin]] per task.\n\
                 [package]\nname = \"{}\"\nversion = \"0.1.0\"\nedition = \"{}\"\n",
                workspace::contest_package_name(&meta.contest),
                plan.edition.as_deref().unwrap_or("2021")
            );
            if let Some(rust_version) = &plan.rust_version {
                let _ = writeln!(manifest, "rust-version = \"{rust_version}\"");
            }
            manifest.push_str("\n[workspace]\nresolver = \"2\"\n");
            // Settings the old root manifest carried that the rewrite
            // would otherwise drop (profiles, patches, replaces).
            for table in &plan.preserved_tables {
                manifest.push('\n');
                manifest.push_str(table);
                manifest.push('\n');
            }
            // Dependencies merged at plan time from the unit manifests,
            // the project template, and the old root manifest — never
            // the template alone, which would silently replace what
            // past units actually declared.
            for section in DEPENDENCY_SECTIONS {
                let Some(entries) = plan.dependencies.get(section) else {
                    continue;
                };
                if entries.is_empty() {
                    continue;
                }
                let _ = writeln!(manifest, "\n[{section}]");
                for entry in entries {
                    let _ = writeln!(manifest, "{} = {}", toml_key(&entry.name), entry.spec);
                }
            }
            for bin in &plan.bins {
                let _ = writeln!(
                    manifest,
                    "\n[[bin]]\nname = \"{}\"\npath = \"{}\"",
                    bin.name, bin.path
                );
            }
            std::fs::write(&path, manifest)?;
        }
        "append_bins" | "merge_dependencies" => {
            let mut text = std::fs::read_to_string(&path).unwrap_or_default();
            if !plan.bin_path_fixes.is_empty() {
                text = rewrite_bin_paths(&text, &plan.bin_path_fixes).map_err(|err| {
                    WorkspaceError::Conflict(format!(
                        "cannot rewrite [[bin]] paths in {}: {err}",
                        path.display()
                    ))
                })?;
            }
            for section in DEPENDENCY_SECTIONS {
                let Some(entries) = plan.dependencies.get(section) else {
                    continue;
                };
                if entries.is_empty() {
                    continue;
                }
                text = insert_dependency_entries(&text, section, entries);
            }
            if (!plan.dependencies.is_empty() || !plan.bin_path_fixes.is_empty())
                && toml::from_str::<toml::Value>(&text).is_err()
            {
                return Err(WorkspaceError::Conflict(format!(
                    "merged {} would not parse as TOML",
                    path.display()
                )));
            }
            if !text.ends_with('\n') {
                text.push('\n');
            }
            for bin in &plan.bins {
                let _ = writeln!(
                    text,
                    "\n[[bin]]\nname = \"{}\"\npath = \"{}\"",
                    bin.name, bin.path
                );
            }
            std::fs::write(&path, text)?;
        }
        _ => {}
    }
    Ok(())
}

/// Journal recording plan + outcome inside the backup directory.
fn write_journal(
    backup: &Path,
    status: &str,
    plan: &MigrationPlan,
    units: &[serde_json::Value],
) -> Result<(), WorkspaceError> {
    let journal = serde_json::json!({
        "format_version": 1,
        "status": status,
        "workspace_root": plan.workspace_root,
        "backup_dir": plan.backup_dir,
        "manifest_action": plan.manifest.action,
        "moves": plan.moves.iter().map(|m| serde_json::json!({
            "from": m.from, "to": m.to,
        })).collect::<Vec<_>>(),
        "unit_dir_moves": plan.unit_dir_moves.iter().map(|(f, t)| serde_json::json!({
            "from": f, "to": t,
        })).collect::<Vec<_>>(),
        "units": units,
        "note": "rollback: restore Cargo.toml.before and workspace.json.before, \
                 move backup units/* back to the workspace root, and remove \
                 src/, testcases/<unit>/, and .ac/units/<unit>/ additions; \
                 git is the recommended rollback when the tree is committed",
    });
    let text = serde_json::to_string_pretty(&journal)
        .map_err(|err| WorkspaceError::Conflict(format!("cannot encode journal: {err}")))?;
    std::fs::write(backup.join("journal.json"), format!("{text}\n"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    /// Builds a legacy per-problem Algorithm workspace fixture:
    /// virtual root manifest, `a/` and `b/` packages, persisted
    /// bindings, cases, analysis, and config files.
    fn legacy_workspace(root: &Path) {
        write(
            &root.join("Cargo.toml"),
            "# Generated by ac — cargo workspace over per-problem packages.\n\
             [workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n",
        );
        write(&root.join(".gitignore"), "/target\n");
        let meta = serde_json::json!({
            "format_version": 1,
            "contest": "abc351",
            "problems": ["a", "b"],
            "tasks": {"abc351_a": "a", "abc351_b": "b"},
            "template": {"name": "rust-std", "version": "1", "sha256": "00"},
            "updated_at": 1,
        });
        write(
            &root.join(".ac/workspace.json"),
            &serde_json::to_string_pretty(&meta).unwrap(),
        );
        for unit in ["a", "b"] {
            write(
                &root.join(unit).join("Cargo.toml"),
                &format!(
                    "[package]\nname = \"{unit}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                     [[bin]]\nname = \"{unit}\"\npath = \"src/main.rs\"\n"
                ),
            );
            write(
                &root.join(unit).join("src/main.rs"),
                &format!("fn main() {{ println!(\"{unit}\"); }}\n"),
            );
            write(&root.join(unit).join("testcases/case1.in"), "3 1 2\n");
            write(&root.join(unit).join("testcases/case1.out"), "6\n");
            write(
                &root.join(unit).join("testcases/samples/sample-1.in"),
                "1\n",
            );
            write(&root.join(unit).join("analysis/spec.json"), "{}");
            write(
                &root.join(unit).join("problem.toml"),
                "[testing]\nauto = true\n",
            );
            let binding = WorkUnitBinding::new_official(
                &format!("ws/{unit}"),
                UnitKind::Algorithm,
                OfficialAttachment::atcoder(
                    ProblemRef::new("abc351", format!("abc351_{unit}")).unwrap(),
                ),
                Some(SourceBinding {
                    path: PathBuf::from(format!("ws/{unit}/src/main.rs")),
                    language: Some("rust".to_owned()),
                    ..SourceBinding::default()
                }),
                None,
            );
            write(
                &work_unit::unit_binding_path(&root.join(unit)),
                &serde_json::to_string_pretty(&binding).unwrap(),
            );
        }
    }

    #[test]
    fn preview_reports_plan_without_writing() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        legacy_workspace(&root);
        let report = migrate_layout(&root, &MigrateOptions::default()).unwrap();
        assert!(!report.applied);
        assert!(
            report.plan.conflicts.is_empty(),
            "{:?}",
            report.plan.conflicts
        );
        assert_eq!(report.plan.units.len(), 2);
        // Nothing was written: old layout intact.
        assert!(root.join("a/src/main.rs").is_file());
        assert!(root.join("a/.ac/unit.json").is_file());
        assert!(!root.join("src/a.rs").exists());
        let meta = workspace::read_meta(&root).unwrap();
        assert_eq!(meta.layout, WorkspaceLayout::PerProblem);
    }

    #[test]
    fn apply_produces_single_package_layout() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        legacy_workspace(&root);
        let old_binding = work_unit::read_binding(&root.join("a")).unwrap();
        let old_id = old_binding.unit_id.clone();
        let report = migrate_layout(
            &root,
            &MigrateOptions {
                apply: true,
                backup_dir: Some(temp.path().join("backup")),
            },
        )
        .unwrap();
        assert!(report.applied);
        assert_eq!(report.plan.conflicts, Vec::<String>::new());

        // New layout files.
        assert!(root.join("src/a.rs").is_file());
        assert!(root.join("src/b.rs").is_file());
        assert!(root.join("testcases/a/case1.in").is_file());
        assert!(root.join("testcases/a/samples/sample-1.in").is_file());
        assert!(root.join(".ac/units/a/analysis/spec.json").is_file());
        assert!(root.join(".ac/units/a/problem.toml").is_file());
        assert!(root.join(".ac/units/a/unit.json").is_file());
        // Old dirs preserved in backup, not deleted.
        assert!(temp.path().join("backup/units/a/Cargo.toml").is_file());
        assert!(temp.path().join("backup/units/a/.ac/unit.json").is_file());
        assert!(!root.join("a").exists());
        // Root manifest rewritten.
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        assert!(manifest.contains("[package]"));
        assert!(manifest.contains("name = \"a\"\npath = \"src/a.rs\""));
        // Meta flipped.
        assert_eq!(
            workspace::read_meta(&root).unwrap().layout,
            WorkspaceLayout::SinglePackage
        );
        // Binding keeps unit_id and records shared locations.
        let binding =
            work_unit::read_record_checked(&work_unit::shared_unit_record_dir(&root, "a"))
                .unwrap()
                .unwrap();
        assert_eq!(binding.unit_id, old_id);
        let source = binding.source.unwrap();
        // The fixture workspace is its own project root, so binding
        // paths are workspace-relative (nested workspaces prefix them).
        assert_eq!(source.path, PathBuf::from("src/a.rs"));
        assert_eq!(source.bin.as_deref(), Some("a"));
        assert!(source.manifest.is_some());
        assert!(source.case_root.is_some());
        // Journal written.
        assert!(temp.path().join("backup/journal.json").is_file());
    }

    #[test]
    fn conflict_on_existing_source_aborts_before_writes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        legacy_workspace(&root);
        write(&root.join("src/a.rs"), "fn main() {}\n// different\n");
        let err = migrate_layout(
            &root,
            &MigrateOptions {
                apply: true,
                backup_dir: Some(temp.path().join("backup")),
            },
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("conflict") || msg.contains("refused"), "{msg}");
        // Nothing moved.
        assert!(root.join("a/src/main.rs").is_file());
        assert!(!root.join("testcases/a").exists());
        assert!(!temp.path().join("backup").exists());
    }

    #[test]
    fn identical_destination_is_skipped_not_conflicted() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        legacy_workspace(&root);
        // Same bytes already at src/a.rs: skipped, source stays in backup.
        write(&root.join("src/a.rs"), "fn main() { println!(\"a\"); }\n");
        let report = migrate_layout(
            &root,
            &MigrateOptions {
                apply: true,
                backup_dir: Some(temp.path().join("backup")),
            },
        )
        .unwrap();
        assert!(
            report.plan.conflicts.is_empty(),
            "{:?}",
            report.plan.conflicts
        );
        let canonical = ac_services::paths::canonicalize(&root);
        assert!(report.plan.identical.contains(&canonical.join("src/a.rs")));
        assert!(report.applied);
    }

    #[test]
    fn second_run_is_noop() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        legacy_workspace(&root);
        migrate_layout(
            &root,
            &MigrateOptions {
                apply: true,
                backup_dir: Some(temp.path().join("backup")),
            },
        )
        .unwrap();
        let second = migrate_layout(&root, &MigrateOptions::default()).unwrap();
        assert!(second.plan.already_single_package);
        assert!(second.plan.moves.is_empty());
        let third = migrate_layout(
            &root,
            &MigrateOptions {
                apply: true,
                backup_dir: Some(temp.path().join("backup2")),
            },
        )
        .unwrap();
        assert!(!third.applied);
        assert!(!temp.path().join("backup2").exists());
    }

    #[test]
    fn heuristic_workspace_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        legacy_workspace(&root);
        let meta_path = root.join(".ac/workspace.json");
        let mut meta: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
        meta["contest"] = serde_json::json!("ahc001");
        write(&meta_path, &serde_json::to_string_pretty(&meta).unwrap());
        assert!(migrate_layout(&root, &MigrateOptions::default()).is_err());
    }

    #[test]
    fn unit_paths_resolve_single_package_after_migration() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        legacy_workspace(&root);
        migrate_layout(
            &root,
            &MigrateOptions {
                apply: true,
                backup_dir: Some(temp.path().join("backup")),
            },
        )
        .unwrap();
        let canonical = ac_services::paths::canonicalize(&root);
        let paths = ac_services::unit_layout::unit_paths(&canonical, "a").unwrap();
        assert_eq!(
            paths.layout,
            ac_services::unit_layout::UnitLayout::SinglePackage
        );
        assert_eq!(paths.source, canonical.join("src/a.rs"));
        assert_eq!(paths.case_root, canonical.join("testcases/a"));
        assert_eq!(paths.meta_dir, canonical.join(".ac/units/a"));
        // Locate through a source-path hint.
        let located = work_unit::locate_unit_for_path(&canonical.join("src/a.rs"))
            .unwrap()
            .expect("binding");
        assert_eq!(located.unit_name().as_deref(), Some("a"));
    }

    /// Unit manifest text matching the ac-generated shape plus extra
    /// `[dependencies]` entries.
    fn unit_manifest(unit: &str, deps: &str) -> String {
        format!(
            "[package]\nname = \"{unit}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [[bin]]\nname = \"{unit}\"\npath = \"src/main.rs\"\n\n\
             [dependencies]\n{deps}"
        )
    }

    #[test]
    fn rewrite_merges_unit_dependencies_and_template() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        legacy_workspace(&root);
        write(
            &root.join("a/Cargo.toml"),
            &unit_manifest(
                "a",
                "proconio = \"0.18\"\nserde = { version = \"1\", features = [\"derive\"] }\n",
            ),
        );
        write(
            &root.join("b/Cargo.toml"),
            &unit_manifest("b", "serde = \"1\"\n"),
        );
        write(
            &root.join(".ac/template/dependencies.toml"),
            "itertools = \"0.10\"\n",
        );
        let report = migrate_layout(
            &root,
            &MigrateOptions {
                apply: true,
                backup_dir: Some(temp.path().join("backup")),
            },
        )
        .unwrap();
        assert!(
            report.plan.conflicts.is_empty(),
            "{:?}",
            report.plan.conflicts
        );
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        // Unit deps survive the rewrite — the template no longer
        // replaces what past units actually declared.
        assert!(manifest.contains("proconio = \"0.18\""), "{manifest}");
        // Compatible specs union: serde keeps the derive feature.
        assert!(
            manifest.contains("serde = { version = \"1\", features = [\"derive\"] }"),
            "{manifest}"
        );
        // Template deps still apply to the merged package.
        assert!(manifest.contains("itertools = \"0.10\""), "{manifest}");
        // The merged manifest must itself be valid TOML cargo accepts.
        toml::from_str::<toml::Value>(&manifest).unwrap();
    }

    #[test]
    fn rewrite_conflicts_on_incompatible_dependency_specs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        legacy_workspace(&root);
        write(
            &root.join("a/Cargo.toml"),
            &unit_manifest("a", "serde = \"1\"\n"),
        );
        write(
            &root.join("b/Cargo.toml"),
            &unit_manifest("b", "serde = \"2\"\n"),
        );
        // Preview surfaces the conflict without writing anything.
        let preview = migrate_layout(&root, &MigrateOptions::default()).unwrap();
        assert!(
            preview
                .plan
                .conflicts
                .iter()
                .any(|c| c.contains("serde") && c.contains("incompatible")),
            "{:?}",
            preview.plan.conflicts
        );
        assert!(root.join("a/Cargo.toml").is_file());
        assert!(!root.join("src/a.rs").exists());
        let err = migrate_layout(
            &root,
            &MigrateOptions {
                apply: true,
                backup_dir: Some(temp.path().join("backup")),
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("refused"), "{err}");
        // Nothing moved, nothing rewritten.
        assert!(root.join("a/src/main.rs").is_file());
        assert!(!temp.path().join("backup").exists());
    }

    #[test]
    fn rewrite_conflicts_on_edition_mismatch() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        legacy_workspace(&root);
        write(
            &root.join("a/Cargo.toml"),
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2018\"\n\n\
             [[bin]]\nname = \"a\"\npath = \"src/main.rs\"\n",
        );
        let preview = migrate_layout(&root, &MigrateOptions::default()).unwrap();
        assert!(
            preview.plan.conflicts.iter().any(|c| c.contains("edition")),
            "{:?}",
            preview.plan.conflicts
        );
    }

    #[test]
    fn rewrite_conflicts_on_bin_path_mismatch() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        legacy_workspace(&root);
        write(
            &root.join("a/Cargo.toml"),
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [[bin]]\nname = \"a\"\npath = \"src/other.rs\"\n",
        );
        let preview = migrate_layout(&root, &MigrateOptions::default()).unwrap();
        assert!(
            preview.plan.conflicts.iter().any(|c| c.contains("[[bin]]")),
            "{:?}",
            preview.plan.conflicts
        );
    }

    #[test]
    fn rewrite_conflicts_on_build_script_and_extra_targets() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        legacy_workspace(&root);
        write(&root.join("a/build.rs"), "fn main() {}\n");
        std::fs::create_dir_all(root.join("b/tests")).unwrap();
        write(&root.join("b/tests/it.rs"), "#[test] fn t() {}\n");
        let preview = migrate_layout(&root, &MigrateOptions::default()).unwrap();
        assert!(
            preview
                .plan
                .conflicts
                .iter()
                .any(|c| c.contains("build script")),
            "{:?}",
            preview.plan.conflicts
        );
        assert!(
            preview
                .plan
                .conflicts
                .iter()
                .any(|c| c.contains("extra cargo targets")),
            "{:?}",
            preview.plan.conflicts
        );
    }

    #[test]
    fn append_bins_merges_missing_unit_dependencies() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        legacy_workspace(&root);
        // User-managed [package] root manifest covering both bins with
        // paths into the per-problem directories (stale after the move).
        write(
            &root.join("Cargo.toml"),
            "# user managed\n[package]\nname = \"ws\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [dependencies]\nserde = { version = \"1\", features = [\"derive\"] }\n\n\
             [[bin]]\nname = \"a\"\npath = \"a/src/main.rs\"\n\n\
             [[bin]]\nname = \"b\"\npath = \"b/src/main.rs\"\n",
        );
        write(
            &root.join("a/Cargo.toml"),
            &unit_manifest("a", "serde = \"1\"\nproconio = \"0.18\"\n"),
        );
        write(
            &root.join("b/Cargo.toml"),
            &unit_manifest("b", "itertools = \"0.10\"\n"),
        );
        let report = migrate_layout(
            &root,
            &MigrateOptions {
                apply: true,
                backup_dir: Some(temp.path().join("backup")),
            },
        )
        .unwrap();
        assert!(
            report.plan.conflicts.is_empty(),
            "{:?}",
            report.plan.conflicts
        );
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        // serde was already satisfied by the root manifest (feature
        // superset) — only genuinely missing deps are appended.
        assert!(manifest.contains("proconio = \"0.18\""), "{manifest}");
        assert!(manifest.contains("itertools = \"0.10\""), "{manifest}");
        // The user's own serde line is untouched.
        assert!(
            manifest.contains("serde = { version = \"1\", features = [\"derive\"] }"),
            "{manifest}"
        );
        // Stale bin paths into the unit dirs are rewritten to the
        // post-migration sources.
        assert!(manifest.contains("path = \"src/a.rs\""), "{manifest}");
        assert!(manifest.contains("path = \"src/b.rs\""), "{manifest}");
        assert!(!manifest.contains("a/src/main.rs"), "{manifest}");
        toml::from_str::<toml::Value>(&manifest).unwrap();
    }

    #[test]
    fn append_bins_conflicts_on_uncovered_dependency() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        legacy_workspace(&root);
        write(
            &root.join("Cargo.toml"),
            "[package]\nname = \"ws\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [dependencies]\nserde = \"1\"\n",
        );
        write(
            &root.join("a/Cargo.toml"),
            &unit_manifest(
                "a",
                "serde = { version = \"1\", features = [\"derive\"] }\n",
            ),
        );
        let preview = migrate_layout(&root, &MigrateOptions::default()).unwrap();
        assert!(
            preview
                .plan
                .conflicts
                .iter()
                .any(|c| c.contains("serde") && c.contains("root manifest")),
            "{:?}",
            preview.plan.conflicts
        );
    }
}
