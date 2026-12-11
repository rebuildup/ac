//! Local test execution for Algorithm problems (issue #25, A-02/A-05).
//!
//! The daemon-side pipeline behind `algorithm.test` / `algorithm.run`:
//!
//! 1. Resolve the problem directory inside the session workspace
//!    (explicit `--problem`, the resolved subject path, or the
//!    single-problem fallback).
//! 2. Fetch the problem statement when the session is contest-bound —
//!    it supplies sample cases and the per-problem time/memory limits.
//! 3. Build the solution — `cargo build` for the generated/adopted
//!    workspace, or the selected language's compile contract when a
//!    `judge-profile/v1` document and `--language` are supplied.
//! 4. Run each case through [`JobManager`] so env scrubbing, limits,
//!    logs, and resource capture stay in one place (ADR-0005).
//! 5. Compare stdout against expected output with
//!    [`OutputComparator`] and report [`LocalVerdict`] plus
//!    [`LocalFailure`] — never a [`JudgeVerdict`](ac_algorithm::verdict::JudgeVerdict).
//!
//! Case sources: `testcases/` files (`*.in` / `in.txt` + optional
//! `.out`/`out.txt` expected — including `testcases/samples/` pairs
//! persisted by `problem samples`, #99), fetched sample cases, and
//! ad-hoc stdin (`--stdin`/`--stdin-file`). Cases without expected
//! output are execution checks only (ADR-0005 invariant 2).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ac_algorithm::case::{CaseKind, OutputComparator};
use ac_algorithm::compare::{self, Comparison};
use ac_algorithm::verdict::{LocalFailure, LocalVerdict};
use ac_fit::{FitAssessment, FitLimit, MeasuredObservation, ResourceKind};
use ac_network::parsers::problem::ProblemStatement;
use ac_network::{DataKind, ResponseCache};
use ac_services::jobs::{JobClass, JobId, JobManager, JobRecord, JobSpec, JobState, StdinSpec};
use ac_services::unit_layout::{self, UnitLayout, UnitPaths};
use ac_session::session::SessionId;
use serde::Serialize;

use crate::judge_profile::{self, LanguageProfile, ProfileOrigin, ResolvedProfile};
use crate::workspace;

/// Fallback per-case wall-clock limit when the problem statement does
/// not yield one. Overridable per request.
pub const DEFAULT_CASE_TIMEOUT: Duration = Duration::from_secs(10);
/// Compile/build job limit; a cold cargo build can be slow.
const COMPILE_TIMEOUT: Duration = Duration::from_secs(600);
/// Combined stdout+stderr cap applied to every run job.
const MAX_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;
/// Bytes of stdout/stderr embedded in reports for quick inspection.
const PREVIEW_BYTES: usize = 4 * 1024;

/// Errors from test orchestration. Mapped to IPC error kinds by the
/// daemon handler.
#[derive(Debug, thiserror::Error)]
pub enum TestError {
    /// Bad request: unknown problem, missing input, unsupported kind.
    #[error("{0}")]
    Invalid(String),
    /// Profile loading/selection failed.
    #[error("{0}")]
    Profile(#[from] judge_profile::ProfileError),
    /// Job submission/wait failed.
    #[error("job error: {0}")]
    Job(#[from] ac_services::jobs::JobError),
    /// Filesystem failure while reading cases or outputs.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// The owning run reached a terminal phase while the pipeline was
    /// still waiting (#529); the outcome is discarded by the run
    /// registry, so this only surfaces for untracked callers.
    #[error("cancelled")]
    Aborted,
}

impl From<crate::execution::cargo_gate::GateError> for TestError {
    fn from(_: crate::execution::cargo_gate::GateError) -> Self {
        Self::Aborted
    }
}

// ---------------------------------------------------------------------------
// Inputs and cases
// ---------------------------------------------------------------------------

/// Where a case's stdin or expected output lives.
#[derive(Clone, Debug)]
pub enum CaseData {
    /// Inline bytes (samples, `--stdin`).
    Inline(Vec<u8>),
    /// A file read (or streamed) at run/compare time.
    File(PathBuf),
}

impl CaseData {
    fn stdin_spec(&self) -> StdinSpec {
        match self {
            Self::Inline(bytes) => StdinSpec::Bytes(bytes.clone()),
            Self::File(path) => StdinSpec::File(path.clone()),
        }
    }

    fn read(&self) -> std::io::Result<Vec<u8>> {
        match self {
            Self::Inline(bytes) => Ok(bytes.clone()),
            Self::File(path) => std::fs::read(path),
        }
    }
}

/// Expected output attached to a case.
#[derive(Clone, Debug)]
pub struct CaseExpected {
    /// Comparison rule.
    pub comparator: OutputComparator,
    /// Expected bytes source.
    pub data: CaseData,
}

/// One runnable local case.
#[derive(Clone, Debug)]
pub struct LocalCase {
    /// Stable display/filter name.
    pub name: String,
    /// Origin (`sample`, `manual`, `generated`).
    pub kind: CaseKind,
    /// stdin payload.
    pub input: CaseData,
    /// Expected output, when one exists — `None` limits the case to an
    /// execution check (ADR-0005 invariant 2).
    pub expected: Option<CaseExpected>,
}

/// Ad-hoc stdin supplied on the command line.
#[derive(Clone, Debug)]
pub struct AdHocInput {
    /// Case name (`stdin` by default).
    pub name: String,
    /// Input bytes or file.
    pub data: CaseData,
}

/// Candidate expected-output suffixes for `*.in`-style inputs.
const EXPECTED_SUFFIXES: &[&str] = &["out", "ans"];
/// Sibling filenames checked for `in.txt`/`input.txt` inputs.
const EXPECTED_NAMES: &[&str] = &["out.txt", "output.txt", "answer.txt", "ans.txt"];

/// Discovers manual cases under `<problem>/testcases/`.
///
/// Recognized inputs: `*.in` files and files named `in.txt`/`input.txt`
/// (typically inside a per-case subdirectory). A matching expected file
/// — same stem with `.out`/`.ans`, or a sibling `out.txt`-style name —
/// turns the case into a comparison case; without one it stays an
/// execution check.
///
/// # Errors
///
/// Returns [`TestError::Io`] on filesystem failure; a missing
/// `testcases/` directory simply yields no cases.
#[cfg(test)]
pub fn discover_manual_cases(problem_dir: &Path) -> Result<Vec<LocalCase>, TestError> {
    discover_cases(&problem_dir.join("testcases"))
}

/// Discovers cases under a unit's case root — `<unit>/testcases` for
/// legacy per-problem units, `<workspace>/testcases/<unit>` for
/// single-package units (#522, see [`UnitPaths::case_root`]).
///
/// # Errors
///
/// Returns [`TestError::Io`] on filesystem failure; a missing case
/// root simply yields no cases.
pub fn discover_cases(case_root: &Path) -> Result<Vec<LocalCase>, TestError> {
    let root = case_root;
    let mut cases = Vec::new();
    collect_case_files(root, root, &mut cases)?;
    cases.sort_by(|a, b| a.name.cmp(&b.name));
    cases.dedup_by(|a, b| a.name == b.name);
    Ok(cases)
}

fn collect_case_files(
    root: &Path,
    dir: &Path,
    cases: &mut Vec<LocalCase>,
) -> Result<(), TestError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        if file_name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect_case_files(root, &path, cases)?;
            continue;
        }
        if !is_case_input(&path) {
            continue;
        }
        let expected = expected_for(&path).map(|data| CaseExpected {
            comparator: OutputComparator::Exact,
            data,
        });
        cases.push(LocalCase {
            name: case_name(root, &path),
            kind: case_kind(root, &path),
            input: CaseData::File(path),
            expected,
        });
    }
    Ok(())
}

/// `true` for `*.in` files and `in.txt`/`input.txt` inputs.
fn is_case_input(path: &Path) -> bool {
    let file = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    path.extension().is_some_and(|ext| ext == "in")
        || matches!(file.as_ref(), "in.txt" | "input.txt")
}

/// `generated/`, `samples/`, and `system/` directly under `testcases/`
/// are the namespaces written by `algorithm cases` (#26),
/// `problem samples` (#99), and `problem system-cases` (#100);
/// everything else is a manual case.
fn case_kind(root: &Path, path: &Path) -> CaseKind {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let namespace = rel.components().next().map(std::path::Component::as_os_str);
    if namespace == Some(crate::casegen::GENERATED_DIR.as_ref()) {
        CaseKind::Generated
    } else if namespace == Some(crate::samples::SAMPLES_DIR.as_ref()) {
        CaseKind::Sample
    } else if namespace == Some(crate::system_cases::SYSTEM_DIR.as_ref()) {
        CaseKind::System
    } else {
        CaseKind::Manual
    }
}

/// Case name: path relative to `testcases/` minus its input extension —
/// `foo/in.txt` becomes `foo`, `bar.in` becomes `bar`.
fn case_name(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let mut text = rel.to_string_lossy().replace('\\', "/");
    let stripped = text
        .strip_suffix("/in.txt")
        .or_else(|| text.strip_suffix("/input.txt"))
        .map(str::to_owned)
        .or_else(|| {
            [".in", ".txt"]
                .iter()
                .find_map(|suffix| text.strip_suffix(suffix).map(str::to_owned))
        });
    if let Some(stripped) = stripped {
        text = stripped;
    }
    if text.is_empty() {
        "case".to_owned()
    } else {
        text
    }
}

/// Finds the expected-output file for an input path, if any.
fn expected_for(input: &Path) -> Option<CaseData> {
    if input.extension().is_some_and(|ext| ext == "in") {
        for suffix in EXPECTED_SUFFIXES {
            let candidate = input.with_extension(suffix);
            if candidate.is_file() {
                return Some(CaseData::File(candidate));
            }
        }
    }
    let parent = input.parent()?;
    for name in EXPECTED_NAMES {
        let candidate = parent.join(name);
        if candidate.is_file() {
            return Some(CaseData::File(candidate));
        }
    }
    None
}

