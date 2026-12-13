//! Local work-unit binding (`<unit>/.ac/unit.json`): the stable local
//! identity of a problem-and-solution pair (issue #498, ADR-0021 D1).
//!
//! A work unit exists independently of any official contest, session, or
//! network connection. [`OfficialAttachment`] is an optional add-on: a
//! single official problem, one problem of an official contest, and a
//! fully local unit are all the same binding shape, differing only in
//! whether `official` is present. No fake contest, session, or URL is
//! ever synthesized for a local unit.
//!
//! The binding is the resume anchor after a daemon restart: target
//! resolution walks ancestors of the cwd / editing file looking for
//! `unit.json` ([`find_binding_for_path`]) instead of requiring a live
//! session record or an internal session id from the user.

use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::problem_ref::ProblemRef;

/// Version of the `unit.json` format; bump on incompatible changes.
pub const UNIT_FORMAT_VERSION: u32 = 1;

/// Which competition domain a work unit belongs to. Mirrors
/// `ac-session`'s competition kind without depending on it (this crate is
/// the layer below `ac-session`); the session layer converts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitKind {
    /// Algorithm competition (ABC/ARC/AGC etc.).
    Algorithm,
    /// Heuristic competition (AHC etc.).
    Heuristic,
}

/// Optional official attachment: an `AtCoder` problem fetched into, or
/// bound to, this unit. Absence means the unit is fully local.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfficialAttachment {
    /// Provider identifier (`atcoder` for the only adapter that exists).
    pub provider: String,
    /// Official problem identity.
    pub problem_ref: ProblemRef,
    /// Official task URL. Convenience copy of `problem_ref.url()` at
    /// attach time; resolution must not invent one when absent.
    pub url: String,
    /// Session the attachment was fetched under, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Last fetch time, unix millis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at_ms: Option<i64>,
    /// SHA-256 hex of the fetched statement body, when fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement_sha256: Option<String>,
}

impl OfficialAttachment {
    /// Builds an `AtCoder` attachment for `problem_ref`.
    #[must_use]
    pub fn atcoder(problem_ref: ProblemRef) -> Self {
        let url = problem_ref.url();
        Self {
            provider: "atcoder".to_owned(),
            problem_ref,
            url,
            session_id: None,
            fetched_at_ms: None,
            statement_sha256: None,
        }
    }

    /// The official problem identity, if this attachment carries one.
    #[must_use]
    pub fn problem_ref(&self) -> &ProblemRef {
        &self.problem_ref
    }
}

/// Binding to the editable solution source of a unit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceBinding {
    /// Source path relative to the project root (e.g.
    /// `abc351/a/src/main.rs`, or `abc351/src/a.rs` for a
    /// single-package workspace — issue #522). Relative so the binding
    /// survives moving the project tree; callers join it onto the
    /// project root to get the real file.
    pub path: PathBuf,
    /// Language key (`rust`), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Package manifest (`Cargo.toml`) relative to the project root,
    /// when the unit shares one Cargo package with sibling units
    /// (#522). `None` for legacy per-problem packages, where the
    /// manifest sits inside the unit directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<PathBuf>,
    /// Cargo `[[bin]]` target name built from [`Self::path`], when the
    /// unit is one binary of a shared package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin: Option<String>,
    /// Case root relative to the project root — the directory that
    /// owns this unit's `.in`/`.out` cases and `samples/`/`system/`/
    /// `generated/`/`interactive/` subtrees. Single-package workspaces
    /// use `testcases/<task>`; legacy per-problem units derive
    /// `<unit>/testcases` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_root: Option<PathBuf>,
    /// Per-unit human-editable config directory relative to the
    /// project root (`problem.toml`, `spec.toml`, runner/checker
    /// assets). Single-package workspaces use `.ac/units/<task>`;
    /// legacy units derive the unit directory itself when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_dir: Option<PathBuf>,
    /// Per-unit analysis asset directory relative to the project root
    /// (`statement.html`, `spec.json`, bounds, io skeletons).
    /// Single-package workspaces keep it inside the `.ac/units/<task>`
    /// record area; legacy units derive `<unit>/analysis` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis_dir: Option<PathBuf>,
}

impl SourceBinding {
    /// Absolute source path for a project rooted at `project_root`.
    #[must_use]
    pub fn absolute_path(&self, project_root: &Path) -> PathBuf {
        project_root.join(&self.path)
    }

    /// Checks that the recorded source cannot escape the project root.
    ///
    /// # Errors
    ///
    /// Returns `InvalidInput` when the project-relative path is absolute,
    /// empty, or contains a parent traversal component.
    pub fn validate(&self) -> io::Result<()> {
        validate_project_relative(&self.path, "work-unit source path")?;
        for (path, role) in [
            (&self.manifest, "work-unit manifest path"),
            (&self.case_root, "work-unit case root"),
            (&self.config_dir, "work-unit config dir"),
            (&self.analysis_dir, "work-unit analysis dir"),
        ] {
            if let Some(path) = path {
                validate_project_relative(path, role)?;
            }
        }
        Ok(())
    }
}

