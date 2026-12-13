//! Contest workspace generation (issue #23, C-04).
//!
//! Layout is deliberately cargo-compete-compatible so existing
//! cargo-compete workspaces can be adopted and generated trees remain
//! usable by `cargo build`/`cargo test` and ordinary Git/editor tooling:
//! the workspace root is itself a Cargo workspace whose members are
//! per-problem packages named by the task's short label (`a`, `b`, …).
//!
//! ```text
//! <workspace_root>/
//! ├── Cargo.toml            # [workspace] members = problem dirs
//! ├── .gitignore            # /target
//! ├── .ac/
//! │   ├── workspace.json     # ac metadata: format version, contest, tasks, template pin
//! │   └── template/          # project-owned template bundle and dependencies
//! └── <task>/               # e.g. a/
//!     ├── Cargo.toml        # bin package
//!     ├── src/main.rs       # pinned template (never overwritten)
//!     └── testcases/        # reserved for generated cases (#26)
//! ```
//!
//! ac metadata lives in `.ac/workspace.json` — cargo-compete's
//! `compete.toml` is *not* emitted (its schema is cargo-compete's own);
//! adoption detects it instead. See `docs/workspace-layout.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use ac_network::parsers::problem::TaskSummary;
use ac_services::problem_ref::ProblemRef;
use ac_services::store::Store;
use ac_services::work_unit::{
    OfficialAttachment, SourceBinding, TemplatePinRecord, UnitKind, WorkUnitBinding,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Version of the `.ac/workspace.json` format; bump on incompatible
/// changes so adopters can refuse stale metadata.
pub const WORKSPACE_FORMAT_VERSION: u32 = 1;

/// Identifier of the pinned Rust starter template.
pub const TEMPLATE_NAME: &str = "rust-std";
/// Template revision; bump when [`RUST_MAIN_TEMPLATE`] changes.
pub const TEMPLATE_VERSION: &str = "1";

/// Pinned starter source written to each problem's `src/main.rs`.
/// Competitive-programming stdin→stdout skeleton; users replace the body.
pub const RUST_MAIN_TEMPLATE: &str = r#"use std::io::{self, Read, Write};

fn main() {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).expect("read stdin");
    let mut out = io::BufWriter::new(io::stdout());
    // TODO: solve
    let _ = writeln!(out);
}
"#;

/// One generated (or adopted) problem directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProblemDir {
    /// Task screen name from the official task list (`abc351_a`).
    pub task: String,
    /// Directory name under the workspace root (`a`).
    pub name: String,
    /// Absolute path of the problem directory.
    pub path: PathBuf,
    /// `true` when files already existed and were kept untouched.
    pub pre_existing: bool,
}

/// Result of [`generate`] or [`adopt`].
#[derive(Clone, Debug, Default, Serialize)]
pub struct GeneratedWorkspace {
    /// Workspace root the session is bound to.
    pub root: PathBuf,
    /// Problem directories in task-list order.
    pub problems: Vec<ProblemDir>,
    /// Paths of files this call wrote.
    pub files_written: Vec<PathBuf>,
    /// Paths of files kept because they already existed.
    pub files_kept: Vec<PathBuf>,
    /// `true` when `git init` ran during this call.
    pub git_initialized: bool,
    /// Non-fatal notes (e.g. existing files that diverged).
    pub warnings: Vec<String>,
}

/// Errors from workspace generation/adoption.
#[derive(Debug)]
pub enum WorkspaceError {
    /// Filesystem failure.
    Io(std::io::Error),
    /// A name/path collision that cannot be resolved safely.
    Conflict(String),
    /// The target directory holds an incompatible ac workspace.
    Incompatible(String),
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::Conflict(msg) | Self::Incompatible(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for WorkspaceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for WorkspaceError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// On-disk ac metadata (`.ac/workspace.json`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspaceMeta {
    /// [`WORKSPACE_FORMAT_VERSION`].
    pub format_version: u32,
    /// Contest slug this workspace serves.
    pub contest: String,
    /// Problem directory names in task-list order.
    pub problems: Vec<String>,
    /// Task screen name → directory name.
    pub tasks: BTreeMap<String, String>,
    /// Template pin: name, version, SHA-256 of the template source.
    pub template: TemplatePin,
    /// When the metadata was last written (unix millis).
    pub updated_at: i64,
}

/// Pinned template identity.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TemplatePin {
    /// Built-in template name or project template path.
    pub name: String,
    /// Built-in or project-declared version.
    pub version: String,
    /// SHA-256 of the applied template file set.
    pub sha256: String,
}

#[derive(Clone, Debug)]
struct TemplateFile {
    target: PathBuf,
    contents: Vec<u8>,
}

#[derive(Clone, Debug)]
struct TemplateBundle {
    pin: TemplatePin,
    files: Vec<TemplateFile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TemplateManifest {
    format_version: u32,
    name: Option<String>,
    version: Option<String>,
    applies_to: Vec<UnitKind>,
    files: Vec<TemplateManifestFile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TemplateManifestFile {
    source: String,
    target: String,
}

fn template_pin() -> TemplatePin {
    let sha256 = format!("{:x}", Sha256::digest(RUST_MAIN_TEMPLATE.as_bytes()));
    TemplatePin {
        name: TEMPLATE_NAME.to_owned(),
        version: TEMPLATE_VERSION.to_owned(),
        sha256,
    }
}

fn template_bundle(root: &Path, kind: UnitKind) -> Result<TemplateBundle, WorkspaceError> {
    let project_root = project_config_root(root)?;
    reject_symlink(&project_root.join(".ac"))?;
    let template_root = project_root.join(".ac/template");
    reject_symlink(&template_root)?;
    if !template_root.exists() {
        return Ok(builtin_template_bundle());
    }
    if !template_root.is_dir() {
        return Err(WorkspaceError::Incompatible(format!(
            "template path {} is not a directory",
            template_root.display()
        )));
    }
    let Some(manifest) = project_template_declarations(&template_root)? else {
        return Ok(builtin_template_bundle());
    };
    if !manifest.applies_to.contains(&kind) {
        return Ok(builtin_template_bundle());
    }
    let name = manifest.name.unwrap_or_else(|| "project".to_owned());
    let version = manifest.version.unwrap_or_else(|| "1".to_owned());
    let files = load_template_files(&template_root, manifest.files)?;
    let digest = template_files_digest(&files);
    Ok(TemplateBundle {
        pin: TemplatePin {
            name: format!("project:.ac/template/{name}"),
            version,
            sha256: digest,
        },
        files,
    })
}

fn project_template_declarations(
    template_root: &Path,
) -> Result<Option<TemplateManifest>, WorkspaceError> {
    let manifest_path = template_root.join("template.toml");
    reject_symlink(&manifest_path)?;
    if manifest_path.exists() {
        let text = std::fs::read_to_string(&manifest_path).map_err(|err| {
            WorkspaceError::Incompatible(format!(
                "cannot read template manifest {}: {err}",
                manifest_path.display()
            ))
        })?;
        let manifest = toml::from_str::<TemplateManifest>(&text).map_err(|err| {
            WorkspaceError::Incompatible(format!(
                "invalid template manifest {}: {err}",
                manifest_path.display()
            ))
        })?;
        if manifest.format_version != 1 {
            return Err(WorkspaceError::Incompatible(format!(
                "template format {} is not supported (expected 1)",
                manifest.format_version
            )));
        }
        if manifest.files.is_empty() {
            return Err(WorkspaceError::Incompatible(
                "project template must declare at least one file".to_owned(),
            ));
        }
        if manifest.applies_to.is_empty() {
            return Err(WorkspaceError::Incompatible(
                "project template must declare at least one work-unit kind in `applies_to`"
                    .to_owned(),
            ));
        }
        return Ok(Some(manifest));
    }
    if template_root.join("src/main.rs").is_file() {
        return Ok(Some(TemplateManifest {
            format_version: 1,
            name: Some("project".to_owned()),
            version: Some("1".to_owned()),
            applies_to: vec![UnitKind::Algorithm, UnitKind::Heuristic],
            files: vec![TemplateManifestFile {
                source: "src/main.rs".to_owned(),
                target: "src/main.rs".to_owned(),
            }],
        }));
    }
    Ok(None)
}

fn load_template_files(
    template_root: &Path,
    declarations: Vec<TemplateManifestFile>,
) -> Result<Vec<TemplateFile>, WorkspaceError> {
    let canonical_template_root = ac_services::paths::canonicalize(template_root);
    let mut targets = BTreeSet::new();
    let mut files = Vec::with_capacity(declarations.len());
    for declaration in declarations {
        let source = safe_template_path(&declaration.source, "template source")?;
        let target = safe_template_path(&declaration.target, "template target")?;
        if target.starts_with(".ac") || target.starts_with(".git") {
            return Err(WorkspaceError::Incompatible(format!(
                "template target `{}` is reserved",
                target.display()
            )));
        }
        if !targets.insert(target.clone()) {
            return Err(WorkspaceError::Incompatible(format!(
                "template target `{}` is declared more than once",
                target.display()
            )));
        }
        let source_path = template_root.join(&source);
        reject_symlink_components(template_root, &source)?;
        let canonical_source = ac_services::paths::canonicalize(&source_path);
        if !canonical_source.starts_with(&canonical_template_root) || !source_path.is_file() {
            return Err(WorkspaceError::Incompatible(format!(
                "template source `{}` is missing or escapes .ac/template",
                source.display()
            )));
        }
        files.push(TemplateFile {
            target,
            contents: std::fs::read(&source_path).map_err(WorkspaceError::Io)?,
        });
    }
    if !targets.contains(Path::new("src/main.rs")) {
        return Err(WorkspaceError::Incompatible(
            "project template must declare `src/main.rs` for the Rust workspace generator"
                .to_owned(),
        ));
    }
    files.sort_by(|a, b| a.target.cmp(&b.target));
    Ok(files)
}

/// Uses the marked project root for project-owned configuration. Tests and
/// standalone workspace callers without a project marker retain the
/// historical workspace-root behavior.
fn project_config_root(root: &Path) -> Result<PathBuf, WorkspaceError> {
    match ac_services::paths::ProjectPaths::discover(root) {
        Ok(project) => Ok(project.root),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(root.to_path_buf()),
        Err(err) => Err(WorkspaceError::Incompatible(format!(
            "cannot resolve project configuration root from {}: {err}",
            root.display()
        ))),
    }
}

fn builtin_template_bundle() -> TemplateBundle {
    TemplateBundle {
        pin: template_pin(),
        files: vec![TemplateFile {
            target: PathBuf::from("src/main.rs"),
            contents: RUST_MAIN_TEMPLATE.as_bytes().to_vec(),
        }],
    }
}

fn template_files_digest(files: &[TemplateFile]) -> String {
    let mut hasher = Sha256::new();
    for file in files {
        hasher.update(file.target.to_string_lossy().as_bytes());
        hasher.update([0]);
        hasher.update(&file.contents);
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}

fn safe_template_path(path: &str, role: &str) -> Result<PathBuf, WorkspaceError> {
    let path = Path::new(path);
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err(WorkspaceError::Incompatible(format!(
            "{role} `{}` must be a safe relative path",
            path.display()
        )));
    }
    Ok(path.to_path_buf())
}

fn reject_symlink(path: &Path) -> Result<(), WorkspaceError> {
    if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(WorkspaceError::Incompatible(format!(
            "refusing template symlink {}",
            path.display()
        )));
    }
    Ok(())
}

fn reject_symlink_components(root: &Path, relative: &Path) -> Result<(), WorkspaceError> {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(part) = component else {
            continue;
        };
        current.push(part);
        reject_symlink(&current)?;
    }
    Ok(())
}

