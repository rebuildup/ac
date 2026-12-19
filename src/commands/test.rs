//! `ac test`: build each selected solution and run its sample cases.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::commands::emit;
use crate::error::{AppError, Result, io};
use crate::state::{ProblemEntry, find_problem, load_state, require_project};

/// Runs `ac test [problem] [--case N] [--timeout SECS]`.
///
/// # Errors
///
/// Build failures, missing files, I/O failures.
pub fn run(problem: Option<&str>, case: Option<usize>, timeout: u64, json: bool) -> Result<()> {
    let project = require_project()?;
    let state = load_state(&project)?;
    let targets: Vec<(String, ProblemEntry)> = match problem {
        Some(selector) => {
            let (slug, entry) = find_problem(&state, selector).ok_or_else(|| {
                AppError::usage(format!("no joined problem matches `{selector}`"))
            })?;
            vec![(slug.to_owned(), entry.clone())]
        }
        None => state
            .problems
            .iter()
            .map(|(slug, entry)| (slug.clone(), entry.clone()))
            .collect(),
    };
    if targets.is_empty() {
        return Err(AppError::usage(
            "no joined problems; run `ac join <contest-or-task>` first",
        ));
    }

    // Build every selected bin target once.
    for (slug, _) in &targets {
        let bin = project.src_bin_dir().join(format!("{slug}.rs"));
        if !bin.is_file() {
            return Err(AppError::usage(format!(
                "no solution file {} (statement-only problem?)",
                bin.display()
            )));
        }
        run_cargo(&project.root, &["build", "--bin", slug])?;
    }

    let mut results = Vec::new();
    let mut all_pass = true;
    for (slug, _) in &targets {
        let cases = collect_cases(&project, slug, case)?;
        let exe = target_exe(&project.root, slug);
        for (index, (input_path, expected_path)) in cases.iter().enumerate() {
            let (status, got) = run_case(exe.as_path(), input_path, Duration::from_secs(timeout))?;
            let expected = fs::read_to_string(expected_path).map_err(|e| io(expected_path, e))?;
            let pass = status == "ok" && normalize(&got) == normalize(&expected);
            all_pass &= pass;
            results.push(json!({
                "slug": slug,
                "case": index + 1,
                "status": status,
                "pass": pass,
                "cmd": format!("{} < {}", exe.display(), input_path.display()),
            }));
        }
    }

    emit(json, &json!({ "pass": all_pass, "cases": results }), || {
        for r in &results {
            let mark = if r["pass"].as_bool().unwrap_or(false) {
                "PASS"
            } else {
                "FAIL"
            };
            println!(
                "{} {} case {} ({})",
                mark,
                r["slug"].as_str().unwrap_or("?"),
                r["case"],
                r["status"].as_str().unwrap_or("?")
            );
        }
        println!(
            "{}",
            if all_pass {
                "all cases passed"
            } else {
                "some cases failed"
            }
        );
    });
    if !all_pass {
        return Err(AppError::usage("test cases failed"));
    }
    Ok(())
}

fn run_cargo(cwd: &Path, args: &[&str]) -> Result<()> {
    let status = Command::new("cargo")
        .args(args)
        .current_dir(cwd)
        .status()
        .map_err(|e| AppError::env(format!("cannot run cargo: {e}")))?;
    if !status.success() {
        return Err(AppError::env(format!(
            "cargo {} failed for {}",
            args.join(" "),
            cwd.display()
        )));
    }
    Ok(())
}

fn target_exe(root: &Path, slug: &str) -> PathBuf {
    let exe_name = if cfg!(windows) {
        format!("{slug}.exe")
    } else {
        slug.to_owned()
    };
    root.join("target").join("debug").join(exe_name)
}

/// Collects `(input, expected)` pairs for `slug`, optionally only
/// the 1-based `--case N`.
fn collect_cases(
    project: &crate::state::Project,
    slug: &str,
    only: Option<usize>,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let dir = project.cases_dir().join(slug);
    if !dir.is_dir() {
        return Err(AppError::usage(format!(
            "no cases for `{slug}`; run `ac join` first"
        )));
    }
    let mut inputs: Vec<PathBuf> = fs::read_dir(&dir)
        .map_err(|e| io(&dir, e))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.to_ascii_lowercase().ends_with(".in"))
        })
        .collect();
    inputs.sort();
    if inputs.is_empty() {
        return Err(AppError::usage(format!(
            "no sample inputs under {}",
            dir.display()
        )));
    }
    let selected: Vec<PathBuf> = match only {
        Some(n) => {
            if n == 0 || n > inputs.len() {
                return Err(AppError::usage(format!(
                    "case {n} out of range ({} cases)",
                    inputs.len()
                )));
            }
            vec![inputs[n - 1].clone()]
        }
        None => inputs,
    };
    selected
        .into_iter()
        .map(|input| {
            let expected = input.with_extension("out");
            if !expected.is_file() {
                return Err(AppError::usage(format!(
                    "missing expected output {}",
                    expected.display()
                )));
            }
            Ok((input, expected))
        })
        .collect()
}

fn run_case(exe: &Path, input: &Path, timeout: Duration) -> Result<(String, String)> {
    let data = fs::read(input).map_err(|e| io(input, e))?;
    let mut child: Child = Command::new(exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| AppError::env(format!("cannot run {}: {e}", exe.display())))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&data);
    }
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(("timeout".to_owned(), String::new()));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                return Err(AppError::env(format!(
                    "cannot wait for {}: {e}",
                    exe.display()
                )));
            }
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|e| AppError::env(format!("cannot read output of {}: {e}", exe.display())))?;
    if !output.status.success() {
        return Ok(("error".to_owned(), String::new()));
    }
    Ok((
        "ok".to_owned(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

fn normalize(text: &str) -> String {
    text.trim_end().replace("\r\n", "\n")
}
