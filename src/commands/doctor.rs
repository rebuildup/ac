//! `ac doctor`: environment and project diagnostics.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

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
    with_ps_alias_check(vec![
        binary_check(),
        tool_check("cargo", &["--version"]),
        tool_check("rustc", &["--version"]),
        Check::ok("browser", browser::detect_browser().to_owned()),
    ])
}

#[cfg(windows)]
fn with_ps_alias_check(mut checks: Vec<Check>) -> Vec<Check> {
    checks.push(powershell_alias_check());
    checks
}

#[cfg(not(windows))]
fn with_ps_alias_check(checks: Vec<Check>) -> Vec<Check> {
    checks
}

fn binary_check() -> Check {
    match std::env::current_exe() {
        Ok(exe) => {
            let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).collect())
                .unwrap_or_default();
            let (own_on_path, conflicts) = path_scan(&path_dirs, &exe);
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

/// Scans `path_dirs` for `ac`-named executables. Returns whether the
/// running binary itself is on PATH plus every other `ac*` file that
/// would shadow or be shadowed (on Windows this covers PATHEXT
/// siblings like `ac.bat`, `ac.cmd`, `ac.ps1`).
fn path_scan(path_dirs: &[PathBuf], exe: &Path) -> (bool, Vec<String>) {
    let Some(exe_name) = exe.file_name().and_then(|n| n.to_str()) else {
        return (false, Vec::new());
    };
    let stem = exe_name.split('.').next().unwrap_or(exe_name);
    // PATHEXT siblings that can shadow `ac.exe` in cmd/PowerShell.
    let exts: &[&str] = if cfg!(windows) {
        &["bat", "cmd", "ps1", "com"]
    } else {
        &[]
    };
    let names: Vec<String> = std::iter::once(exe_name.to_owned())
        .chain(exts.iter().map(|ext| format!("{stem}.{ext}")))
        .collect();
    let mut own_on_path = false;
    let mut conflicts = Vec::new();
    for dir in path_dirs {
        for name in &names {
            let candidate = dir.join(name);
            if candidate == exe {
                own_on_path = true;
                continue;
            }
            if is_executable(&candidate) {
                conflicts.push(candidate.display().to_string());
            }
        }
    }
    (own_on_path, conflicts)
}

/// Windows-only: PowerShell ships a built-in `ac` alias for
/// `Add-Content` that shadows `ac.exe` in `powershell`/`pwsh`.
#[cfg(windows)]
fn powershell_alias_check() -> Check {
    let output = output_bounded(
        Command::new("powershell").args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Get-Alias -Name ac -ErrorAction SilentlyContinue).Definition",
        ]),
        PROBE_TIMEOUT,
    );
    match output {
        Ok(Some(out)) if out.status.success() => {
            let definition = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            alias_check_from_definition(if definition.is_empty() {
                None
            } else {
                Some(definition.as_str())
            })
        }
        Ok(Some(_)) => Check::warn("ps-alias", "Get-Alias probe failed".to_owned()),
        Ok(None) => Check::warn(
            "ps-alias",
            format!("probe timed out after {}s", PROBE_TIMEOUT.as_secs()),
        ),
        Err(e) => Check::warn("ps-alias", format!("powershell not found ({e})")),
    }
}

/// Maps a `Get-Alias ac` definition to a check row; `None` means no
/// alias. Split from the probe so the verdict is unit-testable.
#[cfg(any(windows, test))]
fn alias_check_from_definition(definition: Option<&str>) -> Check {
    match definition {
        None => Check::ok("ps-alias", "no PowerShell `ac` alias".to_owned()),
        Some(def) => Check::warn(
            "ps-alias",
            format!(
                "PowerShell alias `ac` = {def} shadows `ac`; fix: \
                 `Remove-Item Alias:ac -Force` or invoke `ac.exe`"
            ),
        ),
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
    // Shared bounded fetch: bounded DNS pool + total body deadline,
    // so a trickling response cannot hang `ac doctor`.
    match crate::http::fetch_text(ATCODER_BASE, Duration::from_secs(10)) {
        Ok(_) => Check::ok("network", ATCODER_BASE.to_owned()),
        Err(e) => Check::warn("network", format!("{ATCODER_BASE}: {e}")),
    }
}

/// Cap for every diagnostic subprocess (`--version` probes, the
/// PowerShell alias check): a shim that blocks on network or a
/// lock must not hang `ac doctor` (or the TUI Doctor job) forever.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// `Command::output` with a hard deadline: polls `try_wait` and
/// kills the child on expiry. `Ok(None)` means timed out; spawn
/// errors propagate as `Err`.
fn output_bounded(cmd: &mut Command, cap: Duration) -> std::io::Result<Option<Output>> {
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let deadline = Instant::now() + cap;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().map(Some),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(None);
            }
            Err(e) => return Err(e),
        }
    }
}

fn tool_check(name: &'static str, args: &[&str]) -> Check {
    match output_bounded(Command::new(name).args(args), PROBE_TIMEOUT) {
        Ok(Some(out)) if out.status.success() => {
            let first = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned();
            Check::ok(name, first)
        }
        Ok(Some(_)) => Check::warn(name, "present but --version failed".to_owned()),
        Ok(None) => Check::warn(
            name,
            format!("timed out after {}s", PROBE_TIMEOUT.as_secs()),
        ),
        Err(e) => Check::warn(name, format!("not found ({e})")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_scan_finds_own_binary_and_conflicts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let own = dir.path().join("ac");
        std::fs::write(&own, b"").expect("write own");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let other = dir.path().join("ac-other");
        std::fs::write(&other, b"").expect("write other");
        let (own_on_path, conflicts) = path_scan(&[dir.path().to_path_buf()], &own);
        assert!(own_on_path);
        // `ac-other` does not match the `ac` name on unix; on Windows
        // only exact PATHEXT siblings count, so still no conflict.
        assert_eq!(conflicts, Vec::<String>::new());
    }

    #[test]
    fn path_scan_reports_duplicate_ac() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir2 = tempfile::tempdir().expect("tempdir2");
        let own = dir.path().join("ac");
        let dup = dir2.path().join("ac");
        for path in [&own, &dup] {
            std::fs::write(path, b"").expect("write");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
                    .expect("chmod");
            }
        }
        let (own_on_path, conflicts) =
            path_scan(&[dir.path().to_path_buf(), dir2.path().to_path_buf()], &own);
        assert!(own_on_path);
        assert_eq!(conflicts, vec![dup.display().to_string()]);
    }

    #[test]
    fn alias_verdicts() {
        assert!(alias_check_from_definition(None).ok);
        let warn = alias_check_from_definition(Some("Add-Content"));
        assert!(!warn.ok && warn.warn);
        assert!(warn.detail.contains("Remove-Item Alias:ac -Force"));
        assert!(warn.detail.contains("ac.exe"));
    }

    #[cfg(unix)]
    #[test]
    fn output_bounded_kills_hung_child() {
        let started = Instant::now();
        let result = output_bounded(Command::new("sleep").arg("30"), Duration::from_millis(200))
            .expect("spawn sleep");
        assert!(result.is_none(), "hung child must time out");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "timeout must actually bound the wait"
        );
    }

    #[cfg(unix)]
    #[test]
    fn output_bounded_returns_fast_child_output() {
        let result = output_bounded(Command::new("echo").arg("hi"), Duration::from_secs(5))
            .expect("spawn echo")
            .expect("echo exits");
        assert!(result.status.success());
        assert_eq!(String::from_utf8_lossy(&result.stdout).trim(), "hi");
    }
}