/// Shared project-relative path rule for every binding-owned location.
fn validate_project_relative(path: &Path, role: &str) -> io::Result<()> {
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path.components().any(|part| {
            matches!(
                part,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("{role} must stay relative to the project root"),
        ));
    }
    Ok(())
}

/// Template identity pinned when the unit was first generated.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplatePinRecord {
    /// Template source: built-in name or project-relative path.
    pub source: String,
    /// Template version as declared by its source.
    pub version: String,
    /// SHA-256 hex of the applied template content.
    pub sha256: String,
    /// When the template was applied, unix millis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_at_ms: Option<i64>,
}

/// On-disk work-unit binding record (`<unit>/.ac/unit.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkUnitBinding {
    /// [`UNIT_FORMAT_VERSION`].
    pub format_version: u32,
    /// Stable project-local unit identifier. Derived deterministically at
    /// creation (see [`derive_unit_id`]) and then persisted, so re-reading
    /// the file after a restart yields the same id.
    pub unit_id: String,
    /// Competition domain of the unit.
    #[serde(default = "default_unit_kind")]
    pub kind: UnitKind,
    /// Human-readable display name, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Official attachment, when the unit is tied to an official problem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub official: Option<OfficialAttachment>,
    /// Editable source binding, when the unit has a known source file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceBinding>,
    /// Template pinned at first generation, when one was applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_pin: Option<TemplatePinRecord>,
}

fn default_unit_kind() -> UnitKind {
    UnitKind::Algorithm
}

/// Deterministic unit id from the unit's project-relative directory and
/// optional official identity. The same directory + attachment always
/// derives the same id, which makes non-destructive migration idempotent
/// and restart resume possible without a registry lookup.
#[must_use]
pub fn derive_unit_id(unit_rel_dir: &str, official: Option<&ProblemRef>) -> String {
    let key = match official {
        Some(problem) => format!("{unit_rel_dir}\0{}/{}\0", problem.contest(), problem.task()),
        None => format!("{unit_rel_dir}\0local\0"),
    };
    let digest = Sha256::digest(key.as_bytes());
    format!("unit-{digest:x}")
}

/// Returns the stable slash-separated path of a unit relative to its
/// owning project root.
///
/// # Errors
///
/// Returns `InvalidInput` when the unit is outside the project root or is
/// the project root itself.
pub fn relative_unit_path(project_root: &Path, unit_root: &Path) -> io::Result<String> {
    let project_root = crate::paths::canonicalize(project_root);
    let unit_root = crate::paths::canonicalize(unit_root);
    let relative = unit_root.strip_prefix(&project_root).map_err(|_| {
        io::Error::new(
            ErrorKind::InvalidInput,
            format!(
                "work unit {} is outside project {}",
                unit_root.display(),
                project_root.display()
            ),
        )
    })?;
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "work unit must have a normal path below the project root",
        ));
    }
    Ok(relative
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/"))
}

impl WorkUnitBinding {
    /// A fully local unit binding (no official attachment, no fabricated
    /// contest/session/URL).
    #[must_use]
    pub fn new_local(unit_rel_dir: &str, kind: UnitKind, source: Option<SourceBinding>) -> Self {
        Self {
            format_version: UNIT_FORMAT_VERSION,
            unit_id: derive_unit_id(unit_rel_dir, None),
            kind,
            display_name: None,
            official: None,
            source,
            template_pin: None,
        }
    }

    /// A unit binding attached to an official problem.
    #[must_use]
    pub fn new_official(
        unit_rel_dir: &str,
        kind: UnitKind,
        official: OfficialAttachment,
        source: Option<SourceBinding>,
        template_pin: Option<TemplatePinRecord>,
    ) -> Self {
        Self {
            format_version: UNIT_FORMAT_VERSION,
            unit_id: derive_unit_id(unit_rel_dir, Some(&official.problem_ref)),
            kind,
            display_name: None,
            official: Some(official),
            source,
            template_pin,
        }
    }

    /// The official problem identity, when this unit has one.
    #[must_use]
    pub fn problem_ref(&self) -> Option<&ProblemRef> {
        self.official.as_ref().map(|o| &o.problem_ref)
    }

    /// Validates persisted invariants that Serde's structural decoding
    /// cannot enforce.
    ///
    /// # Errors
    ///
    /// Returns `InvalidData` when a binding has an unsupported version, an
    /// empty identifier, or a source path that escapes its project root.
    pub fn validate(&self) -> io::Result<()> {
        if self.format_version != UNIT_FORMAT_VERSION {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!(
                    "work-unit format {} is not supported (expected {UNIT_FORMAT_VERSION})",
                    self.format_version
                ),
            ));
        }
        if self.unit_id.trim().is_empty() {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "work-unit identifier must not be empty",
            ));
        }
        if let Some(source) = &self.source {
            source.validate()?;
        }
        Ok(())
    }
}

/// Directory that holds a unit's machine-readable record set. Legacy
/// per-problem units keep `<unit>/.ac`; single-package workspace units
/// (#522) keep `<workspace>/.ac/units/<unit>` so every unit of the
/// shared package has its own `unit.json`, `problem.toml`, `spec.toml`,
/// and `analysis/` area without a per-problem directory.
#[must_use]
pub fn unit_record_dir(unit_root: &Path) -> PathBuf {
    unit_root.join(".ac")
}

