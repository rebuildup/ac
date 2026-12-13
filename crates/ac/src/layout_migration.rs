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
//!   recommended rollback; see `docs/migration.md`).
//!
//! Bare invocation previews; [`MigrateOptions::apply`] performs.

use std::collections::BTreeSet;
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
    /// `[package]` manifest gaining `[[bin]]` entries), or `keep`.
    pub action: String,
    /// `[[bin]]` entries the migration ensures exist (rewrite writes
    /// every Rust unit; append adds only the missing ones).
    pub bins: Vec<BinSpec>,
    /// Human-readable note (e.g. bins left to cargo autodiscovery).
    pub note: Option<String>,
}

/// One `[[bin]]` target the shared manifest must declare.
#[derive(Clone, Debug, Serialize)]
pub struct BinSpec {
    /// Cargo bin name (the unit label).
    pub name: String,
    /// Workspace-relative source path (`src/a.rs`, `src/bin/a.rs`).
    pub path: String,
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

/// `[[bin]]` entries the shared manifest must declare, plus the
/// rewrite/append/keep decision for the root `Cargo.toml`.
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
        return ManifestPlan {
            action: "rewrite".to_owned(),
            bins,
            note: None,
        };
    }
    if !has_package {
        conflicts.push(format!(
            "{} is a virtual [workspace] manifest without [package]; \
             convert it manually or regenerate the workspace",
            manifest_path.display()
        ));
        return ManifestPlan {
            action: "keep".to_owned(),
            bins: needed,
            note: Some("virtual manifest cannot host [[bin]] targets".to_owned()),
        };
    }
    if needed.is_empty() {
        return ManifestPlan {
            action: "keep".to_owned(),
            bins: needed,
            note: Some(if has_workspace {
                "user-managed manifest already covers every unit bin; left untouched".to_owned()
            } else {
                "user-managed [package] manifest; src/bin units rely on cargo autodiscovery"
                    .to_owned()
            }),
        };
    }
    ManifestPlan {
        action: "append_bins".to_owned(),
        bins: needed,
        note: Some("user-managed manifest preserved; missing [[bin]] entries appended".to_owned()),
    }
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
                 [package]\nname = \"{}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                 [workspace]\n",
                workspace::contest_package_name(&meta.contest)
            );
            // Preserve user-declared dependency bodies from
            // `.ac/template/dependencies.toml` (or the legacy
            // `.ac/dependencies.toml` location).
            if let Ok(project_root) = workspace::project_config_root(root) {
                let deps_path = workspace::dependencies_path(&project_root);
                let legacy_deps = project_root.join(".ac").join("dependencies.toml");
                let deps_text = std::fs::read_to_string(&deps_path)
                    .ok()
                    .or_else(|| std::fs::read_to_string(&legacy_deps).ok());
                if let Some(body) =
                    deps_text.and_then(|text| workspace::normalize_dependencies_body(&text))
                {
                    manifest.push_str("\n[dependencies]\n");
                    manifest.push_str(&body);
                    manifest.push('\n');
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
        "append_bins" => {
            let mut text = std::fs::read_to_string(&path).unwrap_or_default();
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
}
