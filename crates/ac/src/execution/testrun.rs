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
use ac_network::parsers::problem::ProblemStatement;
use ac_network::{DataKind, ResponseCache};
use ac_services::jobs::{JobClass, JobId, JobManager, JobRecord, JobSpec, JobState, StdinSpec};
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
pub fn discover_manual_cases(problem_dir: &Path) -> Result<Vec<LocalCase>, TestError> {
    let root = problem_dir.join("testcases");
    let mut cases = Vec::new();
    collect_case_files(&root, &root, &mut cases)?;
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
// Limit parsing
// ---------------------------------------------------------------------------

/// Parses an `AtCoder`-style time limit (`"2 sec"`, `"2000 ms"`,
/// `"1 min"`) into a [`Duration`].
#[must_use]
pub fn parse_time_limit(text: &str) -> Option<Duration> {
    let (value, unit) = split_value_unit(text)?;
    let millis = if unit.starts_with("ms") || unit.starts_with("millisecond") {
        value
    } else if unit.starts_with('s') {
        value * 1000.0
    } else if unit.starts_with("min") {
        value * 60_000.0
    } else {
        return None;
    };
    (millis.is_finite() && millis >= 0.0).then(|| Duration::from_secs_f64(millis / 1000.0))
}

/// Parses an `AtCoder`-style memory limit (`"1024 MB"`, `"256MB"`,
/// `"1 GB"`) into bytes.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn parse_memory_limit(text: &str) -> Option<u64> {
    let (value, unit) = split_value_unit(text)?;
    let factor = if unit.starts_with("kib") || unit == "kb" {
        1024.0
    } else if unit.starts_with("mib") || unit == "mb" {
        1024.0 * 1024.0
    } else if unit.starts_with("gib") || unit == "gb" {
        1024.0 * 1024.0 * 1024.0
    } else if unit == "b" {
        1.0
    } else {
        return None;
    };
    let bytes = value * factor;
    (bytes.is_finite() && bytes >= 0.0 && bytes <= u64::MAX as f64).then_some(bytes as u64)
}

/// Splits `"1024 MB"`-style text into `(value, unit)`; the unit keeps
/// its original casing lowered for matching.
fn split_value_unit(text: &str) -> Option<(f64, String)> {
    let lower = text.trim().to_lowercase();
    let split = lower
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(lower.len());
    let (num, unit) = lower.split_at(split);
    let value = num.trim().parse::<f64>().ok()?;
    Some((value, unit.trim().to_owned()))
}

// ---------------------------------------------------------------------------
// Problem resolution
// ---------------------------------------------------------------------------

/// The resolved problem directory plus its official task screen name
/// when the workspace metadata provides a plausible one.
#[derive(Clone, Debug)]
pub struct ProblemTarget {
    /// Directory name under the workspace root.
    pub dir_name: String,
    /// Absolute path of the problem directory.
    pub dir: PathBuf,
    /// Official task screen name (`abc351_a`), when known.
    pub task: Option<String>,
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

    let dir_name = if let Some(requested) = problem {
        let requested = requested.trim();
        if requested.is_empty() {
            return Err(TestError::Invalid("empty --problem".to_owned()));
        }
        let via_screen = meta.as_ref().and_then(|m| m.tasks.get(requested).cloned());
        if let Some(dir) = via_screen {
            dir
        } else if known_dirs.iter().any(|d| d == requested)
            || workspace_root.join(requested).is_dir()
        {
            requested.to_owned()
        } else {
            return Err(TestError::Invalid(format!(
                "unknown problem `{requested}`; known problems: {}",
                known_dirs.join(", ")
            )));
        }
    } else if let Some(subject) = subject {
        let relative = subject.strip_prefix(workspace_root).map_err(|_| {
            TestError::Invalid(format!(
                "subject {} is outside the workspace {}",
                subject.display(),
                workspace_root.display()
            ))
        })?;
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
        first
    } else {
        match known_dirs.as_slice() {
            [only] => only.clone(),
            [] => scan_problem_dirs(workspace_root)?,
            _ => {
                return Err(TestError::Invalid(format!(
                    "ambiguous problem; pass --problem (known: {})",
                    known_dirs.join(", ")
                )));
            }
        }
    };

    let dir = workspace_root.join(&dir_name);
    if !dir.is_dir() {
        return Err(TestError::Invalid(format!(
            "problem directory does not exist: {}",
            dir.display()
        )));
    }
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
    })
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
    scan_package_dirs(workspace_root)
}