/// `.ac/units` directory inside a single-package workspace root.
#[must_use]
pub fn shared_units_dir(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".ac").join("units")
}

/// Record directory of one unit inside a single-package workspace:
/// `<workspace>/.ac/units/<unit>`.
#[must_use]
pub fn shared_unit_record_dir(workspace_root: &Path, unit: &str) -> PathBuf {
    shared_units_dir(workspace_root).join(unit)
}

/// Path of the binding record inside a record directory
/// (`<record_dir>/unit.json`). For legacy units the record directory
/// is `<unit>/.ac`; for single-package units it is
/// `<workspace>/.ac/units/<unit>`.
#[must_use]
pub fn unit_record_path(record_dir: &Path) -> PathBuf {
    record_dir.join("unit.json")
}

/// Path of the binding record for a unit rooted at `unit_root`.
#[must_use]
pub fn unit_binding_path(unit_root: &Path) -> PathBuf {
    unit_record_path(&unit_record_dir(unit_root))
}

/// Reads the binding record inside `record_dir`; `None` when absent.
/// Malformed, unsupported, or invalid records return an error so
/// migration and initialization cannot mistake them for an absent
/// file. Shared-layout record directories (`.ac/units/<unit>`) use the
/// same `unit.json` contract as legacy `<unit>/.ac` directories.
///
/// # Errors
///
/// Returns the underlying IO error, or `InvalidData` for malformed or
/// unsupported records.
pub fn read_record_checked(record_dir: &Path) -> io::Result<Option<WorkUnitBinding>> {
    let directory_metadata = match std::fs::symlink_metadata(record_dir) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if directory_metadata.file_type().is_symlink() || !directory_metadata.is_dir() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("{} must be a real directory", record_dir.display()),
        ));
    }
    let path = unit_record_path(record_dir);
    read_binding_file(&path)
}

fn read_binding_file(path: &Path) -> io::Result<Option<WorkUnitBinding>> {
    let file_metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if file_metadata.file_type().is_symlink() || !file_metadata.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("{} must be a regular file", path.display()),
        ));
    }
    let text = std::fs::read_to_string(path)?;
    let binding: WorkUnitBinding = serde_json::from_str(&text).map_err(|err| {
        io::Error::new(
            ErrorKind::InvalidData,
            format!("cannot parse {}: {err}", path.display()),
        )
    })?;
    binding.validate().map_err(|err| {
        io::Error::new(
            ErrorKind::InvalidData,
            format!("invalid {}: {err}", path.display()),
        )
    })?;
    Ok(Some(binding))
}

/// Reads `<unit_root>/.ac/unit.json`; `None` when absent. Malformed,
/// unsupported, or invalid records return an error so migration and
/// initialization cannot mistake them for an absent file.
///
/// # Errors
///
/// Returns the underlying IO error, or `InvalidData` for malformed or
/// unsupported records.
pub fn read_binding_checked(unit_root: &Path) -> io::Result<Option<WorkUnitBinding>> {
    read_record_checked(&unit_record_dir(unit_root))
}

/// Reads `<unit_root>/.ac/unit.json`; returns `None` for absent or invalid
/// records. Call [`read_binding_checked`] when the distinction matters.
#[must_use]
pub fn read_binding(unit_root: &Path) -> Option<WorkUnitBinding> {
    read_binding_checked(unit_root).ok().flatten()
}

/// Writes the binding record, creating `<unit_root>/.ac/` as needed.
///
/// # Errors
///
/// Returns the IO error when the directory cannot be created or the file
/// cannot be written.
pub fn write_binding(unit_root: &Path, binding: &WorkUnitBinding) -> std::io::Result<PathBuf> {
    write_record(&unit_record_dir(unit_root), binding)
}

/// Writes the binding record inside `record_dir`, creating the
/// directory chain as needed. Used for both legacy `<unit>/.ac` and
/// shared `.ac/units/<unit>` record directories.
///
/// # Errors
///
/// Returns the IO error when the directory cannot be created or the file
/// cannot be written.
pub fn write_record(record_dir: &Path, binding: &WorkUnitBinding) -> std::io::Result<PathBuf> {
    let path = unit_record_path(record_dir);
    ensure_record_dir(record_dir)?;
    let json = serde_json::to_string_pretty(binding)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    std::fs::write(&path, format!("{json}\n"))?;
    Ok(path)
}

/// Creates the binding file only when absent. `create_new` makes concurrent
/// initializers observe one winner instead of overwriting one another.
///
/// # Errors
///
/// Returns `AlreadyExists` when a binding path already exists and the IO
/// error when the directory or file cannot be created or written.
pub fn create_binding(unit_root: &Path, binding: &WorkUnitBinding) -> io::Result<PathBuf> {
    create_record(&unit_record_dir(unit_root), binding)
}

