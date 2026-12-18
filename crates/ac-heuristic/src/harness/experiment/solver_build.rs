//! Solver compilation for experiment definitions (H-04, issue #76).
//!
//! [`compile_solver`] turns a *pinned* candidate source path into a
//! runnable solver binary and a [`SolverBuild`] description that
//! [`crate::experiment::build::build_identity`] turns into the manifest
//! [`SolverBuildPin`](crate::experiment::build::SolverBuildPin). The
//! compile runs as a [`JobManager`] job, so the env-scrubbing and
//! logging invariants of C-06 apply unchanged.
//!
//! Two strategies are supported, mirroring the algorithm testrun
//! contract (`crates/ac/src/testrun.rs`):
//!
//! - **rustc**: `rustc --edition <ed> [-O] <flags> <source> -o <out>` —
//!   the common AHC shape of a single self-contained `.rs` file.
//! - **cargo**: `cargo build [--release] [-p <pkg>] <flags>` inside the
//!   package/workspace containing the source; the binary is read back
//!   from `target/<profile>/<bin>`.
//!
//! [`SolverBuildMode::Auto`] picks cargo when a `Cargo.toml` package
//! contains the source, rustc otherwise. Note the boundary: the source
//! pin covers the solver file only — for cargo builds, workspace
//! `Cargo.toml`/`Cargo.lock` drift is *not* covered by the manifest
//! fingerprint (the binary SHA-256 still records what actually ran).

#[cfg(unix)]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::Duration;
#[cfg(unix)]
use std::time::SystemTime;

use ac_services::jobs::JobManager;
#[cfg(unix)]
use ac_services::jobs::{JobClass, JobLimits, JobSpec, JobState};
use ac_services::store::Store;
use serde::{Deserialize, Serialize};

use crate::evaluation::Error;
use crate::experiment::build::{SolverBuild, SolverBuildMode};

/// Compile-job wall-clock limit; matches the algorithm testrun compile
/// budget. Cold dependency builds may need more — raise via a cargo
/// cache hit or a longer contest-agnostic wait is a known boundary.
#[cfg(unix)]
const COMPILE_TIMEOUT: Duration = Duration::from_secs(600);

/// Stderr tail kept in a build failure, in characters.
#[cfg(unix)]
const LOG_TAIL_CHARS: usize = 8 * 1024;

/// A request to compile a pinned solver source during experiment
/// definition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SolverBuildSpec {
    /// Compile strategy; [`SolverBuildMode::Auto`] resolves to cargo
    /// when a Cargo package contains the source, else rustc.
    #[serde(default)]
    pub mode: SolverBuildMode,
    /// Optimized build (`rustc -O` / `cargo --release`). `false`
    /// records the `debug` profile.
    #[serde(default = "default_release")]
    pub release: bool,
    /// Rust edition for rustc compiles; defaults to `2021`. Cargo
    /// builds read the edition from the manifest instead.
    #[serde(default)]
    pub edition: Option<String>,
    /// Extra arguments appended to the compile command verbatim
    /// (rustc flags like `-C target-cpu=native`, or cargo flags like
    /// `--features x`). Recorded on the build pin.
    #[serde(default)]
    pub flags: Vec<String>,
}

fn default_release() -> bool {
    true
}

impl Default for SolverBuildSpec {
    fn default() -> Self {
        Self {
            mode: SolverBuildMode::Auto,
            release: true,
            edition: None,
            flags: Vec::new(),
        }
    }
}

/// Compiles `source` (the experiment's pinned effective path) into a
/// solver binary under `out_dir`, returning the [`SolverBuild`]
/// description to pin.
///
/// The binary lands at `<out_dir>/solver`; the job's stdout/stderr logs
/// stay under the job manager's log dir. `out_dir` is created when
/// missing and must be dedicated to this build — callers scope it per
/// experiment/candidate so re-definitions never clobber a pinned
/// binary another experiment still references.
///
/// # Errors
///
/// Returns [`Error::InvalidPlan`] on non-unix platforms or when the
/// resolved compile plan cannot be built, [`Error::Job`] on submission
/// failure, and [`Error::BuildFailed`] when compilation fails or the
/// expected binary is not produced.
pub fn compile_solver(
    jobs: &JobManager,
    source: &Path,
    spec: &SolverBuildSpec,
    out_dir: &Path,
) -> Result<SolverBuild, Error> {
    #[cfg(not(unix))]
    {
        let _ = (jobs, source, spec, out_dir);
        Err(Error::UnsupportedPlatform)
    }
    #[cfg(unix)]
    {
        compile_solver_unix(jobs, source, spec, out_dir)
    }
}

