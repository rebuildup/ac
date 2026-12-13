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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceBinding {
    /// Source path relative to the project root (e.g.
    /// `abc351/a/src/main.rs`). Relative so the binding survives moving
    /// the project tree; callers join it onto the project root to get the
    /// real file.
    pub path: PathBuf,
    /// Language key (`rust`), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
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
        if self.path.as_os_str().is_empty()
            || self.path.is_absolute()
            || self.path.components().any(|part| {
                matches!(
                    part,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "work-unit source path must stay relative to the project root",
            ));
        }
        Ok(())
    }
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

/// Path of the binding record for a unit rooted at `unit_root`.
#[must_use]
pub fn unit_binding_path(unit_root: &Path) -> PathBuf {
    unit_root.join(".ac").join("unit.json")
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
    let binding_dir = unit_root.join(".ac");
    let directory_metadata = match std::fs::symlink_metadata(&binding_dir) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if directory_metadata.file_type().is_symlink() || !directory_metadata.is_dir() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("{} must be a real directory", binding_dir.display()),
        ));
    }
    let path = unit_binding_path(unit_root);
    let file_metadata = match std::fs::symlink_metadata(&path) {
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
    let text = std::fs::read_to_string(&path)?;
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
    let path = unit_binding_path(unit_root);
    ensure_unit_binding_dir(unit_root)?;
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
    binding.validate()?;
    let path = unit_binding_path(unit_root);
    ensure_unit_binding_dir(unit_root)?;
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

fn ensure_unit_binding_dir(unit_root: &Path) -> io::Result<()> {
    std::fs::create_dir_all(unit_root)?;
    ensure_real_directory(unit_root)?;
    let binding_dir = unit_root.join(".ac");
    match std::fs::symlink_metadata(&binding_dir) {
        Ok(_) => ensure_real_directory(&binding_dir),
        Err(err) if err.kind() == ErrorKind::NotFound => match std::fs::create_dir(&binding_dir) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                ensure_real_directory(&binding_dir)
            }
            Err(err) => Err(err),
        },
        Err(err) => Err(err),
    }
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

/// A binding found on disk together with the unit root that holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocatedBinding {
    /// Unit root directory (the directory containing `.ac/unit.json`).
    pub unit_root: PathBuf,
    /// The binding record.
    pub binding: WorkUnitBinding,
}

/// Synthesizes (in memory only, nothing written) the binding a legacy
/// contest workspace implies: `<ws>/.ac/workspace.json` maps each problem
/// directory to an official task. Existing workspaces that predate
/// `unit.json` therefore still resolve to an official unit, without any
/// file being touched. Returns `None` when no ancestor workspace maps
/// the hint's problem directory.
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
        // The hint's problem dir is the ancestor's child on the hint path.
        let Ok(relative) = start.strip_prefix(ancestor) else {
            continue;
        };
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
        let template_pin = meta.get("template").and_then(|t| {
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
        });
        let project_root = match crate::paths::ProjectPaths::discover(ancestor) {
            Ok(project) => project.root,
            Err(err) if err.kind() == ErrorKind::NotFound => ancestor.to_path_buf(),
            Err(err) => return Err(err),
        };
        let rel_dir = relative_unit_path(&project_root, &unit_root)?;
        let source = unit_root
            .join("src/main.rs")
            .is_file()
            .then(|| SourceBinding {
                path: PathBuf::from(&rel_dir).join("src/main.rs"),
                language: Some("rust".to_owned()),
            });
        let official = OfficialAttachment::atcoder(problem_ref);
        let binding = WorkUnitBinding::new_official(
            &rel_dir,
            UnitKind::Algorithm,
            official,
            source,
            template_pin,
        );
        return Ok(Some(LocatedBinding { unit_root, binding }));
    }
    Ok(None)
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
                binding,
            }));
        }
    }
    Ok(None)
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
                    binding,
                });
            }
            pending.push(path);
        }
    }
    found.sort_by(|a, b| a.unit_root.cmp(&b.unit_root));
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