/// [`create_binding`] for an explicit record directory (legacy
/// `<unit>/.ac` or shared `.ac/units/<unit>`).
///
/// # Errors
///
/// Same as [`create_binding`].
pub fn create_record(record_dir: &Path, binding: &WorkUnitBinding) -> io::Result<PathBuf> {
    binding.validate()?;
    let path = unit_record_path(record_dir);
    ensure_record_dir(record_dir)?;
    let json = serde_json::to_vec_pretty(binding)
        .map_err(|err| io::Error::new(ErrorKind::InvalidData, err))?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    file.write_all(&json)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(path)
}

/// Reads the binding record of one unit inside a single-package
/// workspace (`<workspace>/.ac/units/<unit>/unit.json`).
///
/// # Errors
///
/// Same as [`read_record_checked`].
pub fn read_shared_binding(
    workspace_root: &Path,
    unit: &str,
) -> io::Result<Option<WorkUnitBinding>> {
    read_record_checked(&shared_unit_record_dir(workspace_root, unit))
}

/// Creates the binding record of one unit inside a single-package
/// workspace, creating `<workspace>/.ac/units/<unit>/` as needed.
///
/// # Errors
///
/// Same as [`create_record`].
pub fn create_shared_binding(
    workspace_root: &Path,
    unit: &str,
    binding: &WorkUnitBinding,
) -> io::Result<PathBuf> {
    create_record(&shared_unit_record_dir(workspace_root, unit), binding)
}

/// Writes the binding record of one unit inside a single-package
/// workspace.
///
/// # Errors
///
/// Same as [`write_record`].
pub fn write_shared_binding(
    workspace_root: &Path,
    unit: &str,
    binding: &WorkUnitBinding,
) -> io::Result<PathBuf> {
    write_record(&shared_unit_record_dir(workspace_root, unit), binding)
}

/// Creates `record_dir` and every missing ancestor below the first
/// existing one, refusing symlinks at each level. The record dir may
/// be `<unit>/.ac` or `<workspace>/.ac/units/<unit>` (#522).
fn ensure_record_dir(record_dir: &Path) -> io::Result<()> {
    // Collect the missing tail: walk up until an existing ancestor.
    let mut missing = Vec::new();
    let mut cursor = record_dir.to_path_buf();
    loop {
        match std::fs::symlink_metadata(&cursor) {
            Ok(_) => break,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                let Some(parent) = cursor.parent().map(Path::to_path_buf) else {
                    return Err(err);
                };
                missing.push(cursor.file_name().map(PathBuf::from).unwrap_or_default());
                cursor = parent;
            }
            Err(err) => return Err(err),
        }
    }
    ensure_real_directory(&cursor)?;
    for part in missing.iter().rev() {
        cursor = cursor.join(part);
        match std::fs::symlink_metadata(&cursor) {
            Ok(_) => ensure_real_directory(&cursor)?,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                std::fs::create_dir(&cursor)?;
            }
            Err(err) => return Err(err),
        }
    }
    ensure_real_directory(record_dir)
}

fn ensure_real_directory(path: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("{} must be a real directory", path.display()),
        ));
    }
    Ok(())
}

/// A binding found on disk together with the roots that hold it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocatedBinding {
    /// Problem-directory-equivalent root: the unit directory for
    /// legacy per-problem units, the shared workspace root for
    /// single-package units (#522).
    pub unit_root: PathBuf,
    /// Directory holding this unit's `unit.json` record:
    /// `<unit>/.ac` for legacy units,
    /// `<workspace>/.ac/units/<unit>` for single-package units.
    pub record_dir: PathBuf,
    /// The binding record.
    pub binding: WorkUnitBinding,
}

impl LocatedBinding {
    /// Absolute path of this unit's `unit.json` record.
    #[must_use]
    pub fn record_path(&self) -> PathBuf {
        unit_record_path(&self.record_dir)
    }

    /// Unit label used by workspace metadata and CLI selectors: the
    /// unit directory name for legacy units, the `.ac/units/<unit>`
    /// directory name for single-package units.
    #[must_use]
    pub fn unit_name(&self) -> Option<String> {
        let legacy = self.record_dir == unit_record_dir(&self.unit_root);
        let dir = if legacy {
            &self.unit_root
        } else {
            &self.record_dir
        };
        dir.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    }
}