#[cfg(unix)]
fn compile_solver_unix(
    jobs: &JobManager,
    source: &Path,
    spec: &SolverBuildSpec,
    out_dir: &Path,
) -> Result<SolverBuild, Error> {
    // The compile job runs with `cwd = out_dir`; every path handed to the
    // compiler must be absolute or it resolves against that cwd instead of
    // the caller's (a relative `--state-dir` reaches here unchanged).
    let out_dir = std::path::absolute(out_dir)?;
    let source = std::path::absolute(source)?;
    let plan = CompilePlan::resolve(&source, spec, &out_dir)?;
    std::fs::create_dir_all(&out_dir)?;

    let spec_job = JobSpec {
        program: plan.program.clone(),
        args: plan.args.clone(),
        cwd: Some(plan.cwd.clone()),
        env: BTreeMap::new(),
        stdin: None,
        limits: JobLimits {
            timeout: Some(COMPILE_TIMEOUT),
            max_output_bytes: Some(64 * 1024 * 1024),
            ..JobLimits::default()
        },
        class: JobClass::Interactive,
        metadata: BTreeMap::from([("kind".to_owned(), "solver-build".to_owned())]),
    };
    let job_id = jobs.submit(spec_job)?;
    let record = jobs.wait(&job_id, COMPILE_TIMEOUT + Duration::from_secs(60))?;
    if record.state != JobState::Succeeded || !plan.binary.is_file() {
        return Err(Error::BuildFailed(format!(
            "{} build of {} failed ({}): {}",
            plan.mode_name(),
            source.display(),
            state_name(record.state),
            stderr_tail(&record.log_dir)
        )));
    }

    let toolchain = crate::toolset::build::toolchain_info()
        .map_err(|err| Error::BuildFailed(format!("toolchain probe failed: {err}")))?;
    Ok(SolverBuild {
        program: plan.binary,
        toolchain: Some(toolchain),
        profile: plan.profile,
        flags: plan.flags,
        mode: Some(plan.mode),
        built_at: Some(SystemTime::now()),
    })
}

/// Resolved compile invocation: what to run, where, and which binary
/// to expect afterwards.
#[cfg(unix)]
struct CompilePlan {
    mode: SolverBuildMode,
    program: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    binary: PathBuf,
    profile: String,
    flags: Vec<String>,
}

#[cfg(unix)]
impl CompilePlan {
    fn resolve(source: &Path, spec: &SolverBuildSpec, out_dir: &Path) -> Result<Self, Error> {
        let mode = match spec.mode {
            SolverBuildMode::Auto => {
                if cargo_context(source).is_some() {
                    SolverBuildMode::Cargo
                } else {
                    SolverBuildMode::Rustc
                }
            }
            explicit => explicit,
        };
        match mode {
            SolverBuildMode::Rustc => Ok(Self::rustc(source, spec, out_dir)),
            SolverBuildMode::Cargo => Self::cargo(source, spec),
            SolverBuildMode::Auto => unreachable!("auto resolved above"),
        }
    }

    /// `rustc --edition <ed> [-O] <flags> <source> -o <out_dir>/solver`.
    fn rustc(source: &Path, spec: &SolverBuildSpec, out_dir: &Path) -> Self {
        let edition = spec.edition.clone().unwrap_or_else(|| "2021".to_owned());
        let profile = if spec.release { "release" } else { "debug" };
        let binary = out_dir.join("solver");
        let mut args = vec![
            "--edition".to_owned(),
            edition.clone(),
            "--crate-name".to_owned(),
            "solver".to_owned(),
        ];
        if spec.release {
            args.push("-O".to_owned());
        }
        // The recorded flags carry every provenance-relevant argument:
        // the edition (not implied by the profile) plus caller flags.
        let mut flags = vec!["--edition".to_owned(), edition];
        flags.extend(spec.flags.iter().cloned());
        args.extend(spec.flags.iter().cloned());
        args.push(source.to_string_lossy().into_owned());
        args.push("-o".to_owned());
        args.push(binary.to_string_lossy().into_owned());
        Self {
            mode: SolverBuildMode::Rustc,
            program: PathBuf::from("rustc"),
            args,
            cwd: out_dir.to_path_buf(),
            binary,
            profile: profile.to_owned(),
            flags,
        }
    }

