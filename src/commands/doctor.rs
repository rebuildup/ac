//! `ac doctor`: environment and project diagnostics.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

use crate::browser;
use crate::commands::emit;
use crate::error::Result;
use crate::http::{ATCODER_BASE, AuthState, Client};
use crate::state::{Project, find_project, load_bridge, load_session};
use crate::ui::Ui;

#[derive(Clone, Debug)]
pub(crate) struct Check {
    /// Check label.
    pub name: &'static str,
    /// Passed.
    pub ok: bool,
    /// Warning (non-fatal).
    pub warn: bool,
    /// Human-readable detail.
    pub detail: String,
}

impl Check {
    fn ok(name: &'static str, detail: String) -> Self {
        Self {
            name,
            ok: true,
            warn: false,
            detail,
        }
    }
    fn warn(name: &'static str, detail: String) -> Self {
        Self {
            name,
            ok: false,
            warn: true,
            detail,
        }
    }
    fn fail(name: &'static str, detail: String) -> Self {
        Self {
            name,
            ok: false,
            warn: false,
            detail,
        }
    }
}

/// Runs `ac doctor`.
///
/// # Errors
///
/// Only catastrophic failures; individual checks degrade to
/// warn/fail rows.
/// Runs every diagnostic check and returns the rows (CLI prints,
/// TUI modal renders).
#[must_use]
pub(crate) fn diagnose() -> Vec<Check> {
    let mut checks = env_checks();
    checks.extend(project_checks());
    checks.push(network_check());
    checks
}

/// Runs `ac doctor`.
///
/// # Errors
///
/// Only catastrophic failures; individual checks degrade to
/// warn/fail rows.
pub fn run(json: bool) -> Result<()> {
    let ui = Ui::detect(json);
    let checks = diagnose();

    let failed = checks.iter().filter(|c| !c.ok && !c.warn).count();
    let value = json!({
        "checks": checks.iter().map(|c| json!({
            "name": c.name,
            "status": if c.ok { "ok" } else if c.warn { "warn" } else { "fail" },
            "detail": c.detail,
        })).collect::<Vec<Value>>(),
    });
    emit(json, &value, || {
        for c in &checks {
            let (mark, style) = if c.ok {
                ("ok  ", crate::ui::Style::Ok)
            } else if c.warn {
                ("warn", crate::ui::Style::Warn)
            } else {
                ("FAIL", crate::ui::Style::Err)
            };
            println!("{} {:<10} {}", ui.paint(mark, style), c.name, c.detail);
        }
        let summary = if failed == 0 {
            ui.ok("doctor: all required checks passed")
        } else {
            ui.err("doctor: fix FAIL rows above")
        };
        println!("{summary}");
    });
    if failed > 0 {
        return Err(crate::error::AppError::usage("doctor found failures"));
    }
    Ok(())
}

fn env_checks() -> Vec<Check> {
    vec![
        binary_check(),
        tool_check("cargo", &["--version"]),
        tool_check("rustc", &["--version"]),
        Check::ok("browser", browser::detect_browser().to_owned()),
    ]
}

fn binary_check() -> Check {
    match std::env::current_exe() {
        Ok(exe) => {
            let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).collect())
                .unwrap_or_default();
            let exe_name = exe.file_name().unwrap_or_default();
            let mut conflicts = Vec::new();
            let mut own_on_path = false;
            for dir in &path_dirs {
                let candidate = dir.join(exe_name);
                if candidate == exe {
                    own_on_path = true;
                    continue;
                }
                if is_executable(&candidate) {
                    conflicts.push(candidate.display().to_string());
                }
            }
            let mut detail = format!("{}", exe.display());
            if own_on_path {
                detail.push_str(" (on PATH)");
            } else {
                detail.push_str(" (not on PATH)");
            }
            if !conflicts.is_empty() {
                detail.push_str(&format!(
                    "; conflicting `ac` in PATH: {}",
                    conflicts.join(", ")
                ));
                return Check::warn("binary", detail);
            }
            if own_on_path {
                Check::ok("binary", detail)
            } else {
                Check::warn("binary", detail)
            }
        }
        Err(e) => Check::fail("binary", format!("cannot locate: {e}")),
    }
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_file()
        && path
            .metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn project_checks() -> Vec<Check> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    match find_project(&cwd) {
        Some(project) => project_detail_checks(&project),
        None => vec![Check::fail(
            "project",
            "not inside an ac project; run `ac init` first".to_owned(),
        )],
    }
}

fn project_detail_checks(project: &Project) -> Vec<Check> {
    let mut checks = vec![
        Check::ok("project", project.root.display().to_string()),
        if project.cargo_toml().is_file() {
            Check::ok("workspace", "Cargo.toml present".to_owned())
        } else {
            Check::warn("workspace", "Cargo.toml missing".to_owned())
        },
        if load_session(project).is_some() {
            Check::ok("session", "credential stored".to_owned())
        } else {
            Check::warn("session", "not logged in (run `ac login`)".to_owned())
        },
        match load_bridge(project) {
            Some(info) => Check::ok("bridge", format!("127.0.0.1:{} configured", info.port)),
            None => Check::warn("bridge", "no bridge.json yet".to_owned()),
        },
        extension_check(project),
        ac_dir_check(project),
    ];
    if load_session(project).is_some() {
        checks.push(atcoder_check(project));
    }
    checks
}

fn extension_check(project: &Project) -> Check {
    let manifest = project.ac_dir().join("browser-extension/manifest.json");
    if manifest.is_file() {
        Check::ok(
            "extension",
            "exported under .ac/browser-extension".to_owned(),
        )
    } else {
        Check::warn("extension", "not exported (run `ac login` once)".to_owned())
    }
}

fn ac_dir_check(project: &Project) -> Check {
    let probe = project.ac_dir().join(".write-probe");
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            Check::ok(
                "state-dir",
                format!("{} writable", project.ac_dir().display()),
            )
        }
        Err(e) => Check::fail(
            "state-dir",
            format!("{} not writable: {e}", project.ac_dir().display()),
        ),
    }
}

fn atcoder_check(project: &Project) -> Check {
    let client = Client::new(project.clone());
    match client.check_session() {
        Ok((AuthState::Authenticated, _)) => Check::ok("atcoder", "session live".to_owned()),
        Ok(_) => Check::warn("atcoder", "session rejected; run `ac login`".to_owned()),
        Err(e) => Check::warn("atcoder", format!("check failed: {e}")),
    }
}

fn network_check() -> Check {
    match ureq::get(ATCODER_BASE)
        .timeout(Duration::from_secs(10))
        .call()
    {
        Ok(_) => Check::ok("network", ATCODER_BASE.to_owned()),
        Err(e) => Check::warn("network", format!("{ATCODER_BASE}: {e}")),
    }
}

fn tool_check(name: &'static str, args: &[&str]) -> Check {
    match Command::new(name).args(args).output() {
        Ok(out) if out.status.success() => {
            let first = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned();
            Check::ok(name, first)
        }
        Ok(_) => Check::warn(name, "present but --version failed".to_owned()),
        Err(e) => Check::warn(name, format!("not found ({e})")),
    }
}