/// Synthesizes (in memory only, nothing written) the binding a legacy
/// contest workspace implies: `<ws>/.ac/workspace.json` maps each problem
/// directory to an official task. Existing workspaces that predate
/// `unit.json` therefore still resolve to an official unit, without any
/// file being touched. Single-package workspaces (#522) map `src/`,
/// `testcases/`, and `.ac/units/` paths onto their unit labels the same
/// way. Returns `None` when no ancestor workspace maps the hint.
///
/// # Errors
///
/// Returns an IO error when the containing project or unit path cannot be
/// resolved, or when the synthesized binding contains an invalid path.
pub fn synthesize_binding_from_workspace(hint: &Path) -> io::Result<Option<LocatedBinding>> {
    let start = crate::paths::canonicalize(hint);
    for ancestor in start.ancestors() {
        let meta_path = ancestor.join(".ac").join("workspace.json");
        let Ok(text) = std::fs::read_to_string(&meta_path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(contest) = meta.get("contest").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(tasks) = meta.get("tasks").and_then(serde_json::Value::as_object) else {
            continue;
        };
        let Some(template_pin) = meta.get("template").and_then(|t| {
            Some(TemplatePinRecord {
                source: t.get("name")?.as_str()?.to_owned(),
                version: t
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                sha256: t.get("sha256")?.as_str()?.to_owned(),
                applied_at_ms: None,
            })
        }) else {
            continue;
        };
        // The hint's problem dir is the ancestor's child on the hint path.
        let Ok(relative) = start.strip_prefix(ancestor) else {
            continue;
        };
        let project_root = match crate::paths::ProjectPaths::discover(ancestor) {
            Ok(project) => project.root,
            Err(err) if err.kind() == ErrorKind::NotFound => ancestor.to_path_buf(),
            Err(err) => return Err(err),
        };
        if workspace_meta_layout(&meta) == WorkspaceLayout::SinglePackage {
            if let Some(located) = synthesize_shared_binding(
                ancestor,
                relative,
                contest,
                tasks,
                template_pin,
                &project_root,
            ) {
                return Ok(Some(located));
            }
            continue;
        }
        let Some(dir_name) = relative
            .components()
            .next()
            .and_then(|part| part.as_os_str().to_str())
        else {
            continue;
        };
        let Some((task, _)) = tasks.iter().find(|(_, dir)| dir.as_str() == Some(dir_name)) else {
            continue;
        };
        let task = task.as_str();
        let Ok(problem_ref) = ProblemRef::new(contest, task) else {
            continue;
        };
        let unit_root = ancestor.join(dir_name);
        let record_dir = unit_record_dir(&unit_root);
        let rel_dir = relative_unit_path(&project_root, &unit_root)?;
        let source = unit_root
            .join("src/main.rs")
            .is_file()
            .then(|| SourceBinding {
                path: PathBuf::from(&rel_dir).join("src/main.rs"),
                language: Some("rust".to_owned()),
                ..SourceBinding::default()
            });
        let official = OfficialAttachment::atcoder(problem_ref);
        let binding = WorkUnitBinding::new_official(
            &rel_dir,
            UnitKind::Algorithm,
            official,
            source,
            Some(template_pin),
        );
        return Ok(Some(LocatedBinding {
            unit_root,
            record_dir,
            binding,
        }));
    }
    Ok(None)
}

/// Single-package branch of [`synthesize_binding_from_workspace`]
/// (#522): maps a hint path inside the shared workspace
/// (`src/<unit>.rs`, `testcases/<unit>/…`, `.ac/units/<unit>/…`) onto
/// the unit's official task. `Ok(None)` means the path belongs to no
/// unit and the caller should keep walking ancestors.
fn synthesize_shared_binding(
    ancestor: &Path,
    relative: &Path,
    contest: &str,
    tasks: &serde_json::Map<String, serde_json::Value>,
    template_pin: TemplatePinRecord,
    project_root: &Path,
) -> Option<LocatedBinding> {
    // The workspace-relative prefix of binding paths; empty
    // when the workspace is itself the project root.
    let rel_workspace = relative_unit_path(project_root, ancestor).unwrap_or_default();
    let unit_name = shared_unit_name_from_rel(relative)?;
    let (task, _) = tasks
        .iter()
        .find(|(_, dir)| dir.as_str() == Some(unit_name))?;
    let task = task.as_str();
    let problem_ref = ProblemRef::new(contest, task).ok()?;
    let unit_root = ancestor.to_path_buf();
    let record_dir = shared_unit_record_dir(ancestor, unit_name);
    let source = shared_source_rel(&unit_root, unit_name).map(|rel| SourceBinding {
        path: PathBuf::from(&rel_workspace).join(rel),
        language: Some("rust".to_owned()),
        manifest: Some(PathBuf::from(&rel_workspace).join("Cargo.toml")),
        bin: Some(unit_name.to_owned()),
        case_root: Some(
            PathBuf::from(&rel_workspace)
                .join("testcases")
                .join(unit_name),
        ),
        config_dir: Some(
            PathBuf::from(&rel_workspace)
                .join(".ac")
                .join("units")
                .join(unit_name),
        ),
        analysis_dir: Some(
            PathBuf::from(&rel_workspace)
                .join(".ac")
                .join("units")
                .join(unit_name)
                .join("analysis"),
        ),
    });
    let official = OfficialAttachment::atcoder(problem_ref);
    let id_key = if rel_workspace.is_empty() {
        unit_name.to_owned()
    } else {
        format!("{rel_workspace}#{unit_name}")
    };
    let binding = WorkUnitBinding::new_official(
        &id_key,
        unit_kind_for_contest(contest),
        official,
        source,
        Some(template_pin),
    );
    Some(LocatedBinding {
        unit_root,
        record_dir,
        binding,
    })
}

/// `Algorithm` vs `Heuristic` from the contest slug, mirroring the
/// workspace generator's rule (`ahc*` contests are heuristic).
fn unit_kind_for_contest(contest: &str) -> UnitKind {
    if contest.starts_with("ahc") {
        UnitKind::Heuristic
    } else {
        UnitKind::Algorithm
    }
}

/// Workspace layout declared by `.ac/workspace.json` (`layout` field,
/// issue #522). Absent or unrecognized values mean the legacy
/// per-problem layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceLayout {
    /// One Cargo package per problem directory (pre-#522 default).
    PerProblem,
    /// One Cargo package per workspace; units live in `src/`,
    /// `testcases/`, and `.ac/units/` (#522).
    SinglePackage,
}