fn has_source_file(unit_root: &Path) -> bool {
    const SOURCE_EXTENSIONS: &[&str] = &[
        "c", "cc", "cpp", "cs", "go", "java", "js", "kt", "py", "rb", "rs", "swift", "ts",
    ];
    let has_source_extension = |path: &Path| {
        path.extension()
            .and_then(|value| value.to_str())
            .is_some_and(|extension| SOURCE_EXTENSIONS.contains(&extension))
    };
    let mut pending = Vec::new();
    let source_root = unit_root.join("src");
    if std::fs::symlink_metadata(&source_root).is_ok_and(|metadata| metadata.file_type().is_dir()) {
        pending.push(source_root);
    }
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let file_type = metadata.file_type();
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                pending.push(path);
            } else if file_type.is_file() && has_source_extension(&path) {
                return true;
            }
        }
    }
    std::fs::read_dir(unit_root).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let path = entry.path();
            path.file_stem().is_some_and(|stem| stem == "main")
                && std::fs::symlink_metadata(&path)
                    .is_ok_and(|metadata| metadata.file_type().is_file())
                && has_source_extension(&path)
        })
    })
}

fn apply_template_files(
    template: &TemplateBundle,
    unit_root: &Path,
    result: &mut GeneratedWorkspace,
) -> Result<(), WorkspaceError> {
    let mut files = template.files.iter().collect::<Vec<_>>();
    files.sort_by_key(|file| file.target == Path::new("src/main.rs"));
    for file in files {
        reject_symlink_components(unit_root, &file.target)?;
        write_if_absent_bytes(&unit_root.join(&file.target), &file.contents, result)?;
    }
    Ok(())
}

fn meta_path(root: &Path) -> PathBuf {
    root.join(".ac").join("workspace.json")
}

fn is_safe_workspace_dir(dir: &str) -> bool {
    let path = Path::new(dir);
    !path.as_os_str().is_empty()
        && !path.is_absolute()
        && path
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
}

fn unit_kind_for_contest(contest: &str) -> UnitKind {
    if contest.starts_with("ahc") {
        UnitKind::Heuristic
    } else {
        UnitKind::Algorithm
    }
}

/// Reads `.ac/workspace.json`; `None` when absent or unreadable.
#[must_use]
pub fn read_meta(root: &Path) -> Option<WorkspaceMeta> {
    let text = std::fs::read_to_string(meta_path(root)).ok()?;
    serde_json::from_str(&text).ok()
}

fn migrate_workspace_units_with_template_pins(
    root: &Path,
    pinned_dirs: Option<&BTreeSet<String>>,
    previous_meta: Option<&WorkspaceMeta>,
    previous_template_dirs: Option<&BTreeSet<String>>,
) -> Result<Vec<WorkUnitBinding>, WorkspaceError> {
    let Some(meta) = read_meta(root) else {
        return Ok(Vec::new());
    };
    if meta.format_version != WORKSPACE_FORMAT_VERSION {
        return Err(WorkspaceError::Incompatible(format!(
            "workspace format {} is not supported (expected {WORKSPACE_FORMAT_VERSION})",
            meta.format_version
        )));
    }
    let unit_kind = unit_kind_for_contest(&meta.contest);
    let identity_root = match ac_services::paths::ProjectPaths::discover(root) {
        Ok(project) => project.root,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            ac_services::paths::canonicalize(root)
        }
        Err(err) => return Err(WorkspaceError::Io(err)),
    };
    let mut bindings = Vec::new();
    for (task, dir) in &meta.tasks {
        let relative_dir = Path::new(dir);
        if !is_safe_workspace_dir(dir) {
            return Err(WorkspaceError::Incompatible(format!(
                "workspace task directory `{dir}` is not a safe relative path"
            )));
        }
        let unit_root = ac_services::paths::canonicalize(&root.join(relative_dir));
        let rel_dir = ac_services::work_unit::relative_unit_path(&identity_root, &unit_root)
            .map_err(|err| {
                WorkspaceError::Incompatible(format!(
                    "workspace task directory `{dir}` escapes the project root: {err}"
                ))
            })?;
        if let Some(existing) = read_binding_for_migration(&unit_root)? {
            bindings.push(existing);
            continue;
        }
        let source = unit_root
            .join("src/main.rs")
            .is_file()
            .then(|| SourceBinding {
                path: PathBuf::from(&rel_dir).join("src/main.rs"),
                language: Some("rust".to_owned()),
            });
        let current_template_was_applied = pinned_dirs.is_none_or(|dirs| dirs.contains(dir));
        let legacy_template_pin = previous_meta
            .filter(|old| {
                old.tasks.values().any(|old_dir| old_dir == dir)
                    && previous_template_dirs.is_none_or(|dirs| dirs.contains(dir))
            })
            .map(|old| TemplatePinRecord {
                source: old.template.name.clone(),
                version: old.template.version.clone(),
                sha256: old.template.sha256.clone(),
                applied_at_ms: Some(old.updated_at),
            });
        let template_pin = if current_template_was_applied {
            Some(TemplatePinRecord {
                source: meta.template.name.clone(),
                version: meta.template.version.clone(),
                sha256: meta.template.sha256.clone(),
                applied_at_ms: Some(meta.updated_at),
            })
        } else {
            legacy_template_pin
        };
        let binding = if let Ok(problem_ref) = ProblemRef::new(meta.contest.clone(), task.clone()) {
            WorkUnitBinding::new_official(
                &rel_dir,
                unit_kind,
                OfficialAttachment::atcoder(problem_ref),
                source,
                template_pin,
            )
        } else {
            let mut local = WorkUnitBinding::new_local(&rel_dir, unit_kind, source);
            local.template_pin = template_pin;
            local
        };
        bindings.push(create_or_read_binding(&unit_root, &binding)?);
    }
    Ok(bindings)
}

/// Initializes (or returns the existing) work-unit binding for a single
/// problem directory — the local-unit creation path for directories with
/// no official fetch behind them (issue #498). When the directory sits
/// inside a mapped contest workspace, the binding attaches that official
/// problem instead of inventing a local one. Never overwrites an
/// existing binding or the directory's files.
///
/// # Errors
///
/// [`WorkspaceError::Io`] when the directory or binding cannot be created.
pub fn init_local_unit(
    project_root: &Path,
    unit_root: &Path,
    display_name: Option<String>,
) -> Result<WorkUnitBinding, WorkspaceError> {
    let project_root = ac_services::paths::canonicalize(project_root);
    let requested_root = ac_services::paths::canonicalize(unit_root);
    let _validated_relative =
        ac_services::work_unit::relative_unit_path(&project_root, &requested_root)
            .map_err(|err| WorkspaceError::Conflict(err.to_string()))?;
    std::fs::create_dir_all(&requested_root)?;
    let unit_root = ac_services::paths::canonicalize(&requested_root);
    let rel_dir = ac_services::work_unit::relative_unit_path(&project_root, &unit_root)
        .map_err(|err| WorkspaceError::Conflict(err.to_string()))?;
    if let Some(existing) = read_binding_for_migration(&unit_root)? {
        return Ok(existing);
    }
    let source = unit_root
        .join("src/main.rs")
        .is_file()
        .then(|| SourceBinding {
            path: PathBuf::from(&rel_dir).join("src/main.rs"),
            language: Some("rust".to_owned()),
        });
    // Inside a mapped contest workspace, attach the official problem the
    // workspace.json mapping already records for this directory.
    if let Some((contest, task)) = official_task_for_dir(&project_root, &unit_root) {
        if let Ok(problem_ref) = ProblemRef::new(contest, task) {
            let kind = unit_kind_for_contest(problem_ref.contest());
            let template_pin =
                read_meta(unit_root.parent().unwrap_or(&unit_root)).map(|meta| TemplatePinRecord {
                    source: meta.template.name,
                    version: meta.template.version,
                    sha256: meta.template.sha256,
                    applied_at_ms: Some(meta.updated_at),
                });
            let mut binding = WorkUnitBinding::new_official(
                &rel_dir,
                kind,
                OfficialAttachment::atcoder(problem_ref),
                source,
                template_pin,
            );
            binding.display_name = display_name;
            return create_or_read_binding(&unit_root, &binding);
        }
    }
    let mut binding = WorkUnitBinding::new_local(&rel_dir, UnitKind::Algorithm, source);
    binding.display_name = display_name;
    create_or_read_binding(&unit_root, &binding)
}

/// `(contest, task)` for `dir` when an ancestor `.ac/workspace.json`
/// maps this exact directory to an official task.
fn official_task_for_dir(project_root: &Path, dir: &Path) -> Option<(String, String)> {
    for ancestor in dir.ancestors().skip(1) {
        if !ancestor.starts_with(project_root) {
            break;
        }
        let Some(meta) = read_meta(ancestor) else {
            continue;
        };
        for (task, mapped_dir) in &meta.tasks {
            let mapped_root = ac_services::paths::canonicalize(&ancestor.join(mapped_dir));
            if mapped_root == dir {
                return Some((meta.contest.clone(), task.clone()));
            }
        }
    }
    None
}

/// Reads a binding without treating malformed or unsupported records as
/// absent. This is used by migration and initialization, where absence is
/// the only state that permits file creation.
fn read_binding_for_migration(unit_root: &Path) -> Result<Option<WorkUnitBinding>, WorkspaceError> {
    ac_services::work_unit::read_binding_checked(unit_root).map_err(|err| {
        WorkspaceError::Incompatible(format!(
            "cannot replace existing work-unit binding {}: {err}",
            ac_services::work_unit::unit_binding_path(unit_root).display()
        ))
    })
}

fn create_or_read_binding(
    unit_root: &Path,
    binding: &WorkUnitBinding,
) -> Result<WorkUnitBinding, WorkspaceError> {
    match ac_services::work_unit::create_binding(unit_root, binding) {
        Ok(_) => Ok(binding.clone()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            read_binding_for_migration(unit_root)?.ok_or_else(|| {
                WorkspaceError::Conflict(format!(
                    "work-unit binding appeared at {} but could not be read",
                    ac_services::work_unit::unit_binding_path(unit_root).display()
                ))
            })
        }
        Err(err) => Err(WorkspaceError::Io(err)),
    }
}