    /// `cargo build [--release] [-p <pkg>] <flags>` at the workspace
    /// root; the binary is `<root>/target/<profile>/<bin_name>`.
    fn cargo(source: &Path, spec: &SolverBuildSpec) -> Result<Self, Error> {
        let context = cargo_context(source).ok_or_else(|| {
            Error::InvalidPlan(format!("no Cargo package contains {}", source.display()))
        })?;
        let profile = if spec.release { "release" } else { "debug" };
        let mut args = vec!["build".to_owned(), "--quiet".to_owned()];
        if spec.release {
            args.push("--release".to_owned());
        }
        if let Some(package) = &context.package {
            args.push("-p".to_owned());
            args.push(package.clone());
        }
        args.extend(spec.flags.iter().cloned());
        let binary = context.target_dir.join(profile).join(&context.bin_name);
        Ok(Self {
            mode: SolverBuildMode::Cargo,
            program: PathBuf::from("cargo"),
            args,
            cwd: context.build_root,
            binary,
            profile: profile.to_owned(),
            flags: spec.flags.clone(),
        })
    }

    fn mode_name(&self) -> &'static str {
        match self.mode {
            SolverBuildMode::Rustc => "rustc",
            SolverBuildMode::Cargo => "cargo",
            SolverBuildMode::Auto => "auto",
        }
    }
}

#[cfg(unix)]
fn state_name(state: JobState) -> &'static str {
    match state {
        JobState::Queued => "queued",
        JobState::Running => "running",
        JobState::Succeeded => "succeeded",
        JobState::Failed => "failed",
        JobState::Cancelled => "cancelled",
        JobState::Lost => "lost",
    }
}