fn workspace_meta_layout(meta: &serde_json::Value) -> WorkspaceLayout {
    match meta.get("layout").and_then(serde_json::Value::as_str) {
        Some("single_package") => WorkspaceLayout::SinglePackage,
        _ => WorkspaceLayout::PerProblem,
    }
}

/// Unit label a path inside a single-package workspace belongs to:
/// `src/<name>.rs`, `src/bin/<name>.rs`, `testcases/<name>/…`,
/// `testcases/<name>.yml`, or `.ac/units/<name>/…`. Returns `None` for
/// workspace-level paths (`Cargo.toml`, `src/` itself, …) that no
/// single unit owns.
fn shared_unit_name_from_rel(relative: &Path) -> Option<&str> {
    let mut components = relative.components();
    let first = components.next()?.as_os_str().to_str()?;
    match first {
        "src" => {
            let second = components.next()?.as_os_str().to_str()?;
            if second == "bin" {
                let file = components.next()?.as_os_str().to_str()?;
                Path::new(file).file_stem()?.to_str()
            } else {
                Path::new(second).file_stem()?.to_str()
            }
        }
        "testcases" => {
            let second = components.next()?.as_os_str().to_str()?;
            if Path::new(second)
                .extension()
                .is_some_and(|ext| ext == "yml")
            {
                Path::new(second).file_stem()?.to_str()
            } else {
                Some(second)
            }
        }
        ".ac" => {
            if components.next()?.as_os_str().to_str()? != "units" {
                return None;
            }
            components.next()?.as_os_str().to_str()
        }
        _ => None,
    }
}

/// Project-relative source path of a single-package unit: `src/<name>.rs`
/// preferred, `src/bin/<name>.rs` (cargo-compete package/bin adopt) as
/// the fallback when only the bin-dir spelling exists.
fn shared_source_rel(workspace_root: &Path, unit: &str) -> Option<String> {
    let direct = workspace_root.join("src").join(format!("{unit}.rs"));
    if direct.is_file() {
        return Some(format!("src/{unit}.rs"));
    }
    let binned = workspace_root
        .join("src")
        .join("bin")
        .join(format!("{unit}.rs"));
    if binned.is_file() {
        return Some(format!("src/bin/{unit}.rs"));
    }
    direct.is_file().then(|| format!("src/{unit}.rs"))
}

/// Locates the work unit for `hint`: a persisted `unit.json` binding if
/// one exists, otherwise the binding synthesized from a legacy
/// `workspace.json` mapping. Read-only; never writes.
///
/// # Errors
///
/// Returns an IO error when an existing binding is malformed or
/// unsupported, or when filesystem access fails.
pub fn locate_unit_for_path(hint: &Path) -> io::Result<Option<LocatedBinding>> {
    if let Some(located) = find_binding_for_path(hint)? {
        return Ok(Some(located));
    }
    synthesize_binding_from_workspace(hint)
}

/// Finds the work unit for `hint` (a cwd or an editing file) by walking
/// ancestors looking for `.ac/unit.json`. The deepest containing unit
/// wins. This is the binding-first half of target resolution: it works
/// with no session record at all, and after any session has closed.
///
/// # Errors
///
/// Returns an IO error when an existing binding is malformed or
/// unsupported, or when filesystem access fails.
pub fn find_binding_for_path(hint: &Path) -> io::Result<Option<LocatedBinding>> {
    // Canonicalizing the hint's existing prefix makes symlinked spellings
    // (`/tmp` vs `/private/tmp`) resolve the same way session workspace
    // matching does; unit roots created through the same spelling then
    // compare equal component-wise via ancestors of that spelling.
    let start = crate::paths::canonicalize(hint);
    for ancestor in start.ancestors() {
        if !ancestor.is_dir() {
            continue;
        }
        if let Some(binding) = read_binding_checked(ancestor)? {
            return Ok(Some(LocatedBinding {
                unit_root: ancestor.to_path_buf(),
                record_dir: unit_record_dir(ancestor),
                binding,
            }));
        }
        // Single-package workspaces (#522) keep one record per unit
        // under `.ac/units/`; the hint selects its unit through the
        // binding's owned paths (source, case root, config, analysis).
        if let Some(located) = find_shared_binding(ancestor, &start)? {
            return Ok(Some(located));
        }
    }
    Ok(None)
}