/// Derives the official task screen name for a source file inside this
/// workspace (issue #27).
///
/// Walks `source`'s ancestors up to `root`, takes the first directory
/// that is a known problem dir in `.ac/workspace.json`, and reverse-maps
/// it through `tasks` (dir name → task screen name). Returns `None` when
/// the workspace has no metadata, the file is outside the workspace, or
/// no ancestor is a problem dir — callers must then require an explicit
/// problem id rather than guess.
#[must_use]
pub fn task_for_source(root: &Path, source: &Path) -> Option<String> {
    let meta = read_meta(root)?;
    let source = ac_session::paths::canonicalize(source);
    let root = ac_session::paths::canonicalize(root);
    for ancestor in source.ancestors() {
        if ancestor == root {
            break;
        }
        let Some(name) = ancestor.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !meta.problems.iter().any(|p| p == name) {
            continue;
        }
        return meta
            .tasks
            .iter()
            .find(|(_, dir)| dir.as_str() == name)
            .map(|(task, _)| task.clone());
    }
    None
}

/// `true` when `root` already holds an adoptable workspace: an ac
/// `.ac/workspace.json`, a cargo-compete `compete.toml`, or cargo
/// package directories. Anything else is treated as a fresh scaffold
/// target.
#[must_use]
pub fn adoptable(root: &Path) -> bool {
    read_meta(root).is_some() || looks_like_compete_workspace(root)
}

/// `true` when `root` looks like a cargo-compete workspace (its
/// `compete.toml` marker or per-task layout exists) and can be adopted.
#[must_use]
pub fn looks_like_compete_workspace(root: &Path) -> bool {
    root.join("compete.toml").is_file()
        || (root.join("Cargo.toml").is_file()
            && root.read_dir().is_ok_and(|mut d| {
                d.any(|e| {
                    e.is_ok_and(|e| {
                        e.path().join("Cargo.toml").is_file() && e.path().join("src").is_dir()
                    })
                })
            }))
}

/// Derives the problem directory name for a task screen name.
/// `abc351_a` → `a`; names without a `_` suffix keep a sanitized form.
#[must_use]
pub fn dir_name_for(task: &str) -> String {
    let candidate = task.rsplit('_').next().unwrap_or(task);
    let cleaned: String = candidate
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-').to_owned();
    if cleaned.is_empty() {
        "problem".to_owned()
    } else {
        cleaned
    }
}

/// Generates the workspace tree under `root` for `tasks`.
///
/// Never overwrites existing files — user edits and adopted sources are
/// preserved; conflicts are reported in [`GeneratedWorkspace::warnings`].
/// `store` receives `file_refs` registrations pinning every file this
/// call wrote (template drift detection).
///
/// # Errors
///
/// Returns [`WorkspaceError::Io`] on filesystem failure,
/// [`WorkspaceError::Conflict`] when two tasks map to the same directory
/// name, or [`WorkspaceError::Incompatible`] when `.ac/workspace.json`
/// exists for a different contest.
#[allow(clippy::too_many_lines)] // Workspace generation keeps file/adoption decisions centrally auditable.
pub fn generate(
    root: &Path,
    contest: &str,
    tasks: &[TaskSummary],
    store: &Store,
) -> Result<GeneratedWorkspace, WorkspaceError> {
    std::fs::create_dir_all(root)?;
    let previous_meta = read_meta(root);
    if let Some(meta) = previous_meta.as_ref() {
        if meta.format_version != WORKSPACE_FORMAT_VERSION {
            return Err(WorkspaceError::Incompatible(format!(
                "workspace format {} is not supported (expected {WORKSPACE_FORMAT_VERSION})",
                meta.format_version
            )));
        }
        if meta.contest != contest {
            return Err(WorkspaceError::Incompatible(format!(
                "workspace is bound to contest `{}`, not `{contest}`",
                meta.contest
            )));
        }
    }

    let mut result = GeneratedWorkspace {
        root: root.to_path_buf(),
        ..GeneratedWorkspace::default()
    };
    let unit_kind = unit_kind_for_contest(contest);
    let template = template_bundle(root, unit_kind)?;

    // User-declared dependency entries apply to problem manifests
    // written by this call; existing Cargo.toml files are kept as-is.
    let dependencies = match declared_dependencies(root, &mut result) {
        Ok(deps) => deps,
        Err(msg) => {
            result.warnings.push(msg);
            None
        }
    };

    // Problem dirs with collision-free names.
    let mut used: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut template_pinned_dirs = BTreeSet::new();
    let previous_template_dirs = previous_meta
        .as_ref()
        .map(|meta| {
            meta.tasks
                .values()
                .filter(|dir| is_safe_workspace_dir(dir) && root.join(dir).is_dir())
                .cloned()
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    let mut task_map = BTreeMap::new();
    for task in tasks {
        let mut name = dir_name_for(&task.screen_name);
        let mut n = 2;
        while !used.insert(name.clone()) {
            name = format!("{}-{n}", dir_name_for(&task.screen_name));
            n += 1;
        }
        let dir = root.join(&name);
        reject_symlink(&dir)?;
        let pre_existing = dir.exists();
        std::fs::create_dir_all(dir.join("src"))?;
        std::fs::create_dir_all(dir.join("testcases"))?;
        let existing_template_pin =
            read_binding_for_migration(&dir)?.is_some_and(|binding| binding.template_pin.is_some());
        if has_source_file(&dir)
            || existing_template_pin
            || (pre_existing && previous_template_dirs.contains(&name))
        {
            for file in &template.files {
                reject_symlink_components(&dir, &file.target)?;
                let existing = dir.join(&file.target);
                if existing.exists() {
                    result.files_kept.push(existing);
                }
            }
        } else {
            apply_template_files(&template, &dir, &mut result)?;
            template_pinned_dirs.insert(name.clone());
        }
        let package_dependencies = if pre_existing {
            None
        } else {
            dependencies.as_deref()
        };
        write_if_absent(
            &dir.join("Cargo.toml"),
            &package_manifest(&name, package_dependencies),
            &mut result,
        )?;
        write_if_absent(&dir.join("testcases").join(".gitkeep"), "", &mut result)?;
        task_map.insert(task.screen_name.clone(), name.clone());
        result.problems.push(ProblemDir {
            task: task.screen_name.clone(),
            name,
            path: dir,
            pre_existing,
        });
    }
    if tasks.is_empty() {
        return Err(WorkspaceError::Conflict(
            "task list is empty; refusing to generate an empty workspace".to_owned(),
        ));
    }

    // Workspace root manifest.
    let members = result
        .problems
        .iter()
        .map(|p| format!("\"{}\"", p.name))
        .collect::<Vec<_>>()
        .join(", ");
    let root_manifest = format!(
        "# Generated by ac — cargo workspace over per-problem packages.\n\
         [workspace]\nmembers = [{members}]\nresolver = \"2\"\n"
    );
    let root_manifest_path = root.join("Cargo.toml");
    let generated_manifest = std::fs::read_to_string(&root_manifest_path)
        .is_ok_and(|text| text.starts_with("# Generated by ac"));
    if generated_manifest || !root_manifest_path.exists() {
        std::fs::write(&root_manifest_path, &root_manifest)?;
        result.files_written.push(root_manifest_path);
    } else {
        result.files_kept.push(root_manifest_path.clone());
        result.warnings.push(format!(
            "kept user-managed {}; add new problem members manually if needed",
            root_manifest_path.display()
        ));
    }
    write_if_absent(&root.join(".gitignore"), "/target\n", &mut result)?;

    // ac metadata (always refreshed — it is our SoT, not user code).
    let meta = WorkspaceMeta {
        format_version: WORKSPACE_FORMAT_VERSION,
        contest: contest.to_owned(),
        problems: result.problems.iter().map(|p| p.name.clone()).collect(),
        tasks: task_map,
        template: template.pin.clone(),
        updated_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX)),
    };
    let meta_dir = root.join(".ac");
    std::fs::create_dir_all(&meta_dir)?;
    let meta_file = meta_dir.join("workspace.json");
    let meta_json = serde_json::to_string_pretty(&meta)
        .map_err(|err| WorkspaceError::Conflict(format!("cannot encode metadata: {err}")))?;
    std::fs::write(&meta_file, format!("{meta_json}\n"))?;
    result.files_written.push(meta_file);

    // Per-problem work-unit bindings (#498): derived from the mapping
    // just written; existing bindings are kept, never overwritten.
    migrate_workspace_units_with_template_pins(
        root,
        Some(&template_pinned_dirs),
        previous_meta.as_ref(),
        Some(&previous_template_dirs),
    )?;
    for problem in &result.problems {
        result
            .files_written
            .push(ac_services::work_unit::unit_binding_path(&problem.path));
    }

    // Pin written files in file_refs for drift detection.
    for path in &result.files_written {
        if path.extension().is_some_and(|e| e == "rs") || path.ends_with("Cargo.toml") {
            let _ = store.file_refs().register(path, "template");
        }
    }

    result.git_initialized = init_git(root);
    Ok(result)
}

/// Finds existing Cargo problem packages and derives their initial task map.
fn discover_adopted_problems(
    root: &Path,
) -> Result<(Vec<ProblemDir>, BTreeMap<String, String>), WorkspaceError> {
    let mut problems = Vec::new();
    let mut task_map = BTreeMap::new();
    if let Ok(entries) = root.read_dir() {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() || path.file_name().is_some_and(|n| n == ".ac") {
                continue;
            }
            if path.join("Cargo.toml").is_file() {
                reject_symlink(&path)?;
                let name = entry.file_name().to_string_lossy().into_owned();
                task_map.insert(name.clone(), name.clone());
                problems.push(ProblemDir {
                    task: name.clone(),
                    name,
                    path,
                    pre_existing: true,
                });
            }
        }
    }
    problems.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((problems, task_map))
}