#[cfg(unix)]
fn stderr_tail(log_dir: &Path) -> String {
    let text = std::fs::read_to_string(log_dir.join("stderr.log")).unwrap_or_default();
    text.chars()
        .rev()
        .take(LOG_TAIL_CHARS)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Cargo build context for a solver source: the nearest ancestor
/// directory whose `Cargo.toml` declares `[package]`, plus the
/// `[workspace]` root when one encloses it. Mirrors the algorithm
/// testrun's `cargo_context` (single-file sources have no separate
/// problem dir, so the package dir is discovered from the source path).
#[cfg(unix)]
struct CargoContext {
    /// `cargo build` working directory (workspace root or package dir).
    build_root: PathBuf,
    /// Cargo target directory (`<build_root>/target`).
    target_dir: PathBuf,
    /// Package name for `-p`.
    package: Option<String>,
    /// Binary name inside `target/<profile>/`.
    bin_name: String,
}

/// Finds the cargo build context for `source`, or `None` when no
/// ancestor `Cargo.toml` declares a package.
#[cfg(unix)]
fn cargo_context(source: &Path) -> Option<CargoContext> {
    let source_dir = source.parent()?;
    let mut package_dir = None;
    let mut build_root = None;
    for dir in source_dir.ancestors() {
        let manifest = dir.join("Cargo.toml");
        if package_dir.is_none() && manifest_package_name(&manifest).is_some() {
            package_dir = Some(dir.to_path_buf());
        }
        if manifest_has_workspace(&manifest) {
            build_root = Some(dir.to_path_buf());
            break;
        }
    }
    let package_dir = package_dir.or_else(|| build_root.clone())?;
    let build_root = build_root.unwrap_or_else(|| package_dir.clone());
    let manifest = package_dir.join("Cargo.toml");
    let package_name = manifest_package_name(&manifest);
    let bin_name = manifest_bin_name(&manifest)
        .or_else(|| package_name.clone())
        .unwrap_or_else(|| {
            package_dir
                .file_name()
                .map_or_else(|| "main".to_owned(), |n| n.to_string_lossy().into_owned())
        });
    let in_workspace = build_root != package_dir;
    Some(CargoContext {
        target_dir: build_root.join("target"),
        build_root,
        package: in_workspace.then_some(package_name.unwrap_or_else(|| bin_name.clone())),
        bin_name,
    })
}

#[cfg(unix)]
fn manifest_has_workspace(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .is_ok_and(|text| text.lines().any(|line| line.trim() == "[workspace]"))
}

/// Extracts `name = "..."` from the first `[[bin]]` section.
#[cfg(unix)]
fn manifest_bin_name(path: &Path) -> Option<String> {
    manifest_name(path, "[[bin]]")
}

/// Extracts `[package] name = "..."`.
#[cfg(unix)]
fn manifest_package_name(path: &Path) -> Option<String> {
    manifest_name(path, "[package]")
}

#[cfg(unix)]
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

/// Directory holding compiled solver binaries:
/// `<files>/solver-builds`, or `<db dir>/files/solver-builds` for
/// stores opened on an explicit database path. `None` for in-memory
/// stores, which cannot host persistent binaries.
#[must_use]
pub fn solver_build_root(store: &Store) -> Option<PathBuf> {
    if let Some(files) = store.files_dir() {
        return Some(files.join("solver-builds"));
    }
    store
        .database_path()
        .and_then(Path::parent)
        .map(|dir| dir.join("files").join("solver-builds"))
}

/// Per-build output directory: `<root>/<experiment>/<candidate>`,
/// with path-hostile characters in ids replaced by `_`.
#[must_use]
pub fn solver_build_dir(
    store: &Store,
    experiment: &crate::ids::ExperimentId,
    candidate: &crate::ids::CandidateId,
) -> Option<PathBuf> {
    solver_build_root(store).map(|root| {
        root.join(safe_segment(experiment.as_str()))
            .join(safe_segment(candidate.as_str()))
    })
}

fn safe_segment(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_defaults_to_auto_release() {
        let spec = SolverBuildSpec::default();
        assert_eq!(spec.mode, SolverBuildMode::Auto);
        assert!(spec.release);
        assert_eq!(spec.edition, None);
        assert_eq!(spec.flags, Vec::<String>::new());
    }

    #[cfg(unix)]
    #[test]
    fn rustc_mode_compiles_single_file() {
        if std::process::Command::new("rustc")
            .arg("--version")
            .output()
            .is_err()
        {
            return; // no rustc on PATH (e.g. stripped CI image)
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("main.rs");
        std::fs::write(&source, "fn main() { println!(\"ok\"); }\n").expect("write");
        let jobs = JobManager::in_memory(ac_services::jobs::JobManagerConfig::new(
            dir.path().join("jobs"),
        ))
        .expect("jobs");
        let out = dir.path().join("build");
        let built =
            compile_solver(&jobs, &source, &SolverBuildSpec::default(), &out).expect("compile");
        assert_eq!(built.mode, Some(SolverBuildMode::Rustc));
        assert_eq!(built.profile, "release");
        assert!(built.program.is_file());
        assert!(built.toolchain.is_some());
        // flags record the edition for build-id sensitivity.
        assert!(built.flags.windows(2).any(|w| w == ["--edition", "2021"]));
    }

    #[cfg(unix)]
    #[test]
    fn rustc_mode_reports_compile_errors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("bad.rs");
        std::fs::write(&source, "fn main( {\n").expect("write");
        let jobs = JobManager::in_memory(ac_services::jobs::JobManagerConfig::new(
            dir.path().join("jobs"),
        ))
        .expect("jobs");
        let err = compile_solver(
            &jobs,
            &source,
            &SolverBuildSpec {
                mode: SolverBuildMode::Rustc,
                ..SolverBuildSpec::default()
            },
            &dir.path().join("build"),
        )
        .expect_err("must fail");
        assert!(matches!(err, Error::BuildFailed(_)));
    }

    #[cfg(unix)]
    #[test]
    fn cargo_mode_builds_package_binary() {
        if std::process::Command::new("cargo")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let pkg = dir.path().join("pkg");
        std::fs::create_dir_all(pkg.join("src")).expect("dirs");
        std::fs::write(
            pkg.join("Cargo.toml"),
            "[package]\nname = \"solverpkg\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
        )
        .expect("manifest");
        std::fs::write(pkg.join("src/main.rs"), "fn main() {}\n").expect("source");
        let source = pkg.join("src/main.rs");
        let jobs = JobManager::in_memory(ac_services::jobs::JobManagerConfig::new(
            dir.path().join("jobs"),
        ))
        .expect("jobs");
        let built = compile_solver(
            &jobs,
            &source,
            &SolverBuildSpec {
                mode: SolverBuildMode::Cargo,
                ..SolverBuildSpec::default()
            },
            &dir.path().join("unused"),
        )
        .expect("compile");
        assert_eq!(built.mode, Some(SolverBuildMode::Cargo));
        assert_eq!(built.program, pkg.join("target/release/solverpkg"));
        assert!(built.program.is_file());
    }
}
