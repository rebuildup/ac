//! Cargo owns artifact freshness, including dependency, profile and toolchain changes.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::error::{AppError, Result};
use crate::workspace::ProblemRef;
use crate::workspace::manifest::resolve_bin;

/// Builds the problem's `[[bin]]` target inside its contest package
/// and returns its executable path. The bin name resolves
/// back from `path = "src/<label>.rs"` so a user-renamed target keeps
/// working — and resolution is fail-closed: an unparseable manifest,
/// a missing target, or duplicate path targets are errors, never a
/// guess at the label.
pub(super) fn build_problem(problem: &ProblemRef, profile: &str) -> Result<PathBuf> {
    // Boundary check before `cargo` is spawned: no linked
    // package/manifest/source/case entry may feed the build or the
    // executed binary's inputs (design doc §5.6).
    problem.verify_files()?;
    let dir = &problem.package;
    let manifest = dir.join("Cargo.toml");
    if !manifest.is_file() {
        return Err(AppError::usage(format!(
            "no contest package at {}",
            dir.display()
        )));
    }
    if !problem.source_path().is_file() {
        return Err(AppError::usage(format!(
            "no solution file {} (statement-only problem?)",
            problem.source_path().display()
        )));
    }
    crate::commands::doctor::check_rust_override(dir)?;
    let bin = resolve_bin(dir, &problem.label)?;
    build_bin(dir, profile, &bin)
}

/// Builds `--bin <bin>` inside `dir` (the contest package) and
/// returns the executable path cargo reports. The path comes from
/// `--message-format=json` artifact messages, so `CARGO_TARGET_DIR`,
/// `build.target-dir`, and custom target triples all resolve
/// correctly — guessing `target/<profile>` would run a stale binary
/// or fail outright. Child output never reaches the terminal; on
/// failure compiler diagnostics include the original source spans.
pub(crate) fn build_bin(dir: &Path, profile: &str, bin: &str) -> Result<PathBuf> {
    let command = &mut Command::new("cargo");
    command
        .args(["build", "--profile", profile, "--bin", bin])
        .arg("--message-format=json-render-diagnostics")
        .env("CARGO_TERM_COLOR", "never")
        .current_dir(dir);
    let output = cargo_output(command)?;
    if !output.status.success() {
        let diagnostic = super::report::cargo_diagnostic(&output.stdout, &output.stderr);
        return Err(AppError::env(format!(
            "CE: cargo build failed for {bin}; cases were not run\n{diagnostic}"
        )));
    }
    artifact_exe(&output.stdout, bin).ok_or_else(|| {
        AppError::env(format!(
            "cargo build succeeded for {bin} but reported no executable"
        ))
    })
}

pub(super) fn cargo_output(command: &mut Command) -> Result<Output> {
    command
        .output()
        .map_err(|e| AppError::env(format!("cannot run cargo: {e}")))
}

/// Finds the `executable` path of `bin`'s bin artifact in cargo's
/// JSON message stream.
fn artifact_exe(stdout: &[u8], bin: &str) -> Option<PathBuf> {
    stdout.split(|b| *b == b'\n').find_map(|line| {
        let msg = serde_json::from_slice::<serde_json::Value>(line).ok()?;
        if msg["reason"] != "compiler-artifact" {
            return None;
        }
        let is_bin = msg["target"]["kind"]
            .as_array()
            .is_some_and(|k| k.iter().any(|v| v == "bin"));
        if !is_bin || msg["target"]["name"].as_str() != Some(bin) {
            return None;
        }
        msg["executable"].as_str().map(PathBuf::from)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::fs;

    #[test]
    fn artifact_exe_picks_the_matching_bin() {
        let stdout = concat!(
            r#"{"reason":"compiler-artifact","target":{"kind":["custom-build"],"name":"build-script-build"},"executable":"/x/build_script_build"}"#,
            "\n",
            r#"{"reason":"compiler-artifact","target":{"kind":["lib"],"name":"atc"}}"#,
            "\n",
            r#"{"reason":"compiler-artifact","target":{"kind":["bin"],"name":"a-2"},"executable":"/custom/dir/debug/a-2"}"#,
            "\n",
            "not json\n",
        );
        assert_eq!(
            artifact_exe(stdout.as_bytes(), "a-2"),
            Some(PathBuf::from("/custom/dir/debug/a-2"))
        );
        assert_eq!(artifact_exe(stdout.as_bytes(), "a-3"), None);
    }

    #[cfg(unix)]
    #[test]
    fn build_problem_refuses_linked_source_before_cargo() {
        let dir = tempfile::tempdir().expect("tempdir");
        let package = dir.path().join("abc350");
        fs::create_dir_all(package.join("src")).expect("mkdir src");
        fs::create_dir_all(package.join("cases/a")).expect("mkdir cases/a");
        let outside = dir.path().join("outside.rs");
        fs::write(&outside, "fn main() {}\n").expect("sentinel");
        std::os::unix::fs::symlink(&outside, package.join("src/a.rs")).expect("symlink");
        let problem = ProblemRef {
            package,
            label: "a".to_owned(),
            info: crate::workspace::ProblemInfo {
                contest: "abc350".to_owned(),
                task: "abc350_a".to_owned(),
                url: "https://atcoder.jp/contests/abc350/tasks/abc350_a".to_owned(),
                time_limit: None,
                memory_limit: None,
                score: None,
                samples: 0,
            },
        };
        // The boundary check precedes `resolve_bin`/`build_bin`, so the
        // error is the link refusal — `cargo` is never spawned.
        let err = build_problem(&problem, "dev").expect_err("linked source");
        assert!(err.to_string().contains("symlink/junction"), "{err}");
    }
}