fn apply_template_to_adopted_problems(
    problems: &[ProblemDir],
    previous_meta: Option<&WorkspaceMeta>,
    template: &TemplateBundle,
    result: &mut GeneratedWorkspace,
) -> Result<(BTreeSet<String>, BTreeSet<String>), WorkspaceError> {
    let discovered = problems
        .iter()
        .map(|problem| problem.name.as_str())
        .collect::<BTreeSet<_>>();
    let previous_template_dirs = previous_meta
        .map(|meta| {
            meta.tasks
                .values()
                .filter(|dir| is_safe_workspace_dir(dir) && discovered.contains(dir.as_str()))
                .cloned()
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    let mut previously_pinned_dirs = previous_template_dirs.clone();
    for problem in problems {
        if read_binding_for_migration(&problem.path)?
            .is_some_and(|binding| binding.template_pin.is_some())
        {
            previously_pinned_dirs.insert(problem.name.clone());
        }
    }
    let mut template_pinned_dirs = BTreeSet::new();
    for problem in problems {
        if previously_pinned_dirs.contains(&problem.name) {
            for file in &template.files {
                reject_symlink_components(&problem.path, &file.target)?;
                let existing = problem.path.join(&file.target);
                if existing.exists() {
                    result.files_kept.push(existing);
                }
            }
            continue;
        }
        apply_template_files(template, &problem.path, result)?;
        template_pinned_dirs.insert(problem.name.clone());
    }
    Ok((template_pinned_dirs, previous_template_dirs))
}

/// Adopts an existing directory — typically a cargo-compete workspace —
/// as the session workspace while preserving existing files. Missing
/// project template files are filled once for unpinned units. Problem
/// dirs are discovered from the directory layout; `tasks` supplies the
/// official screen names used to (re)build the task→dir bindings.
///
/// # Errors
///
/// Same as [`generate`]; returns [`WorkspaceError::Incompatible`] when
/// a foreign `.ac/workspace.json` binds the directory to another
/// contest.
pub fn adopt(
    root: &Path,
    contest: &str,
    tasks: &[TaskSummary],
    store: &Store,
) -> Result<GeneratedWorkspace, WorkspaceError> {
    if !root.is_dir() {
        return Err(WorkspaceError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("workspace directory does not exist: {}", root.display()),
        )));
    }
    let previous_meta = read_meta(root);
    if let Some(existing) = previous_meta.as_ref() {
        if existing.format_version != WORKSPACE_FORMAT_VERSION {
            return Err(WorkspaceError::Incompatible(format!(
                "workspace format {} is not supported (expected {WORKSPACE_FORMAT_VERSION})",
                existing.format_version
            )));
        }
        if existing.contest != contest {
            return Err(WorkspaceError::Incompatible(format!(
                "workspace is bound to contest `{}`, not `{contest}`",
                existing.contest
            )));
        }
    }
    let mut result = GeneratedWorkspace {
        root: root.to_path_buf(),
        ..GeneratedWorkspace::default()
    };
    let template = template_bundle(root, unit_kind_for_contest(contest))?;
    let (problems, mut task_map) = discover_adopted_problems(root)?;
    let discovered: BTreeSet<&str> = problems.iter().map(|p| p.name.as_str()).collect();
    // Re-adopting an ac-managed workspace keeps the official
    // task→dir bindings `generate` recorded; collapsing them to
    // dir→dir identity entries breaks every screen-name selector —
    // samples, spec build, system cases, and TUI-initiated test runs
    // all resolve through `meta.tasks` (#505).
    if let Some(meta) = previous_meta.as_ref() {
        for (screen, dir) in &meta.tasks {
            if discovered.contains(dir.as_str()) {
                task_map.insert(screen.clone(), dir.clone());
            }
        }
    }
    // Bind official screen names whose generated directory exists.
    // This also heals workspaces whose bindings an earlier adopt
    // collapsed to dir→dir identities (#505).
    for task in tasks {
        if task_map.contains_key(&task.screen_name) {
            continue;
        }
        let dir = dir_name_for(&task.screen_name);
        let dir_bound = task_map
            .iter()
            .any(|(task, bound)| task.as_str() != bound.as_str() && bound == &dir);
        if discovered.contains(dir.as_str()) && !dir_bound {
            task_map.insert(task.screen_name.clone(), dir);
        }
    }
    // Identity entries for dirs an official binding now covers would
    // shadow the screen name in reverse lookups.
    let bound_dirs: BTreeSet<String> = task_map
        .iter()
        .filter(|(task, dir)| task.as_str() != dir.as_str())
        .map(|(_, dir)| dir.clone())
        .collect();
    task_map
        .retain(|task, dir| !(task.as_str() == dir.as_str() && bound_dirs.contains(dir.as_str())));
    let (template_pinned_dirs, previous_template_dirs) = apply_template_to_adopted_problems(
        &problems,
        previous_meta.as_ref(),
        &template,
        &mut result,
    )?;
    let meta = WorkspaceMeta {
        format_version: WORKSPACE_FORMAT_VERSION,
        contest: contest.to_owned(),
        problems: problems.iter().map(|p| p.name.clone()).collect(),
        tasks: task_map,
        template: template.pin.clone(),
        updated_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX)),
    };
    let meta_dir = root.join(".ac");
    std::fs::create_dir_all(&meta_dir)?;
    let meta_file = meta_dir.join("workspace.json");
    let meta_json = serde_json::to_string_pretty(&meta)
        .map_err(|err| WorkspaceError::Conflict(format!("cannot encode metadata: {err}")))?;
    std::fs::write(&meta_file, format!("{meta_json}\n"))?;
    result.files_written.push(meta_file);
    // Per-problem work-unit bindings (#498), local where the adopted
    // layout records no official task identity. Sources stay untouched.
    migrate_workspace_units_with_template_pins(
        root,
        Some(&template_pinned_dirs),
        previous_meta.as_ref(),
        Some(&previous_template_dirs),
    )?;
    for problem in &problems {
        result
            .files_written
            .push(ac_services::work_unit::unit_binding_path(&problem.path));
    }
    result.problems = problems;
    if let Err(message) = migrate_legacy_dependencies(root, &mut result) {
        result.warnings.push(message);
    }
    import_compete_dependencies(root, &mut result);
    for path in &result.files_written {
        if path.extension().is_some_and(|e| e == "rs") || path.ends_with("Cargo.toml") {
            let _ = store.file_refs().register(path, "template");
        }
    }
    result.git_initialized = init_git(root);
    Ok(result)
}

fn package_manifest(name: &str, dependencies: Option<&str>) -> String {
    let mut manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [[bin]]\nname = \"{name}\"\npath = \"src/main.rs\"\n"
    );
    if let Some(deps) = dependencies {
        manifest.push_str("\n[dependencies]\n");
        manifest.push_str(deps);
        manifest.push('\n');
    }
    manifest
}

/// File name of the user-editable dependency declaration under `.ac/template/`.
/// It holds the *body* of a Cargo `[dependencies]` table — the same
/// fragment cargo-compete stores as the `dependencies` string in
/// `compete.toml`'s `[template.new]` — without the table header.
const DEPENDENCIES_FILE_NAME: &str = "dependencies.toml";

fn dependencies_path(root: &Path) -> PathBuf {
    root.join(".ac/template").join(DEPENDENCIES_FILE_NAME)
}

fn legacy_dependencies_path(root: &Path) -> PathBuf {
    root.join(".ac").join(DEPENDENCIES_FILE_NAME)
}

/// Reads `.ac/template/dependencies.toml` and returns the normalized dependency
/// body. `Ok(None)` when the file is absent or empty; `Err` carries a
/// human-readable reason when the file exists but is not a valid
/// `[dependencies]` table body.
fn declared_dependencies(
    root: &Path,
    result: &mut GeneratedWorkspace,
) -> Result<Option<String>, String> {
    migrate_legacy_dependencies(root, result)?;
    let project_root = project_config_root(root).map_err(|err| err.to_string())?;
    let path = dependencies_path(&project_root);
    if !path.exists() {
        return Ok(None);
    }
    reject_symlink(&path).map_err(|err| err.to_string())?;
    let text = std::fs::read_to_string(&path)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    match normalize_dependencies_body(&text) {
        Some(body) => Ok(Some(body)),
        None if text.trim().is_empty() => Ok(None),
        None => Err(format!(
            "{} is not a valid [dependencies] table body; ignoring it",
            path.display()
        )),
    }
}

/// Copies the previous `.ac/dependencies.toml` contract to its canonical
/// location. The old file is retained, and an existing new file wins.
fn migrate_legacy_dependencies(root: &Path, result: &mut GeneratedWorkspace) -> Result<(), String> {
    let project_root = project_config_root(root).map_err(|err| err.to_string())?;
    reject_symlink(&project_root.join(".ac")).map_err(|err| err.to_string())?;
    let target = dependencies_path(&project_root);
    reject_symlink(&target).map_err(|err| err.to_string())?;
    if target.exists() {
        return Ok(());
    }
    let mut legacy_roots = vec![project_root.clone()];
    if ac_services::paths::canonicalize(root) != ac_services::paths::canonicalize(&project_root) {
        legacy_roots.push(root.to_path_buf());
    }
    for legacy_root in legacy_roots {
        let legacy = legacy_dependencies_path(&legacy_root);
        reject_symlink(&legacy_root.join(".ac")).map_err(|err| err.to_string())?;
        reject_symlink(&legacy).map_err(|err| err.to_string())?;
        if !legacy.exists() {
            continue;
        }
        let text = std::fs::read_to_string(&legacy)
            .map_err(|err| format!("cannot read {}: {err}", legacy.display()))?;
        write_if_absent_bytes(&target, text.as_bytes(), result).map_err(|err| {
            format!(
                "cannot migrate {} to {}: {err}",
                legacy.display(),
                target.display()
            )
        })?;
        return Ok(());
    }
    Ok(())
}

/// Normalizes a dependency-table body: drops one optional leading
/// `[dependencies]` header line and surrounding whitespace, then
/// validates that the body parses as the contents of a Cargo
/// `[dependencies]` table — the wrapped document must contain no
/// top-level keys other than `dependencies`. Returns `None` for empty
/// or invalid input.
fn normalize_dependencies_body(body: &str) -> Option<String> {
    let mut body = body.trim();
    if body == "[dependencies]" {
        body = "";
    } else if let Some(rest) = body.strip_prefix("[dependencies]") {
        if rest.starts_with(char::is_whitespace) {
            body = rest.trim_start();
        }
    }
    if body.is_empty() {
        return None;
    }
    let wrapped = format!("[dependencies]\n{body}");
    let table = toml::from_str::<toml::Table>(&wrapped).ok()?;
    let deps = table.get("dependencies")?;
    if table.len() != 1 || !deps.is_table() {
        return None;
    }
    Some(body.to_owned())
}

/// Imports cargo-compete's `[template.new] dependencies` fragment into
/// `.ac/template/dependencies.toml` during adopt. Runs only when the file does
/// not already exist — user declarations are never overwritten. Only
/// the `dependencies` string is read; the rest of `compete.toml` is
/// cargo-compete's own schema and is not interpreted or executed.
fn import_compete_dependencies(root: &Path, result: &mut GeneratedWorkspace) {
    let project_root = match project_config_root(root) {
        Ok(project_root) => project_root,
        Err(err) => {
            result.warnings.push(err.to_string());
            return;
        }
    };
    let target = dependencies_path(&project_root);
    if let Err(err) = reject_symlink(&project_root.join(".ac")) {
        result.warnings.push(err.to_string());
        return;
    }
    if let Err(err) = reject_symlink(&target) {
        result.warnings.push(err.to_string());
        return;
    }
    if target.exists() {
        return;
    }
    let Ok(text) = std::fs::read_to_string(root.join("compete.toml")) else {
        return;
    };
    let Ok(value) = toml::from_str::<toml::Value>(&text) else {
        result
            .warnings
            .push("cannot parse compete.toml; dependency import skipped".to_owned());
        return;
    };
    let Some(raw) = value
        .get("template")
        .and_then(|t| t.get("new"))
        .and_then(|n| n.get("dependencies"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
    else {
        return;
    };
    match normalize_dependencies_body(&raw) {
        Some(body) => {
            let before = result.files_written.len();
            match write_if_absent_bytes(&target, format!("{body}\n").as_bytes(), result) {
                Ok(()) if result.files_written.len() > before => {}
                Ok(()) => {}
                Err(err) => result
                    .warnings
                    .push(format!("cannot write {}: {err}", target.display())),
            }
        }
        None => result.warnings.push(
            "compete.toml [template.new] dependencies is not a valid [dependencies] table body; skipped"
                .to_owned(),
        ),
    }
}

fn write_if_absent(
    path: &Path,
    contents: &str,
    result: &mut GeneratedWorkspace,
) -> Result<(), WorkspaceError> {
    write_if_absent_bytes(path, contents.as_bytes(), result)
}

fn write_if_absent_bytes(
    path: &Path,
    contents: &[u8],
    result: &mut GeneratedWorkspace,
) -> Result<(), WorkspaceError> {
    let parent = path.parent().ok_or_else(|| {
        WorkspaceError::Conflict(format!("{} has no parent directory", path.display()))
    })?;
    std::fs::create_dir_all(parent)?;
    if std::fs::symlink_metadata(parent).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(WorkspaceError::Incompatible(format!(
            "refusing to write through symlink {}",
            parent.display()
        )));
    }
    if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(WorkspaceError::Incompatible(format!(
            "refusing to overwrite symlink {}",
            path.display()
        )));
    }
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => {
            use std::io::Write as _;
            file.write_all(contents)?;
            result.files_written.push(path.to_path_buf());
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            if std::fs::symlink_metadata(path)
                .is_ok_and(|metadata| metadata.file_type().is_symlink())
            {
                return Err(WorkspaceError::Incompatible(format!(
                    "refusing to keep symlink {}",
                    path.display()
                )));
            }
            result.files_kept.push(path.to_path_buf());
        }
        Err(err) => return Err(WorkspaceError::Io(err)),
    }
    Ok(())
}