/// Finds the single-package unit under `workspace_root` whose owned
/// paths contain `hint`. Returns `None` when no unit matches or when
/// several do — a workspace-level cwd (`src/`, the root itself) is
/// deliberately ambiguous and must be resolved by an explicit
/// selector instead of a guessed unit.
fn find_shared_binding(workspace_root: &Path, hint: &Path) -> io::Result<Option<LocatedBinding>> {
    let units_dir = shared_units_dir(workspace_root);
    let Ok(entries) = std::fs::read_dir(&units_dir) else {
        return Ok(None);
    };
    let project_root = match crate::paths::ProjectPaths::discover(workspace_root) {
        Ok(project) => project.root,
        Err(err) if err.kind() == ErrorKind::NotFound => workspace_root.to_path_buf(),
        Err(err) => return Err(err),
    };
    let mut matches: Vec<LocatedBinding> = Vec::new();
    for entry in entries.flatten() {
        let record_dir = entry.path();
        if !record_dir.is_dir() {
            continue;
        }
        let Ok(Some(binding)) = read_record_checked(&record_dir) else {
            continue;
        };
        if shared_binding_match_depth(&project_root, &record_dir, &binding, hint).is_none() {
            continue;
        }
        matches.push(LocatedBinding {
            unit_root: workspace_root.to_path_buf(),
            record_dir,
            binding,
        });
    }
    // Unit-owned paths never overlap between sibling units, so more
    // than one match means the hint sits on a shared boundary —
    // ambiguous, and callers must not guess.
    if matches.len() == 1 {
        Ok(matches.pop())
    } else {
        Ok(None)
    }
}

/// Depth (path-component count) of the owned location containing
/// `hint`, or `None` when the binding does not cover it. Only the
/// unit's own assets match — never the shared workspace root, which
/// every unit would claim.
fn shared_binding_match_depth(
    project_root: &Path,
    record_dir: &Path,
    binding: &WorkUnitBinding,
    hint: &Path,
) -> Option<usize> {
    let mut candidates: Vec<PathBuf> = vec![record_dir.to_path_buf()];
    if let Some(source) = &binding.source {
        candidates.push(project_root.join(&source.path));
        for rel in [&source.case_root, &source.config_dir, &source.analysis_dir]
            .into_iter()
            .flatten()
        {
            candidates.push(project_root.join(rel));
        }
    }
    candidates
        .into_iter()
        .filter(|owned| hint == owned || hint.starts_with(owned))
        .map(|owned| owned.components().count())
        .max()
}

/// Directory names [`scan_units`] never descends into: VCS metadata,
/// build output and dependency trees that cannot hold a work unit and
/// would make a project-wide listing quadratic on real trees.
const SCAN_SKIP_DIRS: &[&str] = &[".git", ".hg", ".svn", "target", "node_modules"];