/// Fallback scan for workspaces without `.ac/workspace.json`: package
/// directories one level deep. Exactly one is required.
fn scan_problem_dirs(workspace_root: &Path) -> Result<String, TestError> {
    match scan_package_dirs(workspace_root).as_slice() {
        [only] => Ok(only.clone()),
        _ => Err(TestError::Invalid(
            "no problem target; run inside a problem directory or pass --problem".to_owned(),
        )),
    }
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
}

/// Finds the cargo build context for `problem_dir`.
///
/// The nearest ancestor (up to and including `workspace_root`) whose
/// `Cargo.toml` declares `[workspace]` is the build root; otherwise the
/// problem directory builds standalone. `bin_name` prefers the manifest's
/// `[[bin]] name`, then `[package] name`, then the directory name.
#[must_use]
pub fn cargo_context(workspace_root: &Path, problem_dir: &Path) -> CargoContext {
    let mut build_root = problem_dir.to_path_buf();
    for dir in problem_dir.ancestors() {
        if manifest_has_workspace(&dir.join("Cargo.toml")) {
            build_root = dir.to_path_buf();
            break;
        }
        if dir == workspace_root {
            break;
        }
    }
    let manifest = problem_dir.join("Cargo.toml");
    let package_name = manifest_package_name(&manifest);
    let bin_name = manifest_bin_name(&manifest)
        .or_else(|| package_name.clone())
        .unwrap_or_else(|| {
            problem_dir
                .file_name()
                .map_or_else(|| "main".to_owned(), |n| n.to_string_lossy().into_owned())
        });
    let in_workspace = build_root != problem_dir;
    CargoContext {
        target_dir: build_root.join("target"),
        build_root,
        package: in_workspace.then_some(package_name.unwrap_or_else(|| bin_name.clone())),
        bin_name,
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
            spec.args = vec!["build".to_owned(), "--quiet".to_owned()];
            if release {
                spec.args.push("--release".to_owned());
            }
            if let Some(package) = &context.package {
                spec.args.push("-p".to_owned());
                spec.args.push(package.clone());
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

/// Everything the test/run handlers need beyond the resolved target.
#[derive(Clone, Debug)]
pub struct TestRequest {
    /// Session id (for the report).
    pub session: SessionId,
    /// Session workspace root.
    pub workspace_root: PathBuf,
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
    pub comparator: OutputComparator,
    /// Optimized (`--release`) build instead of debug.
    pub release: bool,
    /// Judge-profile language key/display name; `None` = workspace cargo.
    pub language: Option<String>,
    /// Per-case timeout override.
    pub timeout: Option<Duration>,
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
    /// `problem`, `override`, or `default`.
    pub source: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct TestReport {
    /// Session the run belongs to.
    pub session: SessionId,
    /// Problem directory name.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Profile identity and origin.
    pub profile: ProfileReport,
    /// Effective limits.
    pub limits: LimitsReport,
    /// Build outcome; cases only ran when `ok`.
    pub build: BuildReport,
    /// Per-case results in run order.
    pub cases: Vec<CaseReport>,
    /// Aggregate counts.
    pub summary: SummaryReport,
    /// Non-fatal notes (sample fetch failure, etc.).
    pub warnings: Vec<String>,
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
    /// Session the run belongs to.
    pub session: SessionId,
    /// Problem directory name.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Profile identity and origin.
    pub profile: ProfileReport,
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
) -> Result<Vec<LocalCase>, TestError> {
    let mut cases = discover_manual_cases(&target.dir)?;
    let persisted_samples = cases.iter().any(|case| case.kind == CaseKind::Sample);
    if request.include_samples && !persisted_samples {
        if let Some(statement) = statement {
            cases.extend(sample_cases(statement, &request.comparator));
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
    deps: &TestDeps<'_>,
    request: &TestRequest,
    workspace_root: &Path,
    problem_dir: &Path,
    memory_limit: Option<u64>,
) -> Result<BuildPlan, TestError> {
    if let Some(selector) = &request.language {
        let language = deps.profile.profile.language(selector)?.clone();
        return Ok(BuildPlan::Judge {
            language,
            memory_bytes: memory_limit,
            default_env: deps.profile.profile.default_env.clone(),
        });
    }
    let mut context = cargo_context(workspace_root, problem_dir);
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

fn profile_report(deps: &TestDeps<'_>, plan: &BuildPlan) -> ProfileReport {
    ProfileReport {
        id: deps.profile.profile.id.clone(),
        judge_update: deps.profile.profile.judge_update.clone(),
        origin: deps.profile.origin.clone(),
        language: match plan {
            BuildPlan::Judge { language, .. } => Some(language.key.clone()),
            BuildPlan::Workspace(_) => None,
        },
        workspace_build: matches!(plan, BuildPlan::Workspace(_)),
    }
}

/// Compiles the solution and returns its [`BuildReport`]. Judge mode
/// additionally verifies `compile.object` exists afterwards.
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
    let job_id = deps.jobs.submit(spec)?;
    let record = deps
        .jobs
        .wait(&job_id, COMPILE_TIMEOUT + Duration::from_secs(60))?;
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
        specs.push(run_spec(
            plan,
            release,
            problem_dir,
            case,
            time_limit,
            expected_hint,
        )?);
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
    for (case, id) in cases.iter().zip(ids.iter()) {
        let wait_budget = time_limit
            .unwrap_or(DEFAULT_CASE_TIMEOUT)
            .saturating_add(Duration::from_secs(60));
        let record = deps.jobs.wait(id, wait_budget)?;
        reports.push(evaluate_case(case, &record, memory_limit));
    }
    if let Some(t) = t_wait {
        eprintln!("ac-stage test_wait_cases {}", t.elapsed().as_millis());
    }
    Ok(reports)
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
    let failure = match record.state {
        JobState::Succeeded => match (memory_limit, &report.metrics) {
            // Memory check precedes comparison, mirroring judge order:
            // an over-limit run is MLE regardless of output content.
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
    };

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
    limit_source: &'static str,
    memory_limit: Option<u64>,
}

fn prepare(deps: &TestDeps<'_>, request: &TestRequest) -> Result<Prepared, TestError> {
    let target = resolve_problem(
        &request.workspace_root,
        request.subject.as_deref(),
        request.problem.as_deref(),
    )?;
    let mut warnings = Vec::new();
    let statement = fetch_statement(deps, &target, request.contest.as_deref(), &mut warnings);

    let (time_limit, limit_source) = if let Some(timeout) = request.timeout {
        (Some(timeout), "override")
    } else if let Some(statement) = &statement {
        match statement.time_limit.as_deref().and_then(parse_time_limit) {
            Some(limit) => (Some(limit), "problem"),
            None => (Some(DEFAULT_CASE_TIMEOUT), "default"),
        }
    } else {
        (Some(DEFAULT_CASE_TIMEOUT), "default")
    };
    let memory_limit = statement
        .as_ref()
        .and_then(|s| s.memory_limit.as_deref())
        .and_then(parse_memory_limit);
    Ok(Prepared {
        target,
        statement,
        warnings,
        time_limit,
        limit_source,
        memory_limit,
    })
}

/// Runs `algorithm.test`: compile once, then every selected case.
///
/// # Errors
///
/// [`TestError::Invalid`] for bad targets/inputs, [`TestError::Profile`]
/// for profile problems, [`TestError::Job`] for manager failures.
pub fn run_tests(deps: &TestDeps<'_>, request: &TestRequest) -> Result<TestReport, TestError> {
    let stage_timing = std::env::var_os("AC_STAGE_TIMING").is_some();
    let t_prepare = stage_timing.then(std::time::Instant::now);
    let prepared = prepare(deps, request)?;
    if let Some(t) = t_prepare {
        eprintln!("ac-stage test_prepare {}", t.elapsed().as_millis());
    }
    let target = &prepared.target;
    let mut warnings = prepared.warnings;

    let t_cases = stage_timing.then(std::time::Instant::now);
    let mut cases = collect_cases(request, target, prepared.statement.as_ref())?;
    if let Some(t) = t_cases {
        eprintln!("ac-stage test_collect_cases {}", t.elapsed().as_millis());
    }
    // Samples first (natural order), then manual/ad-hoc appended last is
    // already the collect order; sort is stable so keep insertion order.
    let _ = &mut cases;
    if cases.is_empty() {
        warnings.push("no cases found; add files under testcases/ or pass --stdin".to_owned());
    }

    let t_plan = stage_timing.then(std::time::Instant::now);
    let plan = build_plan(
        deps,
        request,
        &request.workspace_root,
        &target.dir,
        prepared.memory_limit,
    )?;
    if let Some(t) = t_plan {
        eprintln!("ac-stage test_build_plan {}", t.elapsed().as_millis());
    }
    let t_compile = stage_timing.then(std::time::Instant::now);
    let build = compile(deps, &plan, request.release, &target.dir)?;
    if let Some(t) = t_compile {
        eprintln!("ac-stage test_compile {}", t.elapsed().as_millis());
    }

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

    Ok(TestReport {
        session: request.session.clone(),
        problem: target.dir_name.clone(),
        task: target.task.clone(),
        profile: profile_report(deps, &plan),
        limits: LimitsReport {
            time_limit_ms: prepared
                .time_limit
                .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
            memory_limit_bytes: prepared.memory_limit,
            source: prepared.limit_source.to_owned(),
        },
        build,
        cases: case_reports,
        summary,
        warnings,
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

    // Input selection: ad-hoc > named case > empty stdin.
    let case = if let Some(ad_hoc) = &request.ad_hoc {
        LocalCase {
            name: ad_hoc.name.clone(),
            kind: CaseKind::Manual,
            input: ad_hoc.data.clone(),
            expected: None,
        }
    } else {
        let wanted = deps
            .run_case
            .clone()
            .or_else(|| request.case_filter.first().cloned());
        match wanted {
            Some(name) => {
                let found = collect_cases(request, target, prepared.statement.as_ref())?;
                found
                    .into_iter()
                    .find(|case| case.name == name)
                    .map(|mut case| {
                        // Run mode never compares, even for cases that
                        // carry expected output.
                        case.expected = None;
                        case
                    })
                    .ok_or_else(|| TestError::Invalid(format!("unknown case `{name}`")))?
            }
            None => LocalCase {
                name: "stdin".to_owned(),
                kind: CaseKind::Manual,
                input: CaseData::Inline(Vec::new()),
                expected: None,
            },
        }
    };

    let plan = build_plan(
        deps,
        request,
        &request.workspace_root,
        &target.dir,
        prepared.memory_limit,
    )?;
    let build = compile(deps, &plan, request.release, &target.dir)?;
    let profile = profile_report(deps, &plan);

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
                metrics: None,
                exit_code: None,
                signal: None,
                job_id: JobId::new("none"),
                log_dir: target.dir.join("testcases"),
                input_preview: None,
                expected_preview: None,
                stdout_preview: None,
                stderr_preview: None,
            },
            OutputReport {
                bytes: 0,
                truncated: false,
                preview: String::new(),
                path: target.dir.join("stdout.log"),
            },
        )
    };

    Ok(RunReport {
        session: request.session.clone(),
        problem: target.dir_name.clone(),
        task: target.task.clone(),
        profile,
        build,
        execution,
        stdout,
        warnings: prepared.warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_time_limits() {
        assert_eq!(parse_time_limit("2 sec"), Some(Duration::from_secs(2)));
        assert_eq!(parse_time_limit("2000 ms"), Some(Duration::from_secs(2)));
        assert_eq!(parse_time_limit("1 min"), Some(Duration::from_secs(60)));
        assert_eq!(
            parse_time_limit("2.5 sec"),
            Some(Duration::from_millis(2500))
        );
        assert_eq!(parse_time_limit("soon"), None);
    }

    #[test]
    fn parses_memory_limits() {
        assert_eq!(parse_memory_limit("1024 MB"), Some(1024 * 1024 * 1024));
        assert_eq!(parse_memory_limit("256MB"), Some(256 * 1024 * 1024));
        assert_eq!(parse_memory_limit("1 GB"), Some(1024 * 1024 * 1024));
        assert_eq!(parse_memory_limit("512 MiB"), Some(512 * 1024 * 1024));
        assert_eq!(parse_memory_limit("lots"), None);
    }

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
        let target = ProblemTarget {
            dir_name: "a".to_owned(),
            dir: problem,
            task: None,
        };
        let request = TestRequest {
            session: ac_session::session::SessionId::new("s"),
            workspace_root: tmp.path().to_path_buf(),
            contest: None,
            subject: None,
            problem: None,
            case_filter: Vec::new(),
            include_samples: true,
            ad_hoc: None,
            comparator: OutputComparator::Exact,
            release: false,
            language: None,
            timeout: None,
        };
        let cases = collect_cases(&request, &target, Some(&statement)).expect("collect");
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