/// `git init` when the directory is not already inside a work tree and
/// `git` is on PATH. Best-effort: a missing git binary is not an error —
/// the workspace is still valid files. Never commits and never touches
/// git config.
fn init_git(root: &Path) -> bool {
    let inside = std::process::Command::new("git")
        .args(["-C"])
        .arg(root)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .is_ok_and(|out| {
            out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "true"
        });
    if inside {
        return false;
    }
    std::process::Command::new("git")
        .args(["-C"])
        .arg(root)
        .args(["init", "-q"])
        .output()
        .is_ok_and(|out| out.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(name: &str) -> TaskSummary {
        TaskSummary {
            screen_name: name.to_owned(),
            name: name.to_owned(),
            time_limit: None,
            memory_limit: None,
        }
    }

    fn write_project_template(root: &Path, version: &str, main: &str, readme: &str) {
        let template = root.join(".ac/template");
        std::fs::create_dir_all(template.join("src")).expect("template src");
        std::fs::write(
            template.join("template.toml"),
            format!(
                "format_version = 1\nname = \"starter\"\nversion = \"{version}\"\n\
                 applies_to = [\"algorithm\"]\n\
                 [[files]]\nsource = \"src/main.rs\"\ntarget = \"src/main.rs\"\n\
                 [[files]]\nsource = \"README.md\"\ntarget = \"README.md\"\n"
            ),
        )
        .expect("manifest");
        std::fs::write(template.join("src/main.rs"), main).expect("main template");
        std::fs::write(template.join("README.md"), readme).expect("readme template");
    }

    #[test]
    fn project_template_is_selected_by_work_unit_kind() {
        let tmp = tempfile::tempdir().expect("tmp");
        write_project_template(tmp.path(), "1", "fn main() {}\n", "starter\n");
        let manifest = tmp.path().join(".ac/template/template.toml");
        let contents = std::fs::read_to_string(&manifest).expect("manifest");
        std::fs::write(
            manifest,
            contents.replace(
                "applies_to = [\"algorithm\"]",
                "applies_to = [\"heuristic\"]",
            ),
        )
        .expect("heuristic manifest");

        let algorithm = template_bundle(tmp.path(), UnitKind::Algorithm).expect("algorithm");
        assert_eq!(algorithm.pin.name, TEMPLATE_NAME);

        let heuristic = template_bundle(tmp.path(), UnitKind::Heuristic).expect("heuristic");
        assert_eq!(heuristic.pin.name, "project:.ac/template/starter");
        assert_eq!(heuristic.pin.version, "1");
    }

    #[test]
    fn generated_heuristic_work_unit_uses_heuristic_template_and_binding_kind() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("ahc001");
        write_project_template(&root, "1", "heuristic source\n", "heuristic readme\n");
        let manifest = root.join(".ac/template/template.toml");
        let contents = std::fs::read_to_string(&manifest).expect("manifest");
        std::fs::write(
            manifest,
            contents.replace(
                "applies_to = [\"algorithm\"]",
                "applies_to = [\"heuristic\"]",
            ),
        )
        .expect("heuristic manifest");
        let store = Store::open_in_memory().expect("store");

        generate(&root, "ahc001", &[task("ahc001_a")], &store).expect("generate");

        assert_eq!(
            std::fs::read_to_string(root.join("a/src/main.rs")).expect("source"),
            "heuristic source\n"
        );
        let binding = ac_services::work_unit::read_binding(&root.join("a")).expect("binding");
        assert_eq!(binding.kind, UnitKind::Heuristic);
    }

    #[test]
    fn project_template_requires_a_nonempty_applicability_declaration() {
        let tmp = tempfile::tempdir().expect("tmp");
        write_project_template(tmp.path(), "1", "fn main() {}\n", "starter\n");
        let manifest = tmp.path().join(".ac/template/template.toml");
        let contents = std::fs::read_to_string(&manifest).expect("manifest");
        std::fs::write(
            manifest,
            contents.replace("applies_to = [\"algorithm\"]", "applies_to = []"),
        )
        .expect("empty applicability manifest");

        let error = template_bundle(tmp.path(), UnitKind::Algorithm).expect_err("empty applies_to");
        assert!(error.to_string().contains("at least one work-unit kind"));
    }

    #[test]
    fn source_detection_is_recursive_and_ignores_symlinks() {
        let tmp = tempfile::tempdir().expect("tmp");
        let unit = tmp.path().join("unit");
        let nested = unit.join("src/bin");
        std::fs::create_dir_all(&nested).expect("nested source dir");
        let source = nested.join("solver.rs");
        std::fs::write(&source, "fn main() {}\n").expect("source");
        assert!(has_source_file(&unit));

        std::fs::remove_file(&source).expect("remove source");
        assert!(!has_source_file(&unit));

        #[cfg(unix)]
        {
            let outside = tmp.path().join("outside.rs");
            std::fs::write(&outside, "fn main() {}\n").expect("outside source");
            std::os::unix::fs::symlink(outside, source).expect("source symlink");
            assert!(!has_source_file(&unit));
        }
    }

    #[test]
    fn dir_names_derive_short_labels() {
        assert_eq!(dir_name_for("abc351_a"), "a");
        assert_eq!(dir_name_for("abc351_ex"), "ex");
        assert_eq!(dir_name_for("ahc001"), "ahc001");
        assert_eq!(dir_name_for("abc351_A-B"), "a-b");
    }

    #[test]
    fn generate_creates_cargo_compete_compatible_tree() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        let store = Store::open_in_memory().expect("store");
        let tasks = vec![task("abc351_a"), task("abc351_b")];
        let result = generate(&root, "abc351", &tasks, &store).expect("generate");

        assert_eq!(result.problems.len(), 2);
        assert!(root.join("Cargo.toml").is_file());
        assert!(root.join("a/src/main.rs").is_file());
        assert!(root.join("b/Cargo.toml").is_file());
        assert!(root.join("a/testcases").is_dir());
        let meta = read_meta(&root).expect("meta");
        assert_eq!(meta.contest, "abc351");
        assert_eq!(meta.template.name, TEMPLATE_NAME);
        assert_eq!(meta.tasks.get("abc351_a").map(String::as_str), Some("a"));
        // Generated files are cargo-manifest valid.
        let manifest = std::fs::read_to_string(root.join("a/Cargo.toml")).expect("read");
        assert!(manifest.contains("name = \"a\""));
    }

    #[test]
    fn generate_pins_project_template_once_per_unit() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        write_project_template(&root, "1", "fn main() {} // v1\n", "starter v1\n");
        let store = Store::open_in_memory().expect("store");
        generate(&root, "abc351", &[task("abc351_a")], &store).expect("first generate");
        let first_main = root.join("a/src/main.rs");
        let first_readme = root.join("a/README.md");
        assert_eq!(
            std::fs::read_to_string(&first_main).expect("read"),
            "fn main() {} // v1\n"
        );
        assert_eq!(
            std::fs::read_to_string(&first_readme).expect("read"),
            "starter v1\n"
        );
        let first_binding =
            ac_services::work_unit::read_binding(&root.join("a")).expect("first binding");
        let first_pin = first_binding.template_pin.expect("template pin");
        assert_eq!(first_pin.source, "project:.ac/template/starter");
        assert_eq!(first_pin.version, "1");

        write_project_template(&root, "2", "fn main() {} // v2\n", "starter v2\n");
        generate(
            &root,
            "abc351",
            &[task("abc351_a"), task("abc351_b")],
            &store,
        )
        .expect("second generate");
        assert_eq!(
            std::fs::read_to_string(first_main).expect("read"),
            "fn main() {} // v1\n"
        );
        assert_eq!(
            std::fs::read_to_string(first_readme).expect("read"),
            "starter v1\n"
        );
        let old_binding =
            ac_services::work_unit::read_binding(&root.join("a")).expect("existing binding");
        assert_eq!(
            old_binding.template_pin.expect("old pin").sha256,
            first_pin.sha256
        );

        let new_main = std::fs::read_to_string(root.join("b/src/main.rs")).expect("read new");
        assert_eq!(new_main, "fn main() {} // v2\n");
        let new_binding =
            ac_services::work_unit::read_binding(&root.join("b")).expect("new binding");
        let new_pin = new_binding.template_pin.expect("new pin");
        assert_eq!(new_pin.version, "2");
        assert_ne!(new_pin.sha256, first_pin.sha256);
    }

    #[test]
    fn adopt_preserves_existing_source_and_fills_missing_template_files() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("compete-ws");
        write_project_template(&root, "3", "template source\n", "starter readme\n");
        std::fs::create_dir_all(root.join("a/src")).expect("mkdir");
        std::fs::write(root.join("a/Cargo.toml"), "[package]\n").expect("manifest");
        std::fs::write(root.join("a/src/main.rs"), "fn main() {} // mine\n").expect("source");
        let store = Store::open_in_memory().expect("store");

        let result = adopt(&root, "abc351", &[], &store).expect("adopt");
        assert_eq!(
            std::fs::read_to_string(root.join("a/src/main.rs")).expect("read source"),
            "fn main() {} // mine\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("a/README.md")).expect("read readme"),
            "starter readme\n"
        );
        assert!(
            result
                .files_written
                .iter()
                .any(|path| path.ends_with("README.md"))
        );
        let binding = ac_services::work_unit::read_binding(&root.join("a")).expect("binding");
        assert_eq!(
            binding.template_pin.expect("applied pin").source,
            "project:.ac/template/starter"
        );
    }

    #[test]
    fn readopt_does_not_apply_a_changed_template_to_a_pinned_unit() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("compete-ws");
        write_project_template(&root, "1", "template v1\n", "readme v1\n");
        std::fs::create_dir_all(root.join("a")).expect("mkdir unit");
        std::fs::write(root.join("a/Cargo.toml"), "[package]\n").expect("manifest");
        let store = Store::open_in_memory().expect("store");
        adopt(&root, "abc351", &[], &store).expect("first adopt");
        let first_pin = ac_services::work_unit::read_binding(&root.join("a"))
            .expect("binding")
            .template_pin
            .expect("first pin");

        let template = root.join(".ac/template");
        std::fs::write(
            template.join("template.toml"),
            "format_version = 1\nname = \"starter\"\nversion = \"2\"\n\
             applies_to = [\"algorithm\"]\n\
             [[files]]\nsource = \"src/main.rs\"\ntarget = \"src/main.rs\"\n\
             [[files]]\nsource = \"README.md\"\ntarget = \"README.md\"\n\
             [[files]]\nsource = \"LICENSE\"\ntarget = \"LICENSE\"\n",
        )
        .expect("updated manifest");
        std::fs::write(template.join("src/main.rs"), "template v2\n").expect("main v2");
        std::fs::write(template.join("README.md"), "readme v2\n").expect("readme v2");
        std::fs::write(template.join("LICENSE"), "license v2\n").expect("new template file");

        adopt(&root, "abc351", &[], &store).expect("readopt");
        assert!(!root.join("a/LICENSE").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("a/src/main.rs")).expect("source"),
            "template v1\n"
        );
        let second_pin = ac_services::work_unit::read_binding(&root.join("a"))
            .expect("binding after readopt")
            .template_pin
            .expect("pin after readopt");
        assert_eq!(second_pin.version, first_pin.version);
        assert_eq!(second_pin.sha256, first_pin.sha256);
    }

    #[test]
    fn adopted_unit_is_pinned_when_initial_template_keeps_all_existing_files() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("compete-ws");
        let template = root.join(".ac/template");
        std::fs::create_dir_all(&template).expect("template dir");
        std::fs::write(
            template.join("template.toml"),
            r#"format_version = 1
name = "starter"
version = "1"
applies_to = ["algorithm"]

[[files]]
source = "src/main.rs"
target = "src/main.rs"

[[files]]
source = "README.md"
target = "README.md"

[[files]]
source = "LICENSE"
target = "LICENSE"
"#,
        )
        .expect("manifest");
        std::fs::create_dir_all(template.join("src")).expect("template src");
        std::fs::write(template.join("src/main.rs"), "starter source\n").expect("template source");
        std::fs::write(template.join("README.md"), "starter readme\n").expect("template readme");
        std::fs::write(template.join("LICENSE"), "starter license\n").expect("template license");
        std::fs::create_dir_all(root.join("a/src")).expect("unit dir");
        std::fs::write(root.join("a/Cargo.toml"), "[package]\n").expect("manifest");
        std::fs::write(root.join("a/src/main.rs"), "user source\n").expect("user source");
        std::fs::write(root.join("a/README.md"), "user readme\n").expect("user readme");
        std::fs::write(root.join("a/LICENSE"), "user license\n").expect("user license");
        let store = Store::open_in_memory().expect("store");

        let first = adopt(&root, "abc351", &[], &store).expect("first adopt");

        assert!(
            !first
                .files_written
                .iter()
                .any(|path| { path.ends_with("README.md") || path.ends_with("LICENSE") })
        );
        let first_pin = ac_services::work_unit::read_binding(&root.join("a"))
            .expect("binding")
            .template_pin
            .expect("template pin without file writes");
        assert_eq!(first_pin.version, "1");
        assert_eq!(
            std::fs::read_to_string(root.join("a/README.md")).expect("user file"),
            "user readme\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("a/src/main.rs")).expect("source"),
            "user source\n"
        );

        std::fs::write(
            template.join("template.toml"),
            r#"format_version = 1
name = "starter"
version = "2"
applies_to = ["algorithm"]

[[files]]
source = "src/main.rs"
target = "src/main.rs"

[[files]]
source = "README.md"
target = "README.md"

[[files]]
source = "LICENSE"
target = "LICENSE"

[[files]]
source = "NOTICE"
target = "NOTICE"
"#,
        )
        .expect("updated manifest");
        std::fs::write(template.join("src/main.rs"), "starter source v2\n").expect("source v2");
        std::fs::write(template.join("NOTICE"), "new template file\n").expect("notice");

        adopt(&root, "abc351", &[], &store).expect("readopt");

        assert!(!root.join("a/NOTICE").exists());
        let second_pin = ac_services::work_unit::read_binding(&root.join("a"))
            .expect("binding after readopt")
            .template_pin
            .expect("pinned template");
        assert_eq!(second_pin.version, first_pin.version);
        assert_eq!(second_pin.sha256, first_pin.sha256);
    }

    #[test]
    fn heuristic_adoption_uses_heuristic_template_and_binding_kind() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("ahc999");
        write_project_template(&root, "1", "heuristic source\n", "heuristic readme\n");
        let manifest = root.join(".ac/template/template.toml");
        let contents = std::fs::read_to_string(&manifest).expect("manifest");
        std::fs::write(
            manifest,
            contents.replace(
                "applies_to = [\"algorithm\"]",
                "applies_to = [\"heuristic\"]",
            ),
        )
        .expect("heuristic manifest");
        std::fs::create_dir_all(root.join("a")).expect("unit dir");
        std::fs::write(root.join("a/Cargo.toml"), "[package]\n").expect("package");
        let store = Store::open_in_memory().expect("store");

        adopt(&root, "ahc999", &[], &store).expect("adopt");

        assert_eq!(
            std::fs::read_to_string(root.join("a/src/main.rs")).expect("source"),
            "heuristic source\n"
        );
        let binding = ac_services::work_unit::read_binding(&root.join("a")).expect("binding");
        assert_eq!(binding.kind, UnitKind::Heuristic);
    }

    #[test]
    fn migration_keeps_previous_workspace_template_pin_for_existing_units() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        std::fs::create_dir_all(root.join("a/src")).expect("mkdir");
        std::fs::write(root.join("a/src/main.rs"), "fn main() {} // mine\n").expect("source");
        std::fs::create_dir_all(root.join(".ac")).expect("workspace metadata");
        std::fs::write(
            root.join(".ac/workspace.json"),
            r#"{"format_version":1,"contest":"abc351","problems":["a"],"tasks":{"abc351_a":"a"},"template":{"name":"legacy-template","version":"7","sha256":"old-sha"},"updated_at":42}"#,
        )
        .expect("old workspace metadata");
        let store = Store::open_in_memory().expect("store");

        generate(&root, "abc351", &[task("abc351_a")], &store).expect("generate");

        let binding = ac_services::work_unit::read_binding(&root.join("a")).expect("binding");
        let pin = binding.template_pin.expect("migrated old pin");
        assert_eq!(pin.source, "legacy-template");
        assert_eq!(pin.version, "7");
        assert_eq!(pin.sha256, "old-sha");
        assert_eq!(pin.applied_at_ms, Some(42));
    }

    #[test]
    fn generated_manifest_for_preexisting_unit_does_not_inject_dependencies() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        std::fs::create_dir_all(root.join(".ac/template")).expect("template dir");
        std::fs::write(
            root.join(".ac/template/dependencies.toml"),
            "proconio = \"=0.3.6\"\n",
        )
        .expect("dependencies");
        std::fs::create_dir_all(root.join("a/src")).expect("preexisting unit");
        std::fs::write(root.join("a/src/main.rs"), "fn main() {}\n").expect("source");
        let store = Store::open_in_memory().expect("store");

        generate(&root, "abc351", &[task("abc351_a")], &store).expect("generate");

        let manifest = std::fs::read_to_string(root.join("a/Cargo.toml")).expect("manifest");
        assert!(!manifest.contains("[dependencies]"));
        assert!(!manifest.contains("proconio"));
    }

    #[test]
    fn canonical_dependencies_override_legacy_file_and_keep_it() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        std::fs::create_dir_all(root.join(".ac")).expect("metadata dir");
        std::fs::create_dir_all(root.join(".ac/template")).expect("template dir");
        std::fs::write(root.join(".ac/dependencies.toml"), "legacy = \"=1.0.0\"\n")
            .expect("legacy deps");
        std::fs::write(
            root.join(".ac/template/dependencies.toml"),
            "current = \"=2.0.0\"\n",
        )
        .expect("current deps");
        let store = Store::open_in_memory().expect("store");
        generate(&root, "abc351", &[task("abc351_a")], &store).expect("generate");
        let manifest = std::fs::read_to_string(root.join("a/Cargo.toml")).expect("manifest");
        assert!(manifest.contains("current = \"=2.0.0\""));
        assert!(!manifest.contains("legacy ="));
        assert_eq!(
            std::fs::read_to_string(root.join(".ac/dependencies.toml")).expect("legacy file"),
            "legacy = \"=1.0.0\"\n"
        );
    }

    #[test]
    fn nested_workspace_uses_project_template_and_migrates_workspace_dependencies() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project_root = tmp.path().join("project");
        std::fs::create_dir_all(&project_root).expect("project directory");
        ac_services::paths::ProjectPaths::init(&project_root).expect("project init");
        write_project_template(
            &project_root,
            "4",
            "fn main() {} // project template\n",
            "project-owned\n",
        );
        let workspace_root = project_root.join(".ac/workspaces/abc351");
        std::fs::create_dir_all(workspace_root.join(".ac")).expect("workspace metadata");
        std::fs::write(
            workspace_root.join(".ac/dependencies.toml"),
            "proconio = \"=0.3.6\"\n",
        )
        .expect("legacy workspace dependencies");
        let store = Store::open_in_memory().expect("store");

        generate(&workspace_root, "abc351", &[task("abc351_a")], &store)
            .expect("generate nested workspace");

        assert_eq!(
            std::fs::read_to_string(workspace_root.join("a/src/main.rs")).expect("source"),
            "fn main() {} // project template\n"
        );
        assert_eq!(
            std::fs::read_to_string(workspace_root.join("a/README.md")).expect("readme"),
            "project-owned\n"
        );
        assert!(
            std::fs::read_to_string(workspace_root.join("a/Cargo.toml"))
                .expect("manifest")
                .contains("proconio")
        );
        assert_eq!(
            std::fs::read_to_string(project_root.join(".ac/template/dependencies.toml"))
                .expect("migrated dependency"),
            "proconio = \"=0.3.6\"\n"
        );
        assert!(workspace_root.join(".ac/dependencies.toml").is_file());
        let pin = ac_services::work_unit::read_binding(&workspace_root.join("a"))
            .expect("binding")
            .template_pin
            .expect("template pin");
        assert_eq!(pin.source, "project:.ac/template/starter");
    }

    #[cfg(unix)]
    #[test]
    fn dependency_migration_rejects_a_nested_ac_symlink_before_reading() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project_root = tmp.path().join("project");
        std::fs::create_dir_all(&project_root).expect("project directory");
        ac_services::paths::ProjectPaths::init(&project_root).expect("project init");
        let workspace_root = project_root.join(".ac/workspaces/abc351");
        std::fs::create_dir_all(&workspace_root).expect("workspace dir");
        let external = tmp.path().join("external");
        std::fs::create_dir_all(&external).expect("external dir");
        std::fs::write(external.join("dependencies.toml"), "outside = \"=1.0.0\"\n")
            .expect("external dependency file");
        std::os::unix::fs::symlink(&external, workspace_root.join(".ac"))
            .expect("nested .ac symlink");
        let mut result = GeneratedWorkspace {
            root: workspace_root.clone(),
            ..GeneratedWorkspace::default()
        };

        let error = migrate_legacy_dependencies(&workspace_root, &mut result)
            .expect_err("reject nested .ac symlink");

        assert!(error.contains("symlink"));
        assert!(!project_root.join(".ac/template/dependencies.toml").exists());
        assert_eq!(
            std::fs::read_to_string(external.join("dependencies.toml")).expect("external file"),
            "outside = \"=1.0.0\"\n"
        );
    }

    #[test]
    fn generate_never_overwrites_user_files() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        std::fs::create_dir_all(root.join("a/src")).expect("mkdir");
        std::fs::write(root.join("a/src/main.rs"), "fn main() {} // mine\n").expect("write");
        let store = Store::open_in_memory().expect("store");
        let result = generate(&root, "abc351", &[task("abc351_a")], &store).expect("generate");
        let kept = std::fs::read_to_string(root.join("a/src/main.rs")).expect("read");
        assert!(kept.contains("mine"));
        assert!(result.files_kept.iter().any(|p| p.ends_with("main.rs")));
    }

    #[test]
    fn generate_rejects_foreign_workspace() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("ws");
        std::fs::create_dir_all(root.join(".ac")).expect("mkdir");
        std::fs::write(
            root.join(".ac/workspace.json"),
            r#"{"format_version":1,"contest":"other","problems":[],"tasks":{},"template":{"name":"x","version":"1","sha256":"0"},"updated_at":0}"#,
        )
        .expect("write");
        let store = Store::open_in_memory().expect("store");
        let err = generate(&root, "abc351", &[task("abc351_a")], &store).expect_err("reject");
        assert!(matches!(err, WorkspaceError::Incompatible(_)));
    }

    #[test]
    fn adopt_discovers_existing_packages() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("compete-ws");
        std::fs::create_dir_all(&root).expect("mkdir");
        std::fs::write(root.join("Cargo.toml"), "[workspace]\n").expect("write");
        for name in ["a", "b"] {
            std::fs::create_dir_all(root.join(name).join("src")).expect("mkdir");
            std::fs::write(root.join(name).join("Cargo.toml"), "[package]\n").expect("write");
            std::fs::write(root.join(name).join("src/main.rs"), "fn main() {}\n").expect("write");
        }
        assert!(looks_like_compete_workspace(&root));
        let store = Store::open_in_memory().expect("store");
        let result = adopt(&root, "abc351", &[], &store).expect("adopt");
        assert_eq!(result.problems.len(), 2);
        // Sources untouched.
        assert_eq!(
            std::fs::read_to_string(root.join("a/src/main.rs")).expect("read"),
            "fn main() {}\n"
        );
        assert!(read_meta(&root).is_some());
    }

    #[test]
    fn adopt_preserves_official_task_bindings() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        let store = Store::open_in_memory().expect("store");
        generate(
            &root,
            "abc351",
            &[task("abc351_a"), task("abc351_b")],
            &store,
        )
        .expect("generate");
        // Simulate the clobbered state an earlier adopt wrote:
        // dir→dir identity bindings with no official screen names.
        let meta_file = root.join(".ac/workspace.json");
        let mut meta: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&meta_file).expect("read"))
                .expect("parse");
        meta["tasks"] = serde_json::json!({"a": "a", "b": "b"});
        std::fs::write(&meta_file, meta.to_string()).expect("write");
        // Re-joining the same workspace adopts it; official bindings
        // are re-derived from the task list and must win over the
        // identity entries (#505).
        adopt(
            &root,
            "abc351",
            &[task("abc351_a"), task("abc351_b")],
            &store,
        )
        .expect("adopt");
        let meta = read_meta(&root).expect("meta");
        assert_eq!(meta.tasks.get("abc351_a").map(String::as_str), Some("a"));
        assert_eq!(meta.tasks.get("abc351_b").map(String::as_str), Some("b"));
        // Covered dirs must not keep shadowing dir→dir identity
        // entries: reverse lookups would resolve `a` to screen `a`.
        assert!(!meta.tasks.contains_key("a"));
        assert!(!meta.tasks.contains_key("b"));
    }

    #[test]
    fn generate_injects_declared_dependencies() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        std::fs::create_dir_all(root.join(".ac")).expect("mkdir");
        std::fs::write(
            root.join(".ac/dependencies.toml"),
            "proconio = { version = \"=0.3.6\", features = [\"derive\"] }\n\
             itertools = \"=0.9.0\"\n",
        )
        .expect("write deps");
        let store = Store::open_in_memory().expect("store");
        let result = generate(&root, "abc351", &[task("abc351_a")], &store).expect("generate");
        assert_eq!(result.warnings, Vec::<String>::new());
        let manifest = std::fs::read_to_string(root.join("a/Cargo.toml")).expect("read");
        assert!(manifest.contains("[dependencies]"));
        assert!(manifest.contains("proconio"));
        assert!(manifest.contains("itertools"));
    }

    #[test]
    fn generate_without_declaration_emits_no_dependencies() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        let store = Store::open_in_memory().expect("store");
        generate(&root, "abc351", &[task("abc351_a")], &store).expect("generate");
        let manifest = std::fs::read_to_string(root.join("a/Cargo.toml")).expect("read");
        assert!(!manifest.contains("[dependencies]"));
    }

    #[test]
    fn generate_keeps_user_edited_manifest_with_deps_declared() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        std::fs::create_dir_all(root.join(".ac")).expect("mkdir");
        std::fs::write(
            root.join(".ac/dependencies.toml"),
            "itertools = \"=0.9.0\"\n",
        )
        .expect("write deps");
        // User already edited a/'s manifest with their own deps.
        std::fs::create_dir_all(root.join("a/src")).expect("mkdir");
        let custom = "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                      [dependencies]\nproconio = \"=0.3.6\"\n";
        std::fs::write(root.join("a/Cargo.toml"), custom).expect("write manifest");
        let store = Store::open_in_memory().expect("store");
        let result = generate(&root, "abc351", &[task("abc351_a")], &store).expect("generate");
        assert!(result.files_kept.iter().any(|p| p.ends_with("Cargo.toml")));
        assert_eq!(
            std::fs::read_to_string(root.join("a/Cargo.toml")).expect("read"),
            custom
        );
    }

    #[test]
    fn generate_warns_on_invalid_dependencies_file() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        std::fs::create_dir_all(root.join(".ac")).expect("mkdir");
        std::fs::write(
            root.join(".ac/dependencies.toml"),
            "this is not = valid = toml\n",
        )
        .expect("write deps");
        let store = Store::open_in_memory().expect("store");
        let result = generate(&root, "abc351", &[task("abc351_a")], &store).expect("generate");
        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.contains("dependencies.toml"))
        );
        let manifest = std::fs::read_to_string(root.join("a/Cargo.toml")).expect("read");
        assert!(!manifest.contains("[dependencies]"));
    }

    #[test]
    fn adopt_imports_compete_template_dependencies() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("compete-ws");
        std::fs::create_dir_all(&root).expect("mkdir");
        std::fs::write(
            root.join("compete.toml"),
            "[template.new]\n\
             edition = \"2021\"\n\
             dependencies = '''\n\
             proconio = { version = \"=0.3.6\", features = [\"derive\"] }\n\
             itertools = \"=0.9.0\"\n\
             '''\n",
        )
        .expect("write compete.toml");
        let store = Store::open_in_memory().expect("store");
        let result = adopt(&root, "abc351", &[], &store).expect("adopt");
        assert_eq!(result.warnings, Vec::<String>::new());
        let deps =
            std::fs::read_to_string(root.join(".ac/template/dependencies.toml")).expect("read");
        assert!(deps.contains("proconio"));
        assert!(deps.contains("itertools"));
        assert!(!deps.contains("[dependencies]"));
    }

    #[test]
    fn adopt_never_overwrites_existing_dependencies_file() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("compete-ws");
        std::fs::create_dir_all(root.join(".ac")).expect("mkdir");
        std::fs::write(root.join(".ac/dependencies.toml"), "my-dep = \"=1.0.0\"\n")
            .expect("write deps");
        std::fs::write(
            root.join("compete.toml"),
            "[template.new]\ndependencies = '''other = \"=2.0.0\"'''\n",
        )
        .expect("write compete.toml");
        let store = Store::open_in_memory().expect("store");
        adopt(&root, "abc351", &[], &store).expect("adopt");
        assert_eq!(
            std::fs::read_to_string(root.join(".ac/dependencies.toml")).expect("read"),
            "my-dep = \"=1.0.0\"\n"
        );
    }

    #[test]
    fn adopt_without_template_dependencies_writes_nothing() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("compete-ws");
        std::fs::create_dir_all(&root).expect("mkdir");
        std::fs::write(
            root.join("compete.toml"),
            "[template.new]\nedition = \"2021\"\n",
        )
        .expect("write compete.toml");
        let store = Store::open_in_memory().expect("store");
        let result = adopt(&root, "abc351", &[], &store).expect("adopt");
        assert_eq!(result.warnings, Vec::<String>::new());
        assert!(!root.join(".ac/template/dependencies.toml").exists());
    }

    #[test]
    fn generate_writes_unit_bindings_for_contest_route() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        let store = Store::open_in_memory().expect("store");
        generate(
            &root,
            "abc351",
            &[task("abc351_a"), task("abc351_b")],
            &store,
        )
        .expect("generate");
        for (dir, task_name) in [("a", "abc351_a"), ("b", "abc351_b")] {
            let binding = ac_services::work_unit::read_binding(&root.join(dir))
                .unwrap_or_else(|| panic!("unit binding for {dir}"));
            let problem = binding.problem_ref().expect("official");
            assert_eq!(problem.contest(), "abc351");
            assert_eq!(problem.task(), task_name);
            assert_eq!(binding.format_version, 1);
            assert!(binding.source.is_some());
            assert_eq!(
                binding.source.expect("source").path,
                PathBuf::from(dir).join("src/main.rs")
            );
            let pin = binding.template_pin.expect("template pin");
            assert_eq!(pin.source, TEMPLATE_NAME);
        }
    }

    #[test]
    fn generate_single_problem_route_uses_same_binding_shape() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("solo");
        let store = Store::open_in_memory().expect("store");
        generate(&root, "abc486", &[task("abc486_c")], &store).expect("generate");
        let binding = ac_services::work_unit::read_binding(&root.join("c")).expect("binding");
        assert_eq!(binding.problem_ref().expect("official").task(), "abc486_c");
    }

    #[test]
    fn migration_is_non_destructive_and_idempotent() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        std::fs::create_dir_all(root.join("a/src")).expect("mkdir");
        std::fs::create_dir_all(root.join("a/testcases")).expect("mkdir");
        std::fs::write(root.join("a/src/main.rs"), "fn main() {} // mine\n").expect("write");
        std::fs::write(root.join("a/Cargo.toml"), "[package]\nname = \"a\"\n").expect("write");
        std::fs::write(
            root.join("compete.toml"),
            "[template.new]\nedition = \"2021\"\n",
        )
        .expect("write");
        std::fs::write(root.join("a/testcases/1.in"), "1\n").expect("write");
        std::fs::create_dir_all(root.join(".ac")).expect("mkdir");
        std::fs::write(
            root.join(".ac/workspace.json"),
            r#"{"format_version":1,"contest":"abc351","problems":["a"],"tasks":{"abc351_a":"a"},"template":{"name":"rust-std","version":"1","sha256":"00"},"updated_at":7}"#,
        )
        .expect("write meta");
        let watched: Vec<PathBuf> = [
            "a/src/main.rs",
            "a/Cargo.toml",
            "compete.toml",
            "a/testcases/1.in",
            ".ac/workspace.json",
        ]
        .iter()
        .map(|rel| root.join(rel))
        .collect();
        let before: Vec<String> = watched
            .iter()
            .map(|p| std::fs::read_to_string(p).expect("read"))
            .collect();

        let first =
            migrate_workspace_units_with_template_pins(&root, None, None, None).expect("migrate");
        assert_eq!(first.len(), 1);
        let after: Vec<String> = watched
            .iter()
            .map(|p| std::fs::read_to_string(p).expect("read"))
            .collect();
        assert_eq!(before, after, "migration must not touch existing files");

        let unit_file = root.join("a/.ac/unit.json");
        let unit_before = std::fs::read_to_string(&unit_file).expect("unit.json");
        let second = migrate_workspace_units_with_template_pins(&root, None, None, None)
            .expect("migrate again");
        assert_eq!(second[0].unit_id, first[0].unit_id);
        assert_eq!(
            std::fs::read_to_string(&unit_file).expect("unit.json"),
            unit_before,
            "re-migration keeps the existing binding verbatim"
        );
    }

    #[test]
    fn init_local_unit_creates_official_free_binding_idempotently() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project_root = tmp.path().join("project");
        let unit_root = project_root.join("practice").join("x");
        std::fs::create_dir_all(unit_root.join("src")).expect("mkdir");
        std::fs::write(unit_root.join("src/main.rs"), "fn main() {}\n").expect("write");

        let binding = init_local_unit(&project_root, &unit_root, None).expect("init");
        assert!(binding.official.is_none());
        assert!(binding.problem_ref().is_none());
        assert!(binding.source.is_some());
        let file = unit_root.join(".ac/unit.json");
        let text = std::fs::read_to_string(&file).expect("unit.json");
        assert!(!text.contains("contest"));
        assert!(!text.contains("atcoder.jp"));
        assert_eq!(
            binding.source.expect("source").path,
            PathBuf::from("practice/x/src/main.rs")
        );

        let again = init_local_unit(&project_root, &unit_root, None).expect("init again");
        assert_eq!(again.unit_id, binding.unit_id);
        assert_eq!(std::fs::read_to_string(&file).expect("unit.json"), text);
        // Source untouched.
        assert_eq!(
            std::fs::read_to_string(unit_root.join("src/main.rs")).expect("read"),
            "fn main() {}\n"
        );
    }

    #[test]
    fn init_local_unit_inside_contest_workspace_attaches_official() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        std::fs::create_dir_all(root.join("b/src")).expect("mkdir");
        std::fs::write(root.join("b/src/main.rs"), "fn main() {}\n").expect("write");
        std::fs::create_dir_all(root.join(".ac")).expect("mkdir");
        std::fs::write(
            root.join(".ac/workspace.json"),
            r#"{"format_version":1,"contest":"abc351","problems":["b"],"tasks":{"abc351_b":"b"},"template":{"name":"rust-std","version":"1","sha256":"00"},"updated_at":0}"#,
        )
        .expect("write meta");
        let binding = init_local_unit(&root, &root.join("b"), None).expect("init");
        assert_eq!(binding.problem_ref().expect("official").task(), "abc351_b");
    }

    #[test]
    fn direct_init_and_workspace_migration_derive_the_same_id() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        std::fs::create_dir_all(root.join("a/src")).expect("mkdir");
        std::fs::write(root.join("a/src/main.rs"), "fn main() {}\n").expect("write");
        std::fs::create_dir_all(root.join(".ac")).expect("mkdir");
        std::fs::write(
            root.join(".ac/workspace.json"),
            r#"{"format_version":1,"contest":"abc351","problems":["a"],"tasks":{"abc351_a":"a"},"template":{"name":"rust-std","version":"1","sha256":"00"},"updated_at":0}"#,
        )
        .expect("write meta");
        let migrated =
            migrate_workspace_units_with_template_pins(&root, None, None, None).expect("migrate");
        std::fs::remove_file(root.join("a/.ac/unit.json")).expect("remove only new test fixture");
        let initialized = init_local_unit(&root, &root.join("a"), None).expect("init");
        assert_eq!(migrated[0].unit_id, initialized.unit_id);
    }

    #[test]
    fn nested_workspace_migration_and_legacy_resolution_share_project_identity() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project_root = tmp.path().join("project");
        std::fs::create_dir_all(&project_root).expect("mkdir project");
        ac_services::paths::ProjectPaths::init(&project_root).expect("init project");
        let workspace_root = project_root.join(".ac/workspaces/abc351");
        let unit_root = workspace_root.join("a");
        std::fs::create_dir_all(unit_root.join("src")).expect("mkdir");
        std::fs::write(unit_root.join("src/main.rs"), "fn main() {}\n").expect("write");
        std::fs::create_dir_all(workspace_root.join(".ac")).expect("mkdir metadata");
        std::fs::write(
            workspace_root.join(".ac/workspace.json"),
            r#"{"format_version":1,"contest":"abc351","problems":["a"],"tasks":{"abc351_a":"a"},"template":{"name":"rust-std","version":"1","sha256":"00"},"updated_at":0}"#,
        )
        .expect("write meta");

        let legacy = ac_services::work_unit::synthesize_binding_from_workspace(&unit_root)
            .expect("resolve legacy workspace")
            .expect("legacy mapping");
        assert_eq!(
            legacy.binding.source.as_ref().expect("source").path,
            PathBuf::from(".ac/workspaces/abc351/a/src/main.rs")
        );
        let migrated =
            migrate_workspace_units_with_template_pins(&workspace_root, None, None, None)
                .expect("migrate");
        assert_eq!(legacy.binding.unit_id, migrated[0].unit_id);
        std::fs::remove_file(unit_root.join(".ac/unit.json")).expect("remove migration fixture");
        let initialized = init_local_unit(&project_root, &unit_root, None).expect("init unit");
        assert_eq!(legacy.binding.unit_id, initialized.unit_id);
    }

    #[test]
    fn same_basename_under_different_parents_gets_distinct_ids() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("project");
        let left = init_local_unit(&root, &root.join("left/a"), None).expect("left");
        let right = init_local_unit(&root, &root.join("right/a"), None).expect("right");
        assert_ne!(left.unit_id, right.unit_id);
    }

    #[test]
    fn nested_directory_with_mapped_task_basename_stays_local() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        std::fs::create_dir_all(root.join("a")).expect("mkdir mapped");
        std::fs::create_dir_all(root.join("notes/a")).expect("mkdir nested");
        std::fs::create_dir_all(root.join(".ac")).expect("mkdir metadata");
        std::fs::write(
            root.join(".ac/workspace.json"),
            r#"{"format_version":1,"contest":"abc351","problems":["a"],"tasks":{"abc351_a":"a"},"template":{"name":"rust-std","version":"1","sha256":"00"},"updated_at":0}"#,
        )
        .expect("write meta");
        let nested = init_local_unit(&root, &root.join("notes/a"), None).expect("init nested");
        assert!(nested.official.is_none());
    }

    #[test]
    fn migration_and_init_preserve_invalid_or_future_binding_bytes() {
        let fixtures = [
            "{invalid json\n",
            r#"{"format_version":99,"unit_id":"future","kind":"algorithm"}"#,
        ];
        for original in fixtures {
            let tmp = tempfile::tempdir().expect("tmp");
            let root = tmp.path().join("abc351");
            std::fs::create_dir_all(root.join("a/.ac")).expect("mkdir");
            std::fs::create_dir_all(root.join(".ac")).expect("mkdir metadata");
            std::fs::write(
                root.join(".ac/workspace.json"),
                r#"{"format_version":1,"contest":"abc351","problems":["a"],"tasks":{"abc351_a":"a"},"template":{"name":"rust-std","version":"1","sha256":"00"},"updated_at":0}"#,
            )
            .expect("write meta");
            let unit_file = root.join("a/.ac/unit.json");
            std::fs::write(&unit_file, original).expect("write fixture");

            assert!(migrate_workspace_units_with_template_pins(&root, None, None, None).is_err());
            assert!(init_local_unit(&root, &root.join("a"), None).is_err());
            assert_eq!(std::fs::read_to_string(&unit_file).expect("read"), original);
        }
    }

    #[test]
    fn init_rejects_outside_path_without_creating_it() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project_root = tmp.path().join("project");
        let outside_unit = tmp.path().join("outside/new-unit");
        let result = init_local_unit(&project_root, &outside_unit, None);
        assert!(result.is_err());
        assert!(!outside_unit.exists());
    }

    #[cfg(unix)]
    #[test]
    fn migration_rejects_task_directory_symlink_to_outside_project() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().expect("tmp");
        let project_root = tmp.path().join("project");
        std::fs::create_dir_all(&project_root).expect("mkdir project");
        ac_services::paths::ProjectPaths::init(&project_root).expect("init project");
        let workspace_root = project_root.join(".ac/workspaces/abc351");
        std::fs::create_dir_all(workspace_root.join(".ac")).expect("mkdir workspace");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).expect("mkdir outside");
        symlink(&outside, workspace_root.join("a")).expect("link task directory");
        std::fs::write(
            workspace_root.join(".ac/workspace.json"),
            r#"{"format_version":1,"contest":"abc351","problems":["a"],"tasks":{"abc351_a":"a"},"template":{"name":"rust-std","version":"1","sha256":"00"},"updated_at":0}"#,
        )
        .expect("write meta");

        assert!(
            migrate_workspace_units_with_template_pins(&workspace_root, None, None, None).is_err()
        );
        assert!(!outside.join(".ac/unit.json").exists());
    }

    #[test]
    fn normalize_dependencies_body_strips_optional_header() {
        assert_eq!(
            normalize_dependencies_body("[dependencies]\nfoo = \"=1.0.0\"\n"),
            Some("foo = \"=1.0.0\"".to_owned())
        );
        assert_eq!(
            normalize_dependencies_body("foo = \"=1.0.0\"\n"),
            Some("foo = \"=1.0.0\"".to_owned())
        );
        assert_eq!(normalize_dependencies_body("   \n"), None);
        // A second table header inside the body is rejected.
        assert_eq!(
            normalize_dependencies_body("foo = \"=1.0.0\"\n[dev-dependencies]\nbar = \"=1.0.0\""),
            None
        );
        assert_eq!(normalize_dependencies_body("not = = toml"), None);
    }
}