/// Lists every persisted work-unit binding under `project_root`
/// (issue #504): the sessionless counterpart of `session.list` for
/// clients that must offer local units as ordinary targets.
///
/// The walk is read-only and best-effort: unreadable directories and
/// malformed bindings are skipped rather than failing the whole
/// listing. Results are sorted by unit root so the order is stable
/// across scans.
#[must_use]
pub fn scan_units(project_root: &Path) -> Vec<LocatedBinding> {
    let mut found = Vec::new();
    let mut pending = vec![project_root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        // Single-package workspace units (#522): `<dir>/.ac/units/*/`
        // each hold one `unit.json`; the workspace root is their
        // `unit_root`.
        let units_dir = shared_units_dir(&dir);
        if let Ok(unit_entries) = std::fs::read_dir(&units_dir) {
            for entry in unit_entries.flatten() {
                let record_dir = entry.path();
                if !record_dir.is_dir() {
                    continue;
                }
                if let Ok(Some(binding)) = read_record_checked(&record_dir) {
                    found.push(LocatedBinding {
                        unit_root: dir.clone(),
                        record_dir,
                        binding,
                    });
                }
            }
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || SCAN_SKIP_DIRS.contains(&name.as_ref()) {
                continue;
            }
            // A directory holding `.ac/unit.json` is itself a unit;
            // nested units below it are still discovered by continuing
            // the walk (units may legitimately nest). `Ok(None)` is not
            // a unit; malformed bindings are skipped so one broken
            // directory cannot fail the listing.
            if let Ok(Some(binding)) = read_binding_checked(&path) {
                found.push(LocatedBinding {
                    unit_root: path.clone(),
                    record_dir: unit_record_dir(&path),
                    binding,
                });
            }
            pending.push(path);
        }
    }
    found.sort_by(|a, b| {
        a.unit_root
            .cmp(&b.unit_root)
            .then_with(|| a.record_dir.cmp(&b.record_dir))
    });
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn official() -> OfficialAttachment {
        OfficialAttachment::atcoder(ProblemRef::new("abc351", "abc351_c").expect("valid ref"))
    }

    #[test]
    fn local_binding_carries_no_official_identity() {
        let binding = WorkUnitBinding::new_local(
            "practice/x",
            UnitKind::Algorithm,
            Some(SourceBinding {
                path: PathBuf::from("practice/x/src/main.rs"),
                language: Some("rust".to_owned()),
                manifest: None,
                bin: None,
                case_root: None,
                config_dir: None,
                analysis_dir: None,
            }),
        );
        assert_eq!(binding.format_version, UNIT_FORMAT_VERSION);
        assert!(binding.official.is_none());
        assert!(binding.problem_ref().is_none());
        assert!(binding.unit_id.starts_with("unit-"));
        // Same directory derives the same id (restart/migration stable).
        let again = WorkUnitBinding::new_local("practice/x", UnitKind::Algorithm, None);
        assert_eq!(again.unit_id, binding.unit_id);
    }

    #[test]
    fn official_binding_keeps_problem_ref_without_session() {
        let binding =
            WorkUnitBinding::new_official("abc351/a", UnitKind::Algorithm, official(), None, None);
        let problem = binding.problem_ref().expect("official");
        assert_eq!(problem.contest(), "abc351");
        assert_eq!(problem.task(), "abc351_c");
        assert!(binding.official.expect("attachment").session_id.is_none());
    }

    #[test]
    fn binding_roundtrips_through_unit_json_and_is_found_from_source() {
        let tmp = tempfile::tempdir().expect("tmp");
        let unit_root = tmp.path().join("abc351").join("a");
        std::fs::create_dir_all(unit_root.join("src")).expect("mkdir");
        std::fs::write(unit_root.join("src/main.rs"), "fn main() {}\n").expect("write");
        let binding = WorkUnitBinding::new_official(
            "abc351/a",
            UnitKind::Algorithm,
            official(),
            Some(SourceBinding {
                path: PathBuf::from("abc351/a/src/main.rs"),
                language: Some("rust".to_owned()),
                manifest: None,
                bin: None,
                case_root: None,
                config_dir: None,
                analysis_dir: None,
            }),
            Some(TemplatePinRecord {
                source: "rust-std".to_owned(),
                version: "1".to_owned(),
                sha256: "0".repeat(64),
                applied_at_ms: Some(42),
            }),
        );
        let path = write_binding(&unit_root, &binding).expect("write binding");
        assert!(path.ends_with(".ac/unit.json"));

        // Simulated daemon restart: only the file remains.
        let found = find_binding_for_path(&unit_root.join("src/main.rs"))
            .expect("read binding")
            .expect("binding found from source file");
        assert_eq!(found.binding, binding);
        assert_eq!(
            found
                .binding
                .source
                .expect("source")
                .absolute_path(&crate::paths::canonicalize(tmp.path())),
            crate::paths::canonicalize(&unit_root).join("src/main.rs")
        );
        // And from the unit directory itself (cwd inside the unit).
        assert!(
            find_binding_for_path(&unit_root)
                .expect("read binding")
                .is_some()
        );
    }

    #[test]
    fn deepest_unit_wins_over_outer_unit() {
        let tmp = tempfile::tempdir().expect("tmp");
        let outer = tmp.path().join("ws");
        let inner = outer.join("a");
        std::fs::create_dir_all(inner.join("src")).expect("mkdir");
        write_binding(
            &outer,
            &WorkUnitBinding::new_local("ws", UnitKind::Algorithm, None),
        )
        .expect("outer");
        let inner_binding = WorkUnitBinding::new_local("ws/a", UnitKind::Algorithm, None);
        write_binding(&inner, &inner_binding).expect("inner");

        let found = find_binding_for_path(&inner.join("src/main.rs"))
            .expect("read binding")
            .expect("found");
        assert_eq!(found.binding.unit_id, inner_binding.unit_id);
    }

    #[test]
    fn unsupported_format_version_is_not_read() {
        let tmp = tempfile::tempdir().expect("tmp");
        let unit_root = tmp.path().join("a");
        std::fs::create_dir_all(unit_root.join(".ac")).expect("mkdir");
        std::fs::write(
            unit_binding_path(&unit_root),
            r#"{"format_version":99,"unit_id":"unit-x"}"#,
        )
        .expect("write");
        assert!(read_binding(&unit_root).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn create_binding_refuses_to_write_through_unit_ac_symlink() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().expect("tmp");
        let unit_root = tmp.path().join("unit");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&unit_root).expect("mkdir unit");
        std::fs::create_dir_all(&outside).expect("mkdir outside");
        symlink(&outside, unit_root.join(".ac")).expect("link binding dir");
        let binding = WorkUnitBinding::new_local("unit", UnitKind::Algorithm, None);

        assert!(create_binding(&unit_root, &binding).is_err());
        assert!(!outside.join("unit.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn read_binding_rejects_unit_ac_and_file_symlinks() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().expect("tmp");
        let outside = tmp.path().join("outside");
        let symlinked_dir_unit = tmp.path().join("dir-link");
        let symlinked_file_unit = tmp.path().join("file-link");
        std::fs::create_dir_all(outside.join(".ac")).expect("mkdir outside");
        std::fs::create_dir_all(&symlinked_dir_unit).expect("mkdir dir-link");
        std::fs::create_dir_all(symlinked_file_unit.join(".ac")).expect("mkdir file-link");
        let binding = WorkUnitBinding::new_local("unit", UnitKind::Algorithm, None);
        let json = serde_json::to_string(&binding).expect("serialize");
        std::fs::write(outside.join(".ac/unit.json"), &json).expect("write outside");
        std::fs::write(outside.join("unit.json"), &json).expect("write outside file");
        symlink(outside.join(".ac"), symlinked_dir_unit.join(".ac")).expect("link binding dir");
        symlink(
            outside.join("unit.json"),
            symlinked_file_unit.join(".ac/unit.json"),
        )
        .expect("link binding file");

        assert!(read_binding_checked(&symlinked_dir_unit).is_err());
        assert!(read_binding_checked(&symlinked_file_unit).is_err());
    }
}