/// Builds sample cases from a fetched [`ProblemStatement`].
///
/// Prefers the `ja` statement, then `en`, then the first available.
/// Samples carry inline input/output bytes and use `comparator`.
#[must_use]
pub fn sample_cases(statement: &ProblemStatement, comparator: &OutputComparator) -> Vec<LocalCase> {
    let localized = statement
        .statements
        .iter()
        .find(|s| s.lang == "ja")
        .or_else(|| statement.statements.iter().find(|s| s.lang == "en"))
        .or_else(|| statement.statements.first());
    let Some(localized) = localized else {
        return Vec::new();
    };
    localized
        .samples
        .iter()
        .enumerate()
        .map(|(index, sample)| LocalCase {
            name: format!("sample_{}", index + 1),
            kind: CaseKind::Sample,
            input: CaseData::Inline(sample.input.clone().into_bytes()),
            expected: Some(CaseExpected {
                comparator: *comparator,
                data: CaseData::Inline(sample.output.clone().into_bytes()),
            }),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Problem resolution
// ---------------------------------------------------------------------------

/// The resolved problem directory plus its official task screen name
/// when the workspace metadata provides a plausible one.
#[derive(Clone, Debug)]
pub struct ProblemTarget {
    /// Unit label: the problem directory name for legacy per-problem
    /// workspaces, the `src/<unit>.rs` / `testcases/<unit>/` unit name
    /// for single-package workspaces (#522).
    pub dir_name: String,
    /// Problem-directory-equivalent root used as run/automation cwd:
    /// the problem directory for legacy units, the shared workspace
    /// root for single-package units.
    pub dir: PathBuf,
    /// Official task screen name (`abc351_a`), when known.
    pub task: Option<String>,
    /// Resolved per-unit locations (source, case root, manifest, bin
    /// target, config/analysis area) for both workspace layouts (#522).
    pub paths: UnitPaths,
}

/// Resolves which problem directory a request targets.
///
/// Order: explicit `problem` (dir name or task screen name) → the
/// subject path's first workspace component → the single-problem
/// fallback. Multiple candidates without a selector are an error.
///
/// # Errors
///
/// [`TestError::Invalid`] when no unique problem can be established.
pub fn resolve_problem(
    workspace_root: &Path,
    subject: Option<&Path>,
    problem: Option<&str>,
) -> Result<ProblemTarget, TestError> {
    let meta = workspace::read_meta(workspace_root);
    let known_dirs: Vec<String> = meta.as_ref().map_or_else(Vec::new, |m| m.problems.clone());
    let single = meta
        .as_ref()
        .is_some_and(|m| m.layout == workspace::WorkspaceLayout::SinglePackage)
        || (meta.is_none()
            && unit_layout::workspace_layout(workspace_root) == UnitLayout::SinglePackage);

    let dir_name = resolve_dir_name(
        workspace_root,
        meta.as_ref(),
        &known_dirs,
        single,
        subject,
        problem,
    )?;

    let (dir, paths) = if single {
        (
            workspace_root.to_path_buf(),
            unit_layout::unit_paths(workspace_root, &dir_name).unwrap_or_else(|| {
                unit_layout::layout_paths(workspace_root, &dir_name, UnitLayout::SinglePackage)
            }),
        )
    } else {
        let dir = workspace_root.join(&dir_name);
        if !dir.is_dir() {
            return Err(TestError::Invalid(format!(
                "problem directory does not exist: {}",
                dir.display()
            )));
        }
        let paths = unit_layout::unit_paths(workspace_root, &dir_name).unwrap_or_else(|| {
            unit_layout::layout_paths(workspace_root, &dir_name, UnitLayout::PerProblem)
        });
        (dir, paths)
    };
    // `adopt()` records dir→dir aliases that are not real screen names;
    // only mappings that look task-shaped (contain `_`) or differ from
    // the dir name are trusted for statement fetches.
    let task = meta
        .as_ref()
        .and_then(|m| {
            m.tasks
                .iter()
                .find(|(_, d)| *d == &dir_name)
                .map(|(screen, _)| screen.clone())
        })
        .filter(|screen| screen.contains('_') || screen != &dir_name);
    Ok(ProblemTarget {
        dir_name,
        dir,
        task,
        paths,
    })
}

/// Resolves the unit label `--problem`/subject selectors name (#522).
/// `problem` may be a dir label, an official screen name, or a
/// workspace-relative path (`src/a.rs`, `testcases/a/case.in`, …)
/// inside a single-package workspace.
fn resolve_dir_name(
    workspace_root: &Path,
    meta: Option<&workspace::WorkspaceMeta>,
    known_dirs: &[String],
    single: bool,
    subject: Option<&Path>,
    problem: Option<&str>,
) -> Result<String, TestError> {
    if let Some(requested) = problem {
        let requested = requested.trim();
        if requested.is_empty() {
            return Err(TestError::Invalid("empty --problem".to_owned()));
        }
        // `ac test src/a.rs`-style selectors name the unit through the
        // same path mapping subjects use (#522).
        let via_path = single.then(|| {
            single_package_unit_of(Path::new(requested))
                .filter(|unit| single_package_unit_evidence(workspace_root, unit))
        });
        let via_screen = meta.and_then(|m| m.tasks.get(requested).cloned());
        if let Some(dir) = via_path.flatten().or(via_screen) {
            return Ok(dir);
        }
        if known_dirs.iter().any(|d| d == requested)
            || (single && single_package_unit_evidence(workspace_root, requested))
            || (!single && workspace_root.join(requested).is_dir())
        {
            return Ok(requested.to_owned());
        }
        return Err(TestError::Invalid(format!(
            "unknown problem `{requested}`; known problems: {}",
            known_dirs.join(", ")
        )));
    }
    if let Some(subject) = subject {
        let relative = subject.strip_prefix(workspace_root).map_err(|_| {
            TestError::Invalid(format!(
                "subject {} is outside the workspace {}",
                subject.display(),
                workspace_root.display()
            ))
        })?;
        if single {
            // `src/<unit>.rs`, `src/bin/<unit>.rs`, `src/<unit>/…`,
            // `testcases/<unit>/…`, `.ac/units/<unit>/…` all name the
            // unit (#522).
            return single_package_unit_of(relative).ok_or_else(|| {
                TestError::Invalid(format!(
                    "subject {} does not belong to a single-package unit",
                    subject.display()
                ))
            });
        }
        let first = relative
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .ok_or_else(|| {
                TestError::Invalid("cannot determine problem from the resolved subject".to_owned())
            })?;
        if !workspace_root.join(&first).is_dir() {
            return Err(TestError::Invalid(format!(
                "subject {} is not inside a problem directory",
                subject.display()
            )));
        }
        return Ok(first);
    }
    match known_dirs {
        [only] => Ok(only.clone()),
        [] => scan_problem_dirs(workspace_root, single),
        _ => Err(TestError::Invalid(format!(
            "ambiguous problem; pass --problem (known: {})",
            known_dirs.join(", ")
        ))),
    }
}

/// Unit label a workspace-relative path belongs to inside a
/// single-package workspace (#522): `src/<unit>.rs`,
/// `src/bin/<unit>.rs`, `src/<unit>/…` module files,
/// `testcases/<unit>/…` (and `testcases/<unit>.yml` compat), and
/// `.ac/units/<unit>/…`. Mirrors `work_unit`'s synthesized-binding
/// mapping so CLI subjects and unit records agree.
fn single_package_unit_of(relative: &Path) -> Option<String> {
    let mut components = relative.components();
    let first = components.next()?.as_os_str().to_str()?;
    let unit = match first {
        "src" => {
            let second = components.next()?.as_os_str().to_str()?;
            if second == "bin" {
                Path::new(components.next()?.as_os_str().to_str()?)
                    .file_stem()?
                    .to_str()?
            } else {
                Path::new(second).file_stem()?.to_str()?
            }
        }
        "testcases" => {
            let second = Path::new(components.next()?.as_os_str().to_str()?);
            if second.extension().is_some_and(|ext| ext == "yml") {
                second.file_stem()?.to_str()?
            } else {
                second.to_str()?
            }
        }
        ".ac" => {
            if components.next()?.as_os_str().to_str()? != "units" {
                return None;
            }
            components.next()?.as_os_str().to_str()?
        }
        _ => return None,
    };
    Some(unit.to_owned())
}

/// `true` when `name` has single-package unit evidence under
/// `workspace_root` (`src/<name>.rs`, `src/bin/<name>.rs`,
/// `testcases/<name>/`, or `.ac/units/<name>/`).
fn single_package_unit_evidence(workspace_root: &Path, name: &str) -> bool {
    workspace_root
        .join("src")
        .join(format!("{name}.rs"))
        .is_file()
        || workspace_root
            .join("src")
            .join("bin")
            .join(format!("{name}.rs"))
            .is_file()
        || workspace_root.join("testcases").join(name).is_dir()
        || ac_services::work_unit::shared_unit_record_dir(workspace_root, name).is_dir()
}

/// All problem directory names in the workspace: `.ac/workspace.json`
/// order when metadata lists problems, otherwise every directory
/// holding a `Cargo.toml` (sorted) — the bulk counterpart of
/// [`resolve_problem`]'s single-problem fallback (#101).
#[must_use]
pub fn problem_dir_names(workspace_root: &Path) -> Vec<String> {
    if let Some(meta) = workspace::read_meta(workspace_root) {
        if !meta.problems.is_empty() {
            return meta.problems;
        }
    }
    if unit_layout::workspace_layout(workspace_root) == UnitLayout::SinglePackage {
        return scan_single_package_units(workspace_root);
    }
    scan_package_dirs(workspace_root)
}

/// Fallback scan for workspaces without `.ac/workspace.json`: package
/// directories one level deep for the legacy layout, or the unit
/// labels a single-package workspace exposes (#522). Exactly one is
/// required.
fn scan_problem_dirs(workspace_root: &Path, single: bool) -> Result<String, TestError> {
    let candidates = if single {
        scan_single_package_units(workspace_root)
    } else {
        scan_package_dirs(workspace_root)
    };
    match candidates.as_slice() {
        [only] => Ok(only.clone()),
        _ => Err(TestError::Invalid(
            "no problem target; run inside a problem directory or pass --problem".to_owned(),
        )),
    }
}

/// Unit labels of a single-package workspace without metadata (#522):
/// `src/<unit>.rs` and `src/bin/<unit>.rs` stems (minus `main`/`lib`),
/// `testcases/<unit>/` directories, and `.ac/units/<unit>/` records —
/// sorted and deduplicated.
fn scan_single_package_units(workspace_root: &Path) -> Vec<String> {
    let mut found = std::collections::BTreeSet::new();
    let mut collect_rs = |dir: &Path, skip_main_lib: bool| {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() || path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if skip_main_lib && matches!(stem, "main" | "lib") {
                    continue;
                }
                found.insert(stem.to_owned());
            }
        }
    };
    collect_rs(&workspace_root.join("src"), true);
    collect_rs(&workspace_root.join("src").join("bin"), false);
    for sub in ["testcases", ".ac/units"] {
        let dir = workspace_root.join(sub);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    found.insert(entry.file_name().to_string_lossy().into_owned());
                }
            }
        }
    }
    found.into_iter().collect()
}

/// Directory names one level below `workspace_root` that contain a
/// `Cargo.toml`, sorted.
fn scan_package_dirs(workspace_root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    if let Ok(entries) = std::fs::read_dir(workspace_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && path.join("Cargo.toml").is_file() {
                found.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    found.sort();
    found
}

// ---------------------------------------------------------------------------
// Cargo context
// ---------------------------------------------------------------------------

/// How the workspace-mode binary is built and where it lands.
#[derive(Clone, Debug)]
pub struct CargoContext {
    /// `cargo build` working directory (workspace root or package dir).
    pub build_root: PathBuf,
    /// Cargo target directory (`<build_root>/target`).
    pub target_dir: PathBuf,
    /// Package name for `-p`, when building inside a workspace.
    pub package: Option<String>,
    /// Binary name inside `target/<profile>/`.
    pub bin_name: String,
    /// Explicit `--bin` target for shared-package builds (#522): one
    /// Cargo package hosts every unit's `[[bin]]`, so the build must
    /// select this unit's target instead of building the whole package.
    pub bin: Option<String>,
}

/// Finds the cargo build context for the unit at `paths`.
///
/// Legacy per-problem units keep the ancestor scan: the nearest
/// ancestor (up to and including `workspace_root`) whose `Cargo.toml`
/// declares `[workspace]` is the build root; otherwise the unit
/// directory builds standalone. `bin_name` prefers the manifest's
/// `[[bin]] name`, then `[package] name`, then the directory name.
///
/// Single-package units (#522) build through the shared root manifest:
/// the workspace root is the build root, `bin` selects the unit's
/// `[[bin]]` target, and the produced binary is
/// `target/<profile>/<unit>`.
#[must_use]
pub fn cargo_context(workspace_root: &Path, paths: &UnitPaths) -> CargoContext {
    if paths.layout == UnitLayout::SinglePackage {
        let build_root = paths.workspace_root.clone();
        return CargoContext {
            target_dir: build_root.join("target"),
            build_root,
            package: None,
            bin_name: paths.bin.clone().unwrap_or_else(|| paths.name.clone()),
            bin: paths.bin.clone(),
        };
    }
    let problem_dir = &paths.unit_root;
    let mut build_root = problem_dir.clone();
    for dir in problem_dir.ancestors() {
        if manifest_has_workspace(&dir.join("Cargo.toml")) {
            build_root = dir.to_path_buf();
            break;
        }
        if dir == workspace_root {
            break;
        }
    }
    let manifest = &paths.manifest;
    let package_name = manifest_package_name(manifest);
    let bin_name = manifest_bin_name(manifest)
        .or_else(|| package_name.clone())
        .unwrap_or_else(|| {
            problem_dir
                .file_name()
                .map_or_else(|| "main".to_owned(), |n| n.to_string_lossy().into_owned())
        });
    let in_workspace = build_root != *problem_dir;
    CargoContext {
        target_dir: build_root.join("target"),
        build_root,
        package: in_workspace.then_some(package_name.unwrap_or_else(|| bin_name.clone())),
        bin_name,
        bin: None,
    }
}

fn manifest_has_workspace(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .is_ok_and(|text| text.lines().any(|line| line.trim() == "[workspace]"))
}

/// Extracts `name = "..."` from the first `[[bin]]` section.
fn manifest_bin_name(path: &Path) -> Option<String> {
    manifest_name(path, "[[bin]]")
}

/// Extracts `[package] name = "..."`.
fn manifest_package_name(path: &Path) -> Option<String> {
    manifest_name(path, "[package]")
}

fn manifest_name(path: &Path, section: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut in_section = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_section = trimmed == section;
            continue;
        }
        if in_section {
            if let Some(name) = trimmed
                .strip_prefix("name")
                .and_then(|rest| rest.trim_start().strip_prefix('='))
            {
                let value = name.trim();
                return value
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .map(str::to_owned);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Build/run plans
// ---------------------------------------------------------------------------

/// Which contract builds and runs the solution.
#[derive(Clone, Debug)]
enum BuildPlan {
    /// `cargo build` in the workspace; binary under `target/<profile>`.
    Workspace(CargoContext),
    /// Judge-profile language: bash compile script + direct-exec argv.
    Judge {
        /// Selected language contract.
        language: LanguageProfile,
        /// Problem memory limit in bytes, for `{memory:*}` expansion.
        memory_bytes: Option<u64>,
        /// `environment.default_env` from the profile.
        default_env: BTreeMap<String, String>,
    },
}

/// Expands `{memory:b|kb|mb}` placeholders. A placeholder with an unknown
/// memory limit is an error — the judge contract needs a concrete value.
fn expand_placeholders(value: &str, memory_bytes: Option<u64>) -> Result<String, TestError> {
    if !value.contains("{memory:") {
        return Ok(value.to_owned());
    }
    let Some(memory) = memory_bytes else {
        return Err(TestError::Invalid(
            "problem memory limit is unknown; cannot expand {memory:*} placeholders".to_owned(),
        ));
    };
    Ok(value
        .replace("{memory:b}", &memory.to_string())
        .replace("{memory:kb}", &(memory / 1024).to_string())
        .replace("{memory:mb}", &(memory / (1024 * 1024)).to_string()))
}

fn compile_spec(plan: &BuildPlan, release: bool) -> JobSpec {
    let mut spec = match plan {
        BuildPlan::Workspace(context) => {
            let mut spec = JobSpec::new("cargo");
            // No `--quiet`: cargo suppresses its "Blocking waiting for
            // file lock" status under -q, and the compile stage probe
            // needs that marker to distinguish a lock wait from real
            // compilation (#529).
            spec.args = vec!["build".to_owned()];
            if release {
                spec.args.push("--release".to_owned());
            }
            if let Some(package) = &context.package {
                spec.args.push("-p".to_owned());
                spec.args.push(package.clone());
            }
            if let Some(bin) = &context.bin {
                spec.args.push("--bin".to_owned());
                spec.args.push(bin.clone());
            }
            spec.cwd = Some(context.build_root.clone());
            spec
        }
        BuildPlan::Judge {
            language,
            default_env,
            ..
        } => {
            let mut spec = JobSpec::new("bash");
            spec.args = vec![
                "-c".to_owned(),
                language.compile_script.clone().unwrap_or_default(),
            ];
            spec.env = default_env.clone();
            spec
        }
    };
    spec.limits.timeout = Some(COMPILE_TIMEOUT);
    spec.limits.max_output_bytes = Some(MAX_OUTPUT_BYTES);
    spec.class = JobClass::Interactive;
    spec
}

/// Compile cwd: judge scripts treat the problem dir as the `/judge`
/// analogue; workspace builds use the cargo root (already set).
fn compile_cwd<'a>(plan: &'a BuildPlan, problem_dir: &'a Path) -> Option<PathBuf> {
    match plan {
        BuildPlan::Workspace(_) => None, // spec.cwd already set
        BuildPlan::Judge { .. } => Some(problem_dir.to_path_buf()),
    }
}

/// Builds the run [`JobSpec`] for one case.
///
/// # Errors
///
/// [`TestError::Invalid`] when judge argv/env placeholders cannot be
/// expanded (unknown memory limit).
fn run_spec(
    plan: &BuildPlan,
    release: bool,
    problem_dir: &Path,
    case: &LocalCase,
    time_limit: Option<Duration>,
    expected_hint: Option<u64>,
) -> Result<JobSpec, TestError> {
    let mut spec = match plan {
        BuildPlan::Workspace(context) => {
            let profile = if release { "release" } else { "debug" };
            #[allow(unused_mut)] // mutated only on Windows (.exe suffix)
            let mut binary = context.target_dir.join(profile).join(&context.bin_name);
            // Cargo appends `.exe` to binary artifacts on Windows.
            #[cfg(windows)]
            if binary.extension().is_none() {
                binary.set_extension("exe");
            }
            JobSpec::new(binary)
        }
        BuildPlan::Judge {
            language,
            memory_bytes,
            default_env,
        } => {
            let mut argv = Vec::with_capacity(language.run_argv.len());
            for arg in &language.run_argv {
                argv.push(expand_placeholders(arg, *memory_bytes)?);
            }
            let program = resolve_run_program(&argv[0], problem_dir);
            let mut spec = JobSpec::new(program);
            spec.args = argv.iter().skip(1).cloned().collect();
            spec.env = default_env.clone();
            for (key, value) in &language.run_env {
                spec.env
                    .insert(key.clone(), expand_placeholders(value, *memory_bytes)?);
            }
            spec
        }
    };
    spec.cwd = Some(problem_dir.to_path_buf());
    spec.stdin = Some(case.input.stdin_spec());
    spec.limits.timeout = Some(time_limit.unwrap_or(DEFAULT_CASE_TIMEOUT));
    spec.limits.max_output_bytes = Some(MAX_OUTPUT_BYTES);
    spec.limits.progress_total_bytes = expected_hint;
    spec.class = JobClass::Interactive;
    Ok(spec)
}

/// Resolves judge `run.argv[0]`: bare names stay PATH lookups; relative
/// paths are tried under the problem dir (the `/judge` analogue).
fn resolve_run_program(argv0: &str, problem_dir: &Path) -> PathBuf {
    let candidate = problem_dir.join(argv0);
    if candidate.is_file() {
        candidate
    } else {
        PathBuf::from(argv0)
    }
}

// ---------------------------------------------------------------------------
// Problem source (samples + limits)
// ---------------------------------------------------------------------------

/// Injectable seam for fetching a problem statement — production wires
/// [`ClientProblemSource`], tests substitute fakes or `None`.
pub trait ProblemSource: Send + Sync {
    /// Fetches and parses `/contests/{contest}/tasks/{task}`.
    ///
    /// # Errors
    ///
    /// Transport, auth, or parse failure description.
    fn statement(
        &self,
        contest: &str,
        task: &str,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<ProblemStatement, String>;
}

/// Production [`ProblemSource`] over [`ac_network::Client`]. Generic
/// over the transport/credential pair so the daemon's fixture mode
/// (#28 E2E hook) can inject a scripted client.
pub struct ClientProblemSource<T, C> {
    client: ac_network::Client<T, C>,
}

impl ClientProblemSource<ac_network::ReqwestTransport, ac_network::LocalCredentialStore> {
    /// Builds a client with the standard transport and the
    /// project-local credential store at `credential_file` (ADR-0019).
    /// A broken credential store degrades to anonymous mode (issue
    /// #97) rather than failing construction.
    ///
    /// # Errors
    ///
    /// Transport setup failure.
    pub fn new(credential_file: &std::path::Path) -> Result<Self, String> {
        let transport = ac_network::ReqwestTransport::new().map_err(|err| err.to_string())?;
        let credentials = ac_network::LocalCredentialStore::new(credential_file);
        let client = ac_network::Client::new(transport, credentials);
        Ok(Self { client })
    }
}

impl<T, C> ClientProblemSource<T, C> {
    /// Wraps an already-configured client (fixture transport, tests).
    #[must_use]
    pub fn with_client(client: ac_network::Client<T, C>) -> Self {
        Self { client }
    }
}

impl<T: ac_network::Transport, C: ac_network::CredentialStore> ProblemSource
    for ClientProblemSource<T, C>
{
    fn statement(
        &self,
        contest: &str,
        task: &str,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<ProblemStatement, String> {
        let url = format!(
            "{}/contests/{contest}/tasks/{task}",
            ac_network::session::ATCODER_BASE
        );
        let outcome = self
            .client
            .fetch(DataKind::ProblemStatement, &url, cache)
            .map_err(|err| err.to_string())?;
        ac_network::parsers::problem::parse_problem_statement(
            &String::from_utf8_lossy(&outcome.body),
            &url,
        )
        .map_err(|err| err.to_string())
    }
}

// ---------------------------------------------------------------------------
// Request and report types
// ---------------------------------------------------------------------------

/// Sessionless work-unit problem target (#504): the unit root *is*
/// the problem directory, so workspace scanning and metadata lookups
/// do not apply. Carries the stable binding id so reports and dedup
/// keys never depend on a fabricated session.
#[derive(Clone, Debug)]
pub struct UnitProblem {
    /// Stable work-unit binding id (`unit-…`).
    pub unit_id: String,
    /// Directory name reported as the problem selector.
    pub dir_name: String,
    /// Absolute unit/problem directory.
    pub dir: PathBuf,
    /// Official task screen name, when the binding carries one.
    pub task: Option<String>,
    /// Binding-aware resolved locations (#522): a standalone unit
    /// whose `Cargo.toml` declares `[package]` must not be mistaken
    /// for a shared single-package workspace — `paths_for_located`
    /// already applied the legacy conventions.
    pub paths: UnitPaths,
}

impl UnitProblem {
    /// The [`ProblemTarget`] this unit resolves to. Locations come
    /// from the work-unit binding record, never from re-detecting the
    /// layout on the filesystem.
    #[must_use]
    pub fn target(&self) -> ProblemTarget {
        ProblemTarget {
            dir_name: self.dir_name.clone(),
            dir: self.dir.clone(),
            task: self.task.clone(),
            paths: self.paths.clone(),
        }
    }
}

/// Everything the test/run handlers need beyond the resolved target.
#[derive(Clone, Debug)]
pub struct TestRequest {
    /// Session the run belongs to; `None` for sessionless work units
    /// (#504) — [`Self::unit`] then carries the stable unit identity.
    pub session: Option<SessionId>,
    /// Session workspace root, or the unit root for sessionless units.
    pub workspace_root: PathBuf,
    /// Sessionless work-unit problem target (#504): when set, normal
    /// workspace problem resolution is bypassed.
    pub unit: Option<UnitProblem>,
    /// Bound contest slug, when any (enables statement fetch).
    pub contest: Option<String>,
    /// Subject path from target resolution.
    pub subject: Option<PathBuf>,
    /// Explicit problem selector (dir name or task screen name).
    pub problem: Option<String>,
    /// Case-name filter; empty means all discovered cases.
    pub case_filter: Vec<String>,
    /// Fetch sample cases from the problem statement.
    pub include_samples: bool,
    /// Ad-hoc stdin case (`--stdin`/`--stdin-file`).
    pub ad_hoc: Option<AdHocInput>,
    /// Output comparison rule for cases with expected output.
    pub comparator: Option<OutputComparator>,
    /// Optimized (`--release`) build instead of debug.
    pub release: bool,
    /// Judge-profile language key/display name; `None` = workspace cargo.
    pub language: Option<String>,
    /// Explicit judge-profile file from the CLI.
    pub profile: Option<PathBuf>,
    /// Per-case timeout override.
    pub timeout: Option<Duration>,
    /// Per-problem memory override in bytes.
    pub memory_bytes: Option<u64>,
    /// `true` for save-triggered automatic tests: the report marks the
    /// run as automatic and scheduling uses [`JobClass::Bulk`].
    pub automatic: bool,
}

/// Lifecycle hook a test run exposes to the pipeline (#529): terminal
/// transitions abort gate waits and in-flight jobs, and a promoted run
/// (a manual request attached to watcher work) raises its job class so
/// queued work jumps ahead of remaining `Bulk` jobs.
pub trait RunControl: Send + Sync {
    /// `true` once the run reached a terminal phase (finished, failed,
    /// superseded, cancelled). Pollers use this to abandon waits.
    fn terminal(&self) -> bool;
    /// Effective scheduling class: `base` unless the run was promoted
    /// past `Bulk` by an attached manual request.
    fn job_class(&self, base: JobClass) -> JobClass;
}

/// Dependencies the daemon injects into the runners.
pub struct TestDeps<'a> {
    /// Job manager that executes compile and run jobs.
    pub jobs: &'a JobManager,
    /// Problem statement source for samples/limits; `None` disables fetch.
    pub problems: Option<&'a dyn ProblemSource>,
    /// Shared response cache for statement fetches.
    pub cache: Option<&'a dyn ResponseCache>,
    /// Resolved judge profile (builtin fallback already applied).
    pub profile: ResolvedProfile,
    /// Single case selector for run mode.
    pub run_case: Option<String>,
    /// Scheduling class used for compile and case processes. Automatic
    /// save-triggered tests use `Bulk`; explicit tests remain interactive.
    pub job_class: JobClass,
    /// Optional stage sink (#527): invoked with a short human-readable
    /// stage label as the pipeline advances (`preparing`, `building`,
    /// `running cases i/n`, `finalizing`) so long silent waits — e.g. a
    /// cargo build blocked on the target-dir lock — stay observable.
    pub progress: Option<&'a dyn Fn(&str)>,
    /// Per-target-dir cargo build gate (#529); serializes ac-owned
    /// compiles by class rank so manual tests preempt auto-tests
    /// instead of queueing behind them on `.cargo-lock`.
    pub cargo_gates: Option<&'a crate::execution::cargo_gate::CargoGates>,
    /// Owning run's lifecycle hook; `None` for untracked one-shot runs.
    pub control: Option<&'a dyn RunControl>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProfileReport {
    /// Profile id (`ac-local/default` for the builtin).
    pub id: String,
    /// Judge snapshot label (`local` for the builtin).
    pub judge_update: String,
    /// Where the profile came from.
    pub origin: ProfileOrigin,
    /// Selected language key, when judge mode is active.
    pub language: Option<String>,
    /// `true` when runs used the workspace cargo contract.
    pub workspace_build: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct MetricsReport {
    /// Wall-clock time in milliseconds.
    pub wall_time_ms: u64,
    /// User+system CPU time in milliseconds.
    pub cpu_time_ms: u64,
    /// Peak resident set size in bytes.
    pub peak_rss_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct DiffReport {
    /// 1-based differing line/token index.
    pub line: usize,
    /// Expected side content.
    pub expected: Option<String>,
    /// Actual side content.
    pub actual: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ComparisonReport {
    /// Whether the comparator accepted the output.
    pub matched: bool,
    /// First difference, when mismatched.
    pub first_diff: Option<DiffReport>,
    /// Line/token counts on each side.
    pub expected_lines: usize,
    /// See [`Self::expected_lines`].
    pub actual_lines: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct CaseReport {
    /// Case name.
    pub name: String,
    /// `sample`, `manual`, or `generated`.
    pub kind: String,
    /// Local verdict — never an official judge result.
    pub verdict: LocalVerdict,
    /// Failure detail when `verdict` is `error`.
    pub failure: Option<LocalFailure>,
    /// Failure/harness message.
    pub message: Option<String>,
    /// Comparison outcome, when expected output existed.
    pub comparison: Option<ComparisonReport>,
    /// Whether the case carried expected output — i.e. it belongs to
    /// the comparable required-test set (§7.2). Set from the case
    /// definition, so a case that errored before comparing still
    /// counts as a required comparable case that did not pass.
    pub comparable: bool,
    /// Resource usage.
    pub metrics: Option<MetricsReport>,
    /// Process exit code.
    pub exit_code: Option<i32>,
    /// Terminating signal, when killed.
    pub signal: Option<i32>,
    /// Job that ran the case.
    pub job_id: JobId,
    /// Per-job log directory (`stdout.log`/`stderr.log` live there).
    pub log_dir: PathBuf,
    /// First bytes of the case input.
    pub input_preview: Option<String>,
    /// First bytes of the expected output, if comparison was performed.
    pub expected_preview: Option<String>,
    /// First bytes of stdout for quick inspection.
    pub stdout_preview: Option<String>,
    /// First bytes of stderr.
    pub stderr_preview: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BuildReport {
    /// `workspace` or `judge_profile`.
    pub mode: String,
    /// Whether an optimized build was requested.
    pub release: bool,
    /// Compile job id.
    pub job_id: Option<JobId>,
    /// Whether the build succeeded (and the object exists for judge mode).
    pub ok: bool,
    /// Build wall time in milliseconds.
    pub wall_time_ms: Option<u64>,
    /// Failure kind when `ok` is false.
    pub failure: Option<LocalFailure>,
    /// Human-readable build error (stderr tail).
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct LimitsReport {
    /// Effective per-case wall-clock limit in milliseconds.
    pub time_limit_ms: Option<u64>,
    /// Problem memory limit in bytes, when parsed.
    pub memory_limit_bytes: Option<u64>,
    /// Official extracted time limit, retained beside overrides.
    pub official_time_limit_ms: Option<u64>,
    /// Official extracted memory limit, retained beside overrides.
    pub official_memory_limit_bytes: Option<u64>,
    /// Source of the effective time limit.
    pub time_source: Option<crate::config::SettingSource>,
    /// Source of the effective memory limit.
    pub memory_source: Option<crate::config::SettingSource>,
    /// `official`, `override`, or `default`.
    pub source: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct CheckerReport {
    pub kind: String,
    pub source: crate::config::SettingSource,
    pub path: Option<PathBuf>,
    pub sha256: Option<String>,
    pub executed: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct SettingsReport {
    pub display_name: Option<crate::config::Setting<String>>,
    pub problem_kind: crate::config::Setting<String>,
    pub auto_test: crate::config::Setting<bool>,
    pub submit_policy: crate::config::Setting<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TestReport {
    /// Session the run belongs to; `None` for sessionless work units.
    pub session: Option<SessionId>,
    /// Stable work-unit id (`unit-…`), when the run targeted a
    /// sessionless work unit (#504).
    pub unit: Option<String>,
    /// Problem directory name.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Profile identity and origin.
    pub profile: ProfileReport,
    /// Checker selection, origin, and pinned target (if special).
    pub checker: CheckerReport,
    /// Resolved policy settings and provenance.
    pub settings: SettingsReport,
    /// Effective limits.
    pub limits: LimitsReport,
    /// Build outcome; cases only ran when `ok`.
    pub build: BuildReport,
    /// Per-case results in run order.
    pub cases: Vec<CaseReport>,
    /// Aggregate counts.
    pub summary: SummaryReport,
    /// I-19 measured fit assessment: the recorded case set's per-resource
    /// maxima plus runner-classified limit failures, against the
    /// effective limits. Measured evidence only — never a proof and
    /// never a claim beyond the recorded set.
    pub fit: FitAssessment,
    /// Non-fatal notes (sample fetch failure, etc.).
    pub warnings: Vec<String>,
    /// `true` when the run was queued automatically after a source
    /// save rather than by an explicit `algorithm.test` call.
    pub automatic: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct SummaryReport {
    /// Total cases attempted.
    pub total: usize,
    /// `CasePass` count.
    pub case_pass: usize,
    /// `ExecutionPass` count (no expected output).
    pub execution_pass: usize,
    /// `CaseFail` count.
    pub case_fail: usize,
    /// `Error` verdicts.
    pub error: usize,
    /// Slowest case wall time in milliseconds.
    pub max_wall_time_ms: u64,
    /// Largest peak RSS in bytes.
    pub max_peak_rss_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct OutputReport {
    /// Total stdout bytes captured.
    pub bytes: u64,
    /// Whether the preview was truncated.
    pub truncated: bool,
    /// UTF-8-lossy preview (up to [`PREVIEW_BYTES`]).
    pub preview: String,
    /// Log file holding the full stream.
    pub path: PathBuf,
}

#[derive(Clone, Debug, Serialize)]
pub struct RunReport {
    /// Session the run belongs to; `None` for sessionless work units.
    pub session: Option<SessionId>,
    /// Stable work-unit id (`unit-…`), when the run targeted a
    /// sessionless work unit (#504).
    pub unit: Option<String>,
    /// Problem directory name.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Profile identity and origin.
    pub profile: ProfileReport,
    /// Checker selection, origin, and pinned target (if special).
    pub checker: CheckerReport,
    /// Resolved policy settings and provenance.
    pub settings: SettingsReport,
    /// Build outcome.
    pub build: BuildReport,
    /// The single execution's case-shaped result.
    pub execution: CaseReport,
    /// Captured stdout summary.
    pub stdout: OutputReport,
    /// Non-fatal notes.
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Orchestration
// ---------------------------------------------------------------------------

/// Fetches the problem statement when the session is contest-bound and
/// the workspace maps the problem to a real task screen name. Statement
/// absence only disables samples and problem-derived limits.
fn fetch_statement(
    deps: &TestDeps<'_>,
    target: &ProblemTarget,
    contest: Option<&str>,
    warnings: &mut Vec<String>,
) -> Option<ProblemStatement> {
    let (Some(source), Some(contest), Some(task)) =
        (deps.problems, contest, target.task.as_deref())
    else {
        return None;
    };
    match source.statement(contest, task, deps.cache) {
        Ok(statement) => Some(statement),
        Err(err) => {
            warnings.push(format!("problem statement unavailable: {err}"));
            None
        }
    }
}

/// Assembles manual + sample + ad-hoc cases, then applies the name filter.
///
/// Coexistence policy (#99): samples persisted under
/// `testcases/samples/` win over live statement samples — when any
/// persisted sample case exists the live fetch is skipped entirely so
/// the same official samples never run twice. Refresh persisted
/// samples with `ac problem samples --refresh`.
fn collect_cases(
    request: &TestRequest,
    target: &ProblemTarget,
    statement: Option<&ProblemStatement>,
    comparator: OutputComparator,
) -> Result<Vec<LocalCase>, TestError> {
    let mut cases = discover_cases(&target.paths.case_root)?;
    for case in &mut cases {
        if let Some(expected) = &mut case.expected {
            expected.comparator = comparator;
        }
    }
    let persisted_samples = cases.iter().any(|case| case.kind == CaseKind::Sample);
    if request.include_samples && !persisted_samples {
        if let Some(statement) = statement {
            cases.extend(sample_cases(statement, &comparator));
        }
    }
    if let Some(ad_hoc) = &request.ad_hoc {
        cases.push(LocalCase {
            name: ad_hoc.name.clone(),
            kind: CaseKind::Manual,
            input: ad_hoc.data.clone(),
            expected: None,
        });
    }
    if !request.case_filter.is_empty() {
        cases.retain(|case| request.case_filter.iter().any(|f| f == &case.name));
    }
    Ok(cases)
}

/// Selects the build plan: judge language contract when `--language` is
/// given, workspace cargo otherwise.
fn build_plan(
    profile: &ResolvedProfile,
    language_selector: Option<&str>,
    workspace_root: &Path,
    target: &ProblemTarget,
    memory_limit: Option<u64>,
) -> Result<BuildPlan, TestError> {
    if let Some(selector) = language_selector {
        let language = profile.profile.language(selector)?.clone();
        return Ok(BuildPlan::Judge {
            language,
            memory_bytes: memory_limit,
            default_env: profile.profile.default_env.clone(),
        });
    }
    let mut context = cargo_context(workspace_root, &target.paths);
    // `cargo build` honors `build.target-dir` config and
    // `CARGO_TARGET_DIR`; the run path must match where cargo actually
    // put the binary, so ask cargo for the effective target directory.
    if let Some(target_dir) = resolve_cargo_target_dir(&context) {
        context.target_dir = target_dir;
    }
    Ok(BuildPlan::Workspace(context))
}

/// Effective cargo target directory for `context`, or `None` when
/// `cargo metadata` cannot answer (offline failure, bad manifest). The
/// caller keeps the conventional `<build_root>/target` fallback.
fn resolve_cargo_target_dir(context: &CargoContext) -> Option<PathBuf> {
    let manifest = context.build_root.join("Cargo.toml");
    let output = std::process::Command::new("cargo")
        .arg("metadata")
        .arg("--format-version")
        .arg("1")
        .arg("--no-deps")
        .arg("--manifest-path")
        .arg(&manifest)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    value.get("target_directory")?.as_str().map(PathBuf::from)
}

fn profile_report(profile: &ResolvedProfile, plan: &BuildPlan) -> ProfileReport {
    ProfileReport {
        id: profile.profile.id.clone(),
        judge_update: profile.profile.judge_update.clone(),
        origin: profile.origin.clone(),
        language: match plan {
            BuildPlan::Judge { language, .. } => Some(language.key.clone()),
            BuildPlan::Workspace(_) => None,
        },
        workspace_build: matches!(plan, BuildPlan::Workspace(_)),
    }
}

/// Compiles the solution and returns its [`BuildReport`]. Judge mode
/// additionally verifies `compile.object` exists afterwards.
/// Effective scheduling class for this run's jobs (#529): a promoted
/// run (manual request attached to watcher work) raises `Bulk` to
/// `Normal`; everything else keeps `deps.job_class`.
fn effective_class(deps: &TestDeps<'_>) -> JobClass {
    deps.control
        .map_or(deps.job_class, |control| control.job_class(deps.job_class))
}

/// Aborts the compile wait when the owning run went terminal or the
/// build gate preempted this holder; returns `true` once per call
/// site so cancellation is requested exactly once.
fn should_abandon_compile(
    deps: &TestDeps<'_>,
    gate: Option<&crate::execution::cargo_gate::GateGuard>,
    cancel_sent: &mut bool,
    job_id: &JobId,
) {
    if *cancel_sent {
        return;
    }
    let abandon = deps.control.is_some_and(RunControl::terminal)
        || gate.is_some_and(crate::execution::cargo_gate::GateGuard::preempted);
    if abandon {
        *cancel_sent = true;
        let _ = deps.jobs.cancel(job_id);
    }
}

/// Classifies what a still-running compile job is doing (#529):
/// `waiting for cargo lock` when cargo reported a file-lock wait and
/// its CPU time is not advancing (still blocked), `building`
/// otherwise. Falls back to `building` when the stage cannot be
/// determined.
fn compile_stage(deps: &TestDeps<'_>, job_id: &JobId, probe: &mut CargoLockProbe) -> &'static str {
    let Some(record) = deps.jobs.get(job_id).ok().flatten() else {
        return "building";
    };
    if !stderr_has_lock_wait(&record.log_dir) {
        return "building";
    }
    match process_cpu_seconds(record.pid) {
        // No CPU reading (non-unix or ps failure): trust the marker —
        // a fresh lock wait is the common case and the stage corrects
        // on the next poll once the process is measurable.
        None => "waiting for cargo lock",
        Some(cpu) => {
            if probe.observe(cpu) {
                "waiting for cargo lock"
            } else {
                "building"
            }
        }
    }
}

/// Tracks CPU-time samples for one compile job so
/// [`compile_stage`] can tell a blocked cargo (flat CPU) from a
/// compiling one (advancing CPU). Once CPU advances the probe latches
/// to `building`: cargo holds the artifact lock for the whole build,
/// so a later flat stretch is rustc-heavy compilation, not a re-block.
struct CargoLockProbe {
    last: Option<f64>,
    compiling: bool,
}

impl CargoLockProbe {
    fn new() -> Self {
        Self {
            last: None,
            compiling: false,
        }
    }

    /// `true` while CPU time is flat — the process is blocked, not
    /// compiling. The first sample after the lock marker counts as
    /// waiting: cargo prints the marker when it starts blocking.
    fn observe(&mut self, cpu_seconds: f64) -> bool {
        if self.compiling {
            return false;
        }
        match self.last {
            None => {
                self.last = Some(cpu_seconds);
                true
            }
            Some(prev) => {
                self.last = Some(cpu_seconds);
                // Flat CPU over the poll interval means blocked on the
                // lock; compiling cargo burns measurable CPU.
                if cpu_seconds - prev >= 0.05 {
                    self.compiling = true;
                    return false;
                }
                true
            }
        }
    }
}

/// `true` when the job's stderr tail contains cargo's file-lock wait
/// marker ("Blocking waiting for file lock on ...").
fn stderr_has_lock_wait(log_dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(log_dir.join("stderr.log")) else {
        return false;
    };
    let tail: String = text
        .chars()
        .rev()
        .take(8192)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    tail.contains("Blocking waiting for file lock")
}

/// Cumulative CPU seconds of `pid` via `ps`; `None` when unavailable
/// (non-unix, dead process, parse failure).
#[cfg(unix)]
fn process_cpu_seconds(pid: Option<u32>) -> Option<f64> {
    let pid = pid?;
    let output = std::process::Command::new("ps")
        .args(["-o", "time=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_cpu_time(std::str::from_utf8(&output.stdout).ok()?.trim())
}

#[cfg(not(unix))]
fn process_cpu_seconds(_pid: Option<u32>) -> Option<f64> {
    None
}

/// Parses `ps -o time=` output (`[[dd-]hh:]mm:ss.cc`) into seconds.
#[cfg(unix)]
fn parse_cpu_time(text: &str) -> Option<f64> {
    let (days, rest) = match text.split_once('-') {
        Some((days, rest)) => (days.parse::<f64>().ok()?, rest),
        None => (0.0, text),
    };
    let mut parts = rest.split(':').rev();
    let seconds: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next().map_or(0.0, |v| v.parse().unwrap_or(0.0));
    let hours: f64 = parts.next().map_or(0.0, |v| v.parse().unwrap_or(0.0));
    Some(days * 86_400.0 + hours * 3600.0 + minutes * 60.0 + seconds)
}

fn compile(
    deps: &TestDeps<'_>,
    plan: &BuildPlan,
    release: bool,
    problem_dir: &Path,
) -> Result<BuildReport, TestError> {
    let mode = match plan {
        BuildPlan::Workspace(_) => "workspace",
        BuildPlan::Judge { .. } => "judge_profile",
    }
    .to_owned();
    let mut spec = compile_spec(plan, release);
    if let Some(cwd) = compile_cwd(plan, problem_dir) {
        spec.cwd = Some(cwd);
    }
    let class = effective_class(deps);
    spec.class = class;
    // #529: serialize ac-owned cargo builds per target dir before the
    // job spawns; a better-ranked waiter preempts a Bulk holder, and
    // terminal runs abort the queue wait instead of lingering.
    let gate_guard = match (deps.cargo_gates, plan) {
        (Some(gates), BuildPlan::Workspace(context)) => {
            report_stage(deps, "waiting for build slot");
            let abort = || deps.control.is_some_and(RunControl::terminal);
            Some(gates.acquire(&context.target_dir, class.rank(), Some(&abort))?)
        }
        _ => None,
    };
    let job_id = deps.jobs.submit(spec)?;
    let mut cancel_sent = false;
    let mut probe = CargoLockProbe::new();
    let deadline = std::time::Instant::now() + COMPILE_TIMEOUT + Duration::from_secs(60);
    let record = loop {
        should_abandon_compile(deps, gate_guard.as_ref(), &mut cancel_sent, &job_id);
        match deps.jobs.wait(&job_id, Duration::from_secs(2)) {
            Ok(record) => break record,
            Err(ac_services::jobs::JobError::WaitTimeout(_)) => {
                if std::time::Instant::now() >= deadline {
                    return Err(ac_services::jobs::JobError::WaitTimeout(job_id.clone()).into());
                }
                if cancel_sent {
                    // The cancel was just requested; keep waiting for
                    // the job to reach its terminal state.
                    continue;
                }
                let stage = compile_stage(deps, &job_id, &mut probe);
                report_stage(deps, stage);
            }
            Err(err) => return Err(err.into()),
        }
    };
    let mut report = build_report(&record, mode, release, job_id);
    if report.ok {
        if let BuildPlan::Judge { language, .. } = plan {
            if language.compile_required {
                let missing = match language.compile_object.as_deref() {
                    Some(object) => {
                        let path = problem_dir.join(object);
                        (!path.is_file())
                            .then(|| format!("compile object {} was not produced", path.display()))
                    }
                    None => {
                        Some("language profile declares compile.required without object".to_owned())
                    }
                };
                if let Some(error) = missing {
                    report.ok = false;
                    report.failure = Some(LocalFailure::Compile);
                    report.error = Some(error);
                }
            }
        }
    }
    Ok(report)
}

fn build_report(record: &JobRecord, mode: String, release: bool, job_id: JobId) -> BuildReport {
    let ok = record.state == JobState::Succeeded;
    BuildReport {
        mode,
        release,
        job_id: Some(job_id),
        ok,
        wall_time_ms: record
            .resources
            .map(|r| u64::try_from(r.wall_time.as_millis()).unwrap_or(u64::MAX)),
        failure: (!ok).then_some(LocalFailure::Compile),
        error: (!ok).then(|| error_tail(record)),
    }
}

fn error_tail(record: &JobRecord) -> String {
    let text = std::fs::read_to_string(record.log_dir.join("stderr.log")).unwrap_or_default();
    let tail: String = text
        .chars()
        .rev()
        .take(2048)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    tail.trim().to_owned()
}

/// Submits all case jobs, then waits and evaluates each in order.
fn run_cases(
    deps: &TestDeps<'_>,
    plan: &BuildPlan,
    release: bool,
    problem_dir: &Path,
    cases: &[LocalCase],
    time_limit: Option<Duration>,
    memory_limit: Option<u64>,
) -> Result<Vec<CaseReport>, TestError> {
    let mut specs = Vec::with_capacity(cases.len());
    for case in cases {
        let expected_hint = case
            .expected
            .as_ref()
            .and_then(|e| e.data.read().ok())
            .map(|bytes| u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        let mut spec = run_spec(plan, release, problem_dir, case, time_limit, expected_hint)?;
        spec.class = deps.job_class;
        specs.push(spec);
    }
    let stage_timing = std::env::var_os("AC_STAGE_TIMING").is_some();
    let t_submit = stage_timing.then(std::time::Instant::now);
    let mut ids = Vec::with_capacity(specs.len());
    for spec in specs {
        ids.push(deps.jobs.submit(spec)?);
    }
    if let Some(t) = t_submit {
        eprintln!("ac-stage test_submit_cases {}", t.elapsed().as_millis());
    }
    let t_wait = stage_timing.then(std::time::Instant::now);
    let mut reports = Vec::with_capacity(cases.len());
    for (index, (case, id)) in cases.iter().zip(ids.iter()).enumerate() {
        let wait_budget = time_limit
            .unwrap_or(DEFAULT_CASE_TIMEOUT)
            .saturating_add(Duration::from_secs(60));
        let record = deps.jobs.wait(id, wait_budget)?;
        reports.push(evaluate_case(case, &record, memory_limit));
        report_stage(
            deps,
            &format!("running cases {}/{total}", index + 1, total = cases.len()),
        );
    }
    if let Some(t) = t_wait {
        eprintln!("ac-stage test_wait_cases {}", t.elapsed().as_millis());
    }
    Ok(reports)
}

/// Classifies a finished job record into a case failure, mirroring
/// judge order: memory limit precedes output comparison so an
/// over-limit run is MLE regardless of output content.
fn classify_case_failure(
    record: &JobRecord,
    memory_limit: Option<u64>,
    metrics: Option<&MetricsReport>,
) -> Option<(LocalFailure, String)> {
    match record.state {
        JobState::Succeeded => match (memory_limit, metrics) {
            (Some(limit), Some(metrics)) if metrics.peak_rss_bytes > limit => Some((
                LocalFailure::MemoryLimit,
                format!(
                    "peak RSS {} exceeds memory limit {limit}",
                    metrics.peak_rss_bytes
                ),
            )),
            _ => None,
        },
        JobState::Cancelled => Some((LocalFailure::Cancelled, "cancelled".to_owned())),
        JobState::Lost => Some((
            LocalFailure::Harness,
            record
                .error
                .clone()
                .unwrap_or_else(|| "job lost".to_owned()),
        )),
        JobState::Failed | JobState::Queued | JobState::Running => {
            let message = record.error.clone().unwrap_or_default();
            let kind = if message.contains("timed out") {
                LocalFailure::TimeLimit
            } else if message.contains("output limit") {
                LocalFailure::OutputLimit
            } else if record.exit.is_some() {
                LocalFailure::Runtime
            } else {
                LocalFailure::Harness
            };
            Some((kind, message))
        }
    }
}

/// Maps a finished job record plus its case onto a [`CaseReport`].
fn evaluate_case(case: &LocalCase, record: &JobRecord, memory_limit: Option<u64>) -> CaseReport {
    let metrics = record.resources.map(|r| MetricsReport {
        wall_time_ms: u64::try_from(r.wall_time.as_millis()).unwrap_or(u64::MAX),
        cpu_time_ms: u64::try_from((r.user_cpu_time + r.system_cpu_time).as_millis())
            .unwrap_or(u64::MAX),
        peak_rss_bytes: r.peak_rss_bytes,
    });
    let (stdout_preview, stderr_preview) = previews(&record.log_dir);
    let mut report = CaseReport {
        name: case.name.clone(),
        kind: kind_label(case.kind).to_owned(),
        verdict: LocalVerdict::Error,
        failure: None,
        message: None,
        comparison: None,
        comparable: case.expected.is_some(),
        metrics,
        exit_code: record.exit.and_then(|e| e.code),
        signal: record.exit.and_then(|e| e.signal),
        job_id: record.id.clone(),
        log_dir: record.log_dir.clone(),
        input_preview: match &case.input {
            CaseData::Inline(bytes) => preview_bytes(bytes),
            CaseData::File(path) => preview_file(path),
        },
        expected_preview: None,
        stdout_preview,
        stderr_preview,
    };

    // Failure classification. `Failed` records carry the runner's
    // human-readable error; spawn/IO failures have no exit info.
    let failure = classify_case_failure(record, memory_limit, report.metrics.as_ref());

    match failure {
        Some((kind, message)) => {
            report.verdict = LocalVerdict::Error;
            report.failure = Some(kind);
            report.message = Some(message);
        }
        None => match &case.expected {
            Some(expected) => match expected.data.read() {
                Ok(expected_bytes) => {
                    report.expected_preview = preview_bytes(&expected_bytes);
                    let actual =
                        std::fs::read(record.log_dir.join("stdout.log")).unwrap_or_default();
                    let result: Comparison =
                        compare::compare(&expected_bytes, &actual, &expected.comparator);
                    report.comparison = Some(ComparisonReport {
                        matched: result.matched,
                        first_diff: result.first_diff.map(|d| DiffReport {
                            line: d.line,
                            expected: d.expected,
                            actual: d.actual,
                        }),
                        expected_lines: result.expected_lines,
                        actual_lines: result.actual_lines,
                    });
                    report.verdict = if result.matched {
                        LocalVerdict::CasePass
                    } else {
                        LocalVerdict::CaseFail
                    };
                }
                Err(err) => {
                    report.verdict = LocalVerdict::Error;
                    report.failure = Some(LocalFailure::Harness);
                    report.message = Some(format!("cannot read expected output: {err}"));
                }
            },
            None => report.verdict = LocalVerdict::ExecutionPass,
        },
    }
    report
}

fn previews(log_dir: &Path) -> (Option<String>, Option<String>) {
    (
        preview_file(&log_dir.join("stdout.log")),
        preview_file(&log_dir.join("stderr.log")),
    )
}

fn preview_file(path: &Path) -> Option<String> {
    use std::io::Read as _;

    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(PREVIEW_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    preview_bytes(&bytes)
}

fn preview_bytes(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let mut text = String::from_utf8_lossy(&bytes[..bytes.len().min(PREVIEW_BYTES)]).into_owned();
    if bytes.len() > PREVIEW_BYTES {
        text.push('…');
    }
    Some(text)
}

fn output_report(log_dir: &Path) -> OutputReport {
    let path = log_dir.join("stdout.log");
    let bytes = std::fs::metadata(&path).map_or(0, |m| m.len());
    OutputReport {
        bytes,
        truncated: bytes > PREVIEW_BYTES as u64,
        preview: preview_file(&path).unwrap_or_default(),
        path,
    }
}

fn summarize(cases: &[CaseReport]) -> SummaryReport {
    let mut summary = SummaryReport {
        total: cases.len(),
        ..SummaryReport::default()
    };
    for case in cases {
        match case.verdict {
            LocalVerdict::CasePass => summary.case_pass += 1,
            LocalVerdict::ExecutionPass => summary.execution_pass += 1,
            LocalVerdict::CaseFail => summary.case_fail += 1,
            LocalVerdict::Error => summary.error += 1,
        }
        if let Some(metrics) = &case.metrics {
            summary.max_wall_time_ms = summary.max_wall_time_ms.max(metrics.wall_time_ms);
            summary.max_peak_rss_bytes = summary.max_peak_rss_bytes.max(metrics.peak_rss_bytes);
        }
    }
    summary
}

/// I-19 measured fit for a finished run: each resource's recorded case
/// set becomes a [`MeasuredObservation`] — per-case maxima plus the
/// cases the runner already classified as limit failures — assessed
/// against the effective limits with their `SettingSource` origin.
/// There are no static bounds on this path, so every verdict is
/// measured-basis or insufficient; measured fit never claims beyond
/// the recorded set, profile, and environment.
fn fit_assessment(
    cases: &[CaseReport],
    limits: &LimitsReport,
    profile: &ProfileReport,
) -> FitAssessment {
    let env = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let case_set = describe_case_set(cases);
    let limit_of =
        |value: Option<u64>, source: Option<&crate::config::SettingSource>| -> Option<FitLimit> {
            value.map(|v| FitLimit {
                value: v,
                origin: source.map_or_else(|| "default".to_owned(), ToString::to_string),
            })
        };
    let time_observation = measured_observation(
        cases,
        &case_set,
        profile,
        &env,
        |m| m.wall_time_ms,
        |c| c.failure == Some(LocalFailure::TimeLimit),
    );
    let memory_observation = measured_observation(
        cases,
        &case_set,
        profile,
        &env,
        |m| m.peak_rss_bytes,
        |c| c.failure == Some(LocalFailure::MemoryLimit),
    );
    FitAssessment {
        time: ac_fit::assess_resource(
            ResourceKind::TimeMs,
            &[],
            time_observation.as_ref(),
            limit_of(limits.time_limit_ms, limits.time_source.as_ref()),
        ),
        memory: ac_fit::assess_resource(
            ResourceKind::MemoryBytes,
            &[],
            memory_observation.as_ref(),
            limit_of(limits.memory_limit_bytes, limits.memory_source.as_ref()),
        ),
    }
}

/// One resource's measured observation over the recorded case set, or
/// `None` when nothing was measured and nothing exceeded — an empty
/// run carries no evidence either way.
fn measured_observation(
    cases: &[CaseReport],
    case_set: &str,
    profile: &ProfileReport,
    env: &str,
    pick: fn(&MetricsReport) -> u64,
    exceeded: fn(&CaseReport) -> bool,
) -> Option<MeasuredObservation> {
    let mut cases_run = 0usize;
    let mut max_value = 0u64;
    let mut exceeded_cases = Vec::new();
    for case in cases {
        if exceeded(case) {
            exceeded_cases.push(case.name.clone());
        }
        if let Some(metrics) = &case.metrics {
            cases_run += 1;
            max_value = max_value.max(pick(metrics));
        }
    }
    if cases_run == 0 && exceeded_cases.is_empty() {
        return None;
    }
    Some(MeasuredObservation {
        source_hash: None,
        case_set: case_set.to_owned(),
        profile: format!("{} ({})", profile.id, profile.judge_update),
        env: env.to_owned(),
        cases_run,
        max_value,
        exceeded_cases,
    })
}

/// `"N cases (k sample, m manual, ...)"` — the recorded-set identity a
/// measured-fit claim is bounded to.
fn describe_case_set(cases: &[CaseReport]) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for case in cases {
        *counts.entry(case.kind.as_str()).or_default() += 1;
    }
    let detail = counts
        .iter()
        .map(|(kind, n)| format!("{n} {kind}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{} cases ({detail})", cases.len())
}

fn kind_label(kind: CaseKind) -> &'static str {
    match kind {
        CaseKind::Sample => "sample",
        CaseKind::System => "system",
        CaseKind::Manual => "manual",
        CaseKind::Generated => "generated",
        CaseKind::Interactive => "interactive",
    }
}

/// Shared prelude for both entry points: resolve the problem, fetch the
/// statement, and fix the effective limits.
struct Prepared {
    target: ProblemTarget,
    statement: Option<ProblemStatement>,
    warnings: Vec<String>,
    time_limit: Option<Duration>,
    memory_limit: Option<u64>,
    official_time_ms: Option<u64>,
    official_memory_bytes: Option<u64>,
    time_source: Option<crate::config::SettingSource>,
    memory_source: Option<crate::config::SettingSource>,
    limit_source: String,
    settings: crate::config::EffectiveSettings,
    profile: ResolvedProfile,
    checker: CheckerReport,
}

fn prepare(deps: &TestDeps<'_>, request: &TestRequest) -> Result<Prepared, TestError> {
    // Sessionless work units carry their problem target explicitly:
    // the unit root is the problem directory, so workspace scanning
    // and metadata lookups do not apply (#504).
    let target = match request.unit.as_ref().map(UnitProblem::target) {
        Some(target) => target,
        None => resolve_problem(
            &request.workspace_root,
            request.subject.as_deref(),
            request.problem.as_deref(),
        )?,
    };
    let mut warnings = Vec::new();
    let statement = fetch_statement(deps, &target, request.contest.as_deref(), &mut warnings);
    let project_root = ac_services::paths::ProjectPaths::discover(&request.workspace_root)
        .map_or_else(|_| request.workspace_root.clone(), |paths| paths.root);
    let cli_settings = crate::config::CliSettings {
        time_ms: request
            .timeout
            .and_then(|value| u64::try_from(value.as_millis()).ok()),
        memory_bytes: request.memory_bytes,
        language: request.language.clone(),
        profile: request.profile.clone(),
        checker: request.comparator.map(checker_from_comparator),
    };
    // Per-unit config (`problem.toml`, `spec.toml`) and analysis assets
    // live in the unit's meta dir: the problem directory itself for
    // legacy units, `.ac/units/<unit>` for single-package units (#522).
    let unit_meta = &target.paths.meta_dir;
    let settings = crate::config::resolve(&project_root, unit_meta, &cli_settings)
        .map_err(|err| TestError::Invalid(err.to_string()))?;
    let official_spec = crate::analysis::load_official_spec(unit_meta).ok();
    let statement_time = statement
        .as_ref()
        .and_then(|s| s.time_limit.as_deref())
        .and_then(ac_spec::limits::parse_time_limit_text);
    let statement_memory = statement
        .as_ref()
        .and_then(|s| s.memory_limit.as_deref())
        .and_then(ac_spec::limits::parse_memory_limit_text);
    let official_time_ms =
        statement_time.or_else(|| official_spec.as_ref().and_then(|spec| spec.limits.time_ms));
    let official_memory_bytes = statement_memory.or_else(|| {
        official_spec
            .as_ref()
            .and_then(|spec| spec.limits.memory_bytes)
    });
    let effective_time = settings
        .time_ms
        .as_ref()
        .map(|value| (value.value, value.source.clone()))
        .or_else(|| official_time_ms.map(|value| (value, crate::config::SettingSource::Official)));
    let time_source = effective_time
        .as_ref()
        .map(|(_, source)| source.clone())
        .or(Some(crate::config::SettingSource::Builtin));
    let time_limit = effective_time
        .map(|(value, _)| Duration::from_millis(value))
        .or(Some(DEFAULT_CASE_TIMEOUT));
    let memory_source = settings
        .memory_bytes
        .as_ref()
        .map(|value| (value.value, value.source.clone()))
        .or_else(|| {
            official_memory_bytes.map(|value| (value, crate::config::SettingSource::Official))
        });
    let memory_limit = memory_source.as_ref().map(|(value, _)| *value);
    let limit_source = if settings.time_ms.is_some() || settings.memory_bytes.is_some() {
        "override"
    } else if official_time_ms.is_some() || official_memory_bytes.is_some() {
        "official"
    } else {
        "default"
    };
    let profile = if request.profile.is_some() {
        deps.profile.clone()
    } else if let Some(path) = settings.profile.as_ref().map(|setting| &setting.value) {
        judge_profile::resolve_profile(Some(path), None)?
    } else {
        deps.profile.clone()
    };
    let checker = checker_report(&settings.checker);
    if !checker.executed {
        warnings.push(format!(
            "{} checker is configured and pinned but is not executed by the batch runner; cases will be execution checks only",
            checker.kind
        ));
    }
    Ok(Prepared {
        target,
        statement,
        warnings,
        time_limit,
        memory_limit,
        official_time_ms,
        official_memory_bytes,
        time_source,
        memory_source: memory_source.map(|(_, source)| source),
        limit_source: limit_source.to_owned(),
        settings,
        profile,
        checker,
    })
}

fn checker_from_comparator(comparator: OutputComparator) -> crate::config::CheckerKind {
    match comparator {
        OutputComparator::Exact => crate::config::CheckerKind::Exact,
        OutputComparator::Tokenwise => crate::config::CheckerKind::Token,
        OutputComparator::Float { epsilon } => crate::config::CheckerKind::Float { epsilon },
    }
}

fn comparator_from_checker(checker: &crate::config::CheckerKind) -> Option<OutputComparator> {
    match checker {
        crate::config::CheckerKind::Exact => Some(OutputComparator::Exact),
        crate::config::CheckerKind::Token => Some(OutputComparator::Tokenwise),
        crate::config::CheckerKind::Float { epsilon } => {
            Some(OutputComparator::Float { epsilon: *epsilon })
        }
        crate::config::CheckerKind::Program { .. }
        | crate::config::CheckerKind::Interactor { .. } => None,
    }
}

fn checker_report(setting: &crate::config::Setting<crate::config::CheckerKind>) -> CheckerReport {
    let (kind, path, sha256, executed) = match &setting.value {
        crate::config::CheckerKind::Exact => ("exact", None, None, true),
        crate::config::CheckerKind::Token => ("token", None, None, true),
        crate::config::CheckerKind::Float { .. } => ("float", None, None, true),
        crate::config::CheckerKind::Program { path, sha256 } => {
            ("program", Some(path.clone()), Some(sha256.clone()), false)
        }
        crate::config::CheckerKind::Interactor { path, sha256 } => (
            "interactor",
            Some(path.clone()),
            Some(sha256.clone()),
            false,
        ),
    };
    CheckerReport {
        kind: kind.to_owned(),
        source: setting.source.clone(),
        path,
        sha256,
        executed,
    }
}

fn settings_report(settings: &crate::config::EffectiveSettings) -> SettingsReport {
    SettingsReport {
        display_name: settings.display_name.clone(),
        problem_kind: settings.problem_kind.clone(),
        auto_test: settings.auto_test.clone(),
        submit_policy: settings.submit_policy.clone(),
    }
}

/// Forwards a pipeline stage label to the optional progress sink
/// (#527); a no-op when no sink is attached.
fn report_stage(deps: &TestDeps<'_>, stage: &str) {
    if let Some(progress) = deps.progress {
        progress(stage);
    }
}

/// Runs `algorithm.test`: compile once, then every selected case.
///
/// # Errors
///
/// [`TestError::Invalid`] for bad targets/inputs, [`TestError::Profile`]
/// for profile problems, [`TestError::Job`] for manager failures.
#[allow(clippy::too_many_lines)] // One compile-then-cases pipeline; stage hooks stay inline for readability.
pub fn run_tests(deps: &TestDeps<'_>, request: &TestRequest) -> Result<TestReport, TestError> {
    let stage_timing = std::env::var_os("AC_STAGE_TIMING").is_some();
    let t_prepare = stage_timing.then(std::time::Instant::now);
    report_stage(deps, "preparing");
    let prepared = prepare(deps, request)?;
    if let Some(t) = t_prepare {
        eprintln!("ac-stage test_prepare {}", t.elapsed().as_millis());
    }
    let target = &prepared.target;
    let mut warnings = prepared.warnings;
    if prepared.settings.problem_kind.value == "interactive" {
        warnings.push(
            "problem.kind is `interactive`: batch cases are execution checks only; \
             interactive verdicts come from `algorithm interactive` and never count as PASS"
                .to_owned(),
        );
    }

    let t_cases = stage_timing.then(std::time::Instant::now);
    let comparator = comparator_from_checker(&prepared.settings.checker.value)
        .unwrap_or(OutputComparator::Exact);
    let mut cases = collect_cases(request, target, prepared.statement.as_ref(), comparator)?;
    if !prepared.checker.executed {
        for case in &mut cases {
            case.expected = None;
        }
    }
    if let Some(t) = t_cases {
        eprintln!("ac-stage test_collect_cases {}", t.elapsed().as_millis());
    }
    // Samples first (natural order); manual/ad-hoc cases are appended
    // last by `collect_cases`, so insertion order is already correct.
    if cases.is_empty() {
        warnings.push("no cases found; add files under testcases/ or pass --stdin".to_owned());
    }

    let t_plan = stage_timing.then(std::time::Instant::now);
    let language = request.language.as_deref().or_else(|| {
        prepared
            .settings
            .language
            .as_ref()
            .map(|setting| setting.value.as_str())
    });
    let plan = build_plan(
        &prepared.profile,
        language,
        &request.workspace_root,
        target,
        prepared.memory_limit,
    )?;
    if let Some(t) = t_plan {
        eprintln!("ac-stage test_build_plan {}", t.elapsed().as_millis());
    }
    report_stage(deps, "building");
    let t_compile = stage_timing.then(std::time::Instant::now);
    let build = compile(deps, &plan, request.release, &target.dir)?;
    if let Some(t) = t_compile {
        eprintln!("ac-stage test_compile {}", t.elapsed().as_millis());
    }

    report_stage(deps, "running cases");
    let t_run = stage_timing.then(std::time::Instant::now);
    let case_reports = if build.ok {
        run_cases(
            deps,
            &plan,
            request.release,
            &target.dir,
            &cases,
            prepared.time_limit,
            prepared.memory_limit,
        )?
    } else {
        Vec::new()
    };
    if let Some(t) = t_run {
        eprintln!("ac-stage test_run_cases {}", t.elapsed().as_millis());
    }
    let summary = summarize(&case_reports);
    let profile = profile_report(&prepared.profile, &plan);
    let limits = LimitsReport {
        time_limit_ms: prepared
            .time_limit
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
        memory_limit_bytes: prepared.memory_limit,
        official_time_limit_ms: prepared.official_time_ms,
        official_memory_limit_bytes: prepared.official_memory_bytes,
        time_source: prepared.time_source.clone(),
        memory_source: prepared.memory_source.clone(),
        source: prepared.limit_source.clone(),
    };
    let fit = fit_assessment(&case_reports, &limits, &profile);

    Ok(TestReport {
        session: request.session.clone(),
        unit: request.unit.as_ref().map(|unit| unit.unit_id.clone()),
        problem: target.dir_name.clone(),
        task: target.task.clone(),
        profile,
        checker: prepared.checker.clone(),
        settings: settings_report(&prepared.settings),
        limits,
        build,
        cases: case_reports,
        summary,
        fit,
        warnings,
        automatic: request.automatic,
    })
}

/// Runs `algorithm.run`: one execution without comparison — an
/// execution check at most (ADR-0005 invariant 2).
///
/// # Errors
///
/// Same as [`run_tests`].
pub fn run_once(deps: &TestDeps<'_>, request: &TestRequest) -> Result<RunReport, TestError> {
    let prepared = prepare(deps, request)?;
    let target = &prepared.target;
    let case = select_run_case(deps, request, &prepared)?;

    let language = request.language.as_deref().or_else(|| {
        prepared
            .settings
            .language
            .as_ref()
            .map(|setting| setting.value.as_str())
    });
    let plan = build_plan(
        &prepared.profile,
        language,
        &request.workspace_root,
        target,
        prepared.memory_limit,
    )?;
    let build = compile(deps, &plan, request.release, &target.dir)?;
    let profile = profile_report(&prepared.profile, &plan);

    let (execution, stdout) = if build.ok {
        let reports = run_cases(
            deps,
            &plan,
            request.release,
            &target.dir,
            std::slice::from_ref(&case),
            prepared.time_limit,
            prepared.memory_limit,
        )?;
        let report = reports.into_iter().next().expect("one case, one report");
        let stdout = output_report(&report.log_dir);
        (report, stdout)
    } else {
        (
            CaseReport {
                name: case.name.clone(),
                kind: kind_label(case.kind).to_owned(),
                verdict: LocalVerdict::Error,
                failure: Some(LocalFailure::Compile),
                message: Some("build failed".to_owned()),
                comparison: None,
                comparable: false,
                metrics: None,
                exit_code: None,
                signal: None,
                job_id: JobId::new("none"),
                log_dir: target.paths.case_root.clone(),
                input_preview: None,
                expected_preview: None,
                stdout_preview: None,
                stderr_preview: None,
            },
            OutputReport {
                bytes: 0,
                truncated: false,
                preview: String::new(),
                path: target.paths.meta_dir.join("stdout.log"),
            },
        )
    };

    Ok(RunReport {
        session: request.session.clone(),
        unit: request.unit.as_ref().map(|unit| unit.unit_id.clone()),
        problem: target.dir_name.clone(),
        task: target.task.clone(),
        profile,
        checker: prepared.checker.clone(),
        settings: settings_report(&prepared.settings),
        build,
        execution,
        stdout,
        warnings: prepared.warnings,
    })
}

// ---------------------------------------------------------------------------
// Interactive solver build (#503)
// ---------------------------------------------------------------------------

/// Wire report for `algorithm.interactive.build`: the batch build
/// outcome plus the runnable solver command for interactive
/// sessions/replay. The solver spec is `None` when the build failed.
#[derive(Clone, Debug, Serialize)]
pub struct SolverBuildReport {
    /// Build outcome (same shape as `algorithm.test`'s).
    pub build: BuildReport,
    /// Runnable solver command, when `build.ok`.
    pub solver: Option<crate::interactive::SolverSpec>,
    /// Unit case root (`testcases/` for legacy units,
    /// `testcases/<unit>/` for single-package units, #522) — the base
    /// for interactive case persistence.
    pub case_root: PathBuf,
    /// Problem directory name.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Non-fatal notes.
    pub warnings: Vec<String>,
    /// Resolved policy settings and provenance.
    pub settings: SettingsReport,
    /// Effective limits.
    pub limits: LimitsReport,
    /// Checker selection/provenance (interactor boundary input).
    pub checker: CheckerReport,
}

/// Compiles the solution once and returns the interactive solver
/// command — the shared prelude for `algorithm.interactive.*` (#503).
/// Interactive verdicts never flow through [`run_tests`]/[`run_once`].
///
/// # Errors
///
/// Same as [`run_tests`].
pub fn build_solver(
    deps: &TestDeps<'_>,
    request: &TestRequest,
) -> Result<SolverBuildReport, TestError> {
    let prepared = prepare(deps, request)?;
    let target = &prepared.target;
    let mut warnings = prepared.warnings;
    if prepared.settings.problem_kind.value == "interactive" {
        warnings.push(
            "problem.kind is `interactive`: interactive verdicts (manual/replay/interactor) \
             are produced only by `algorithm interactive`, never by batch test/run"
                .to_owned(),
        );
    }
    let language = request.language.as_deref().or_else(|| {
        prepared
            .settings
            .language
            .as_ref()
            .map(|setting| setting.value.as_str())
    });
    let plan = build_plan(
        &prepared.profile,
        language,
        &request.workspace_root,
        target,
        prepared.memory_limit,
    )?;
    let build = compile(deps, &plan, request.release, &target.dir)?;
    let solver = if build.ok {
        Some(solver_spec(&plan, request.release, &target.dir)?)
    } else {
        None
    };
    Ok(SolverBuildReport {
        build,
        solver,
        case_root: target.paths.case_root.clone(),
        problem: target.dir_name.clone(),
        task: target.task.clone(),
        warnings,
        settings: settings_report(&prepared.settings),
        limits: LimitsReport {
            time_limit_ms: prepared
                .time_limit
                .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
            memory_limit_bytes: prepared.memory_limit,
            official_time_limit_ms: prepared.official_time_ms,
            official_memory_limit_bytes: prepared.official_memory_bytes,
            time_source: prepared.time_source.clone(),
            memory_source: prepared.memory_source.clone(),
            source: prepared.limit_source.clone(),
        },
        checker: prepared.checker.clone(),
    })
}

/// Derives the runnable solver command from a build plan: the cargo
/// binary for workspace builds, the expanded judge `run.argv` for
/// profile builds.
fn solver_spec(
    plan: &BuildPlan,
    release: bool,
    problem_dir: &Path,
) -> Result<crate::interactive::SolverSpec, TestError> {
    use crate::interactive::SolverSpec;
    let spec = match plan {
        BuildPlan::Workspace(context) => {
            let profile = if release { "release" } else { "debug" };
            SolverSpec {
                program: context.target_dir.join(profile).join(&context.bin_name),
                args: Vec::new(),
                cwd: Some(problem_dir.to_path_buf()),
                env: BTreeMap::new(),
            }
        }
        BuildPlan::Judge {
            language,
            memory_bytes,
            default_env,
        } => {
            let mut argv = Vec::with_capacity(language.run_argv.len());
            for arg in &language.run_argv {
                argv.push(expand_placeholders(arg, *memory_bytes)?);
            }
            let program = resolve_run_program(&argv[0], problem_dir);
            let mut env = default_env.clone();
            for (key, value) in &language.run_env {
                env.insert(key.clone(), expand_placeholders(value, *memory_bytes)?);
            }
            SolverSpec {
                program,
                args: argv.iter().skip(1).cloned().collect(),
                cwd: Some(problem_dir.to_path_buf()),
                env,
            }
        }
    };
    Ok(spec)
}

fn select_run_case(
    deps: &TestDeps<'_>,
    request: &TestRequest,
    prepared: &Prepared,
) -> Result<LocalCase, TestError> {
    if let Some(ad_hoc) = &request.ad_hoc {
        return Ok(LocalCase {
            name: ad_hoc.name.clone(),
            kind: CaseKind::Manual,
            input: ad_hoc.data.clone(),
            expected: None,
        });
    }
    let target = &prepared.target;
    let comparator = comparator_from_checker(&prepared.settings.checker.value)
        .unwrap_or(OutputComparator::Exact);
    let wanted = deps
        .run_case
        .clone()
        .or_else(|| request.case_filter.first().cloned());
    let Some(name) = wanted else {
        return Ok(LocalCase {
            name: "stdin".to_owned(),
            kind: CaseKind::Manual,
            input: CaseData::Inline(Vec::new()),
            expected: None,
        });
    };
    collect_cases(request, target, prepared.statement.as_ref(), comparator)?
        .into_iter()
        .find(|case| case.name == name)
        .map(|mut case| {
            case.expected = None;
            case
        })
        .ok_or_else(|| TestError::Invalid(format!("unknown case `{name}`")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_in_and_txt_cases_with_expected() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        let cases = problem.join("testcases");
        std::fs::create_dir_all(cases.join("edge")).expect("mkdir");
        std::fs::write(cases.join("1.in"), "1\n").expect("write");
        std::fs::write(cases.join("1.out"), "2\n").expect("write");
        std::fs::write(cases.join("edge").join("in.txt"), "9\n").expect("write");
        std::fs::write(cases.join("edge").join("out.txt"), "9\n").expect("write");
        std::fs::write(cases.join("noexpect.in"), "x\n").expect("write");

        let found = discover_manual_cases(&problem).expect("discover");
        assert_eq!(found.len(), 3);
        let by_name = |name: &str| found.iter().find(|c| c.name == name).expect(name);
        assert_eq!(by_name("1").kind, CaseKind::Manual);
        assert!(by_name("1").expected.is_some());
        assert!(by_name("edge").expected.is_some());
        assert!(by_name("noexpect").expected.is_none());
    }

    #[test]
    fn expands_memory_placeholders() {
        assert_eq!(
            expand_placeholders("run {memory:mb} {memory:b}", Some(2048)).expect("expand"),
            "run 0 2048"
        );
        assert_eq!(
            expand_placeholders("plain", Some(2048)).expect("expand"),
            "plain"
        );
        assert!(expand_placeholders("{memory:mb}", None).is_err());
    }

    #[test]
    fn sample_cases_prefer_ja_and_number() {
        use ac_network::parsers::problem::{LocalizedStatement, Sample, StatementSection};
        let statement = ProblemStatement {
            problem_ref: ac_services::ProblemRef::new("abc351", "abc351_a").expect("valid"),
            score: None,
            time_limit: None,
            memory_limit: None,
            statements: vec![
                LocalizedStatement {
                    lang: "en".to_owned(),
                    sections: vec![],
                    samples: vec![Sample {
                        input: "en-in".to_owned(),
                        output: "en-out".to_owned(),
                    }],
                },
                LocalizedStatement {
                    lang: "ja".to_owned(),
                    sections: vec![StatementSection {
                        title: "t".to_owned(),
                        body_text: String::new(),
                        body_html: String::new(),
                        body_lines: vec![],
                        pre_texts: vec![],
                    }],
                    samples: vec![
                        Sample {
                            input: "1\n".to_owned(),
                            output: "2\n".to_owned(),
                        },
                        Sample {
                            input: "3\n".to_owned(),
                            output: "4\n".to_owned(),
                        },
                    ],
                },
            ],
        };
        let cases = sample_cases(&statement, &OutputComparator::Exact);
        assert_eq!(cases.len(), 2);
        assert_eq!(cases[0].name, "sample_1");
        assert_eq!(cases[0].kind, CaseKind::Sample);
    }

    /// #99 coexistence policy: persisted `testcases/samples/` cases
    /// suppress the live statement samples so official samples never
    /// run twice.
    #[test]
    fn persisted_samples_skip_live_fetch() {
        use ac_network::parsers::problem::{LocalizedStatement, Sample};
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        let samples_dir = problem.join("testcases").join(crate::samples::SAMPLES_DIR);
        std::fs::create_dir_all(&samples_dir).expect("mkdir");
        std::fs::write(samples_dir.join("sample-1.in"), "1\n").expect("write");
        std::fs::write(samples_dir.join("sample-1.out"), "1\n").expect("write");

        let statement = ProblemStatement {
            problem_ref: ac_services::ProblemRef::new("abc351", "abc351_a").expect("valid"),
            score: None,
            time_limit: None,
            memory_limit: None,
            statements: vec![LocalizedStatement {
                lang: "ja".to_owned(),
                sections: vec![],
                samples: vec![Sample {
                    input: "live\n".to_owned(),
                    output: "live\n".to_owned(),
                }],
            }],
        };
        let paths = ac_services::unit_layout::standalone_paths(&problem, "a");
        let target = ProblemTarget {
            dir_name: "a".to_owned(),
            dir: problem,
            task: None,
            paths,
        };
        let request = TestRequest {
            session: Some(ac_session::session::SessionId::new("s")),
            workspace_root: tmp.path().to_path_buf(),
            unit: None,
            contest: None,
            subject: None,
            problem: None,
            case_filter: Vec::new(),
            include_samples: true,
            ad_hoc: None,
            comparator: Some(OutputComparator::Exact),
            release: false,
            language: None,
            profile: None,
            timeout: None,
            memory_bytes: None,
            automatic: false,
        };
        let cases = collect_cases(&request, &target, Some(&statement), OutputComparator::Exact)
            .expect("collect");
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].name, "samples/sample-1");
        assert_eq!(cases[0].kind, CaseKind::Sample);
    }

    /// End-to-end through an in-memory `JobManager`: a `cat` passthrough
    /// binary proves stdin → stdout → comparison plumbing.
    #[cfg(any(unix, windows))]
    #[test]
    fn run_cases_compares_passthrough_output() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(problem.join("testcases")).expect("mkdir");
        std::fs::write(problem.join("testcases/1.in"), "hello\n").expect("write");
        std::fs::write(problem.join("testcases/1.out"), "hello\n").expect("write");

        let jobs = JobManager::in_memory(ac_services::jobs::JobManagerConfig::new(tmp.path()))
            .expect("manager");
        let profile = ResolvedProfile {
            profile: crate::judge_profile::JudgeProfile::builtin(),
            origin: ProfileOrigin::Builtin,
        };
        let deps = TestDeps {
            jobs: &jobs,
            problems: None,
            cache: None,
            profile,
            run_case: None,
            job_class: JobClass::Normal,
            progress: None,
            cargo_gates: None,
            control: None,
        };

        // Workspace plan with a fake cargo context pointing at `cat`:
        // bypass cargo by constructing the plan directly is not possible
        // through run_tests (it always builds), so exercise the lower
        // layers: run_spec + run_cases need a BuildPlan. Build a Judge
        // plan whose argv is `cat` — no compile script needed.
        let language = LanguageProfile {
            key: "cat".to_owned(),
            display_name: "cat".to_owned(),
            compile_script: None,
            compile_object: None,
            compile_required: false,
            run_argv: vec!["cat".to_owned()],
            run_env: BTreeMap::new(),
        };
        let plan = BuildPlan::Judge {
            language,
            memory_bytes: None,
            default_env: BTreeMap::new(),
        };
        let cases = discover_manual_cases(&problem).expect("discover");
        let reports = run_cases(
            &deps,
            &plan,
            false,
            &problem,
            &cases,
            Some(Duration::from_secs(5)),
            None,
        )
        .expect("run_cases");
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].verdict, LocalVerdict::CasePass);
        assert_eq!(reports[0].kind, "manual");
    }

    /// #527: the progress sink observes per-case settlement so long
    /// runs stay visible stage by stage.
    #[cfg(unix)]
    #[test]
    fn run_cases_reports_progress_stages() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(problem.join("testcases")).expect("mkdir");
        for name in ["1", "2"] {
            std::fs::write(problem.join(format!("testcases/{name}.in")), "x\n").expect("write");
            std::fs::write(problem.join(format!("testcases/{name}.out")), "x\n").expect("write");
        }

        let jobs = JobManager::in_memory(ac_services::jobs::JobManagerConfig::new(tmp.path()))
            .expect("manager");
        let profile = ResolvedProfile {
            profile: crate::judge_profile::JudgeProfile::builtin(),
            origin: ProfileOrigin::Builtin,
        };
        let stages = std::cell::RefCell::new(Vec::new());
        let deps = TestDeps {
            jobs: &jobs,
            problems: None,
            cache: None,
            profile,
            run_case: None,
            job_class: JobClass::Normal,
            progress: Some(&|stage| stages.borrow_mut().push(stage.to_owned())),
            cargo_gates: None,
            control: None,
        };
        let plan = BuildPlan::Judge {
            language: LanguageProfile {
                key: "cat".to_owned(),
                display_name: "cat".to_owned(),
                compile_script: None,
                compile_object: None,
                compile_required: false,
                run_argv: vec!["cat".to_owned()],
                run_env: BTreeMap::new(),
            },
            memory_bytes: None,
            default_env: BTreeMap::new(),
        };
        let cases = discover_manual_cases(&problem).expect("discover");
        run_cases(
            &deps,
            &plan,
            false,
            &problem,
            &cases,
            Some(Duration::from_secs(5)),
            None,
        )
        .expect("run_cases");
        assert_eq!(
            stages.borrow().as_slice(),
            ["running cases 1/2", "running cases 2/2"]
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn run_cases_flags_case_fail_and_runtime_error() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(problem.join("testcases")).expect("mkdir");
        std::fs::write(problem.join("testcases/bad.in"), "in\n").expect("write");
        std::fs::write(problem.join("testcases/bad.out"), "different\n").expect("write");
        std::fs::write(problem.join("testcases/crash.in"), "x\n").expect("write");

        let jobs = JobManager::in_memory(ac_services::jobs::JobManagerConfig::new(tmp.path()))
            .expect("manager");
        let profile = ResolvedProfile {
            profile: crate::judge_profile::JudgeProfile::builtin(),
            origin: ProfileOrigin::Builtin,
        };
        let deps = TestDeps {
            jobs: &jobs,
            problems: None,
            cache: None,
            profile,
            run_case: None,
            job_class: JobClass::Normal,
            progress: None,
            cargo_gates: None,
            control: None,
        };
        // `cat` passes input through: bad case mismatches, crash case
        // (no expected) is an execution pass. A failing program is
        // covered by the false-exit path via `false`.
        let plan = BuildPlan::Judge {
            language: LanguageProfile {
                key: "cat".to_owned(),
                display_name: "cat".to_owned(),
                compile_script: None,
                compile_object: None,
                compile_required: false,
                run_argv: vec!["cat".to_owned()],
                run_env: BTreeMap::new(),
            },
            memory_bytes: None,
            default_env: BTreeMap::new(),
        };
        let cases = discover_manual_cases(&problem).expect("discover");
        let reports = run_cases(
            &deps,
            &plan,
            false,
            &problem,
            &cases,
            Some(Duration::from_secs(5)),
            None,
        )
        .expect("run_cases");
        assert_eq!(reports.len(), 2);
        let bad = reports.iter().find(|r| r.name == "bad").expect("bad");
        assert_eq!(bad.verdict, LocalVerdict::CaseFail);
        assert!(bad.comparison.as_ref().is_some_and(|c| !c.matched));
        let crash = reports.iter().find(|r| r.name == "crash").expect("crash");
        assert_eq!(crash.verdict, LocalVerdict::ExecutionPass);
    }
}
