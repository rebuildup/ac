//! `atc doctor`: environment and project diagnostics.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::browser;
use crate::commands::emit;
use crate::error::Result;
use crate::http::ATCODER_BASE;
mod project;
mod rust;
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
    /// Structured evidence for checks with explicit requested and observed values.
    pub data: Option<Value>,
}

impl Check {
    fn ok(name: &'static str, detail: String) -> Self {
        Self {
            name,
            ok: true,
            warn: false,
            detail,
            data: None,
        }
    }
    fn warn(name: &'static str, detail: String) -> Self {
        Self {
            name,
            ok: false,
            warn: true,
            detail,
            data: None,
        }
    }
    fn fail(name: &'static str, detail: String) -> Self {
        Self {
            name,
            ok: false,
            warn: false,
            detail,
            data: None,
        }
    }

    fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// Runs `atc doctor`.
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
    checks.extend(project::project_checks());
    if let Ok(cwd) = std::env::current_dir() {
        checks.extend(rust::checks(&cwd));
    }
    checks.push(network_check());
    checks
}

/// Runs `atc doctor`.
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
        "checks": checks.iter().map(|c| {
            let mut value = json!({
                "name": c.name,
                "status": if c.ok { "ok" } else if c.warn { "warn" } else { "fail" },
                "detail": c.detail,
            });
            if let Some(data) = &c.data {
                value["data"] = data.clone();
            }
            value
        }).collect::<Vec<Value>>(),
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

pub(crate) fn check_rust_override(dir: &Path) -> Result<()> {
    let override_name = std::env::var("RUSTUP_TOOLCHAIN").ok();
    rust::check_explicit_override(dir, override_name.as_deref())
}

fn env_checks() -> Vec<Check> {
    let mut checks = vec![binary_check()];
    let cargo_ok = push_tool_check(&mut checks, "cargo", &["--version"]);
    push_tool_check(&mut checks, "rustc", &["--version"]);
    if !cargo_ok && let Some(check) = rustup_home_check() {
        checks.push(check);
    }
    checks.push(Check::ok("browser", browser::detect_browser().to_owned()));
    checks
}

/// Appends a `tool_check` row; returns whether the probe passed.
fn push_tool_check(checks: &mut Vec<Check>, name: &'static str, args: &[&str]) -> bool {
    let check = tool_check(name, args);
    let ok = check.ok;
    checks.push(check);
    ok
}

/// `rustup-home` diagnostic (#772): when `cargo --version` fails and
/// `RUSTUP_HOME` points at a home with no default toolchain — the
/// signature of a rustup proxy resolving through a redirected home
/// (e.g. mise `[env]` on Windows) — name the cause and the fix.
/// Silent when the home is healthy or the env var is unset.
fn rustup_home_check() -> Option<Check> {
    let home = std::env::var_os("RUSTUP_HOME").map(PathBuf::from)?;
    rustup_home_diagnosis(&home).map(|detail| Check::warn("rustup-home", detail))
}

/// Inspects a rustup home directory; `Some(detail)` when it has no
/// `default_toolchain` configured. Split from the env read so the
/// verdict is unit-testable.
fn rustup_home_diagnosis(home: &Path) -> Option<String> {
    let settings = fs::read_to_string(home.join("settings.toml")).unwrap_or_default();
    if settings
        .lines()
        .any(|line| line.trim_start().starts_with("default_toolchain"))
    {
        return None;
    }
    let toolchains = fs::read_dir(home.join("toolchains")).map_or(0, |entries| {
        entries.filter_map(std::result::Result::ok).count()
    });
    Some(format!(
        "RUSTUP_HOME={} has no default toolchain ({toolchains} installed); \
         if cargo/rustc are rustup proxies this is why `cargo --version` fails — \
         run `rustup default stable` in this environment or align RUSTUP_HOME \
         with your real toolchain",
        home.display()
    ))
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
                    "; conflicting `atc` in PATH: {}",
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

/// Scans `path_dirs` for `atc`-named executables. Returns whether the
/// running binary itself is on PATH plus every other `atc*` file that
/// would shadow or be shadowed (on Windows this covers PATHEXT
/// siblings like `atc.bat`, `atc.cmd`, `atc.ps1`).
fn path_scan(path_dirs: &[PathBuf], exe: &Path) -> (bool, Vec<String>) {
    let Some(exe_name) = exe.file_name().and_then(|n| n.to_str()) else {
        return (false, Vec::new());
    };
    let stem = exe_name.split('.').next().unwrap_or(exe_name);
    // PATHEXT siblings that can shadow `atc.exe` in cmd/PowerShell.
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

fn network_check() -> Check {
    // Shared bounded fetch: bounded DNS pool + total body deadline,
    // so a trickling response cannot hang `atc doctor`.
    match crate::http::fetch_text(ATCODER_BASE, Duration::from_secs(10)) {
        Ok(_) => Check::ok("network", ATCODER_BASE.to_owned()),
        Err(e) => Check::warn("network", format!("{ATCODER_BASE}: {e}")),
    }
}

/// Cap for every diagnostic subprocess (`--version` probes, the
/// PowerShell alias check): a shim that blocks on network or a
/// lock must not hang `atc doctor` (or the TUI Doctor job) forever.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// `Command::output` with a hard deadline: polls `try_wait` and
/// kills the child on expiry. `Ok(None)` means timed out; spawn
/// errors propagate as `Err`.
fn output_bounded(cmd: &mut Command, cap: Duration) -> std::io::Result<Option<Output>> {
    use std::io::Read;
    fn drain(
        pipe: impl Read + Send + 'static,
    ) -> std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let result = pipe
                .take(1024 * 1024)
                .read_to_end(&mut bytes)
                .map(|_| bytes);
            let _ = tx.send(result);
        });
        rx
    }
    let deadline = Instant::now() + cap;
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let stdout = drain(child.stdout.take().expect("piped stdout"));
    let stderr = drain(child.stderr.take().expect("piped stderr"));
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let remaining = || deadline.saturating_duration_since(Instant::now());
                let Ok(stdout) = stdout.recv_timeout(remaining()) else {
                    return Ok(None);
                };
                let Ok(stderr) = stderr.recv_timeout(remaining()) else {
                    return Ok(None);
                };
                return Ok(Some(Output {
                    status,
                    stdout: stdout?,
                    stderr: stderr?,
                }));
            }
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
    match output_bounded(
        without_tool_install(Command::new(name).args(args)),
        PROBE_TIMEOUT,
    ) {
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

fn without_tool_install(cmd: &mut Command) -> &mut Command {
    cmd.env("RUSTUP_AUTO_INSTALL", "0")
        .env("MISE_AUTO_INSTALL", "false")
        .env("CARGO_NET_OFFLINE", "true")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_scan_finds_own_binary_and_conflicts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let own = dir.path().join("atc");
        std::fs::write(&own, b"").expect("write own");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let other = dir.path().join("atc-other");
        std::fs::write(&other, b"").expect("write other");
        let (own_on_path, conflicts) = path_scan(&[dir.path().to_path_buf()], &own);
        assert!(own_on_path);
        // `atc-other` does not match the `atc` name on unix; on Windows
        // only exact PATHEXT siblings count, so still no conflict.
        assert_eq!(conflicts, Vec::<String>::new());
    }

    #[test]
    fn path_scan_reports_duplicate_atc() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir2 = tempfile::tempdir().expect("tempdir2");
        let own = dir.path().join("atc");
        let dup = dir2.path().join("atc");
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
    fn rustup_home_diagnosis_flags_home_without_default() {
        // Empty/missing home — the mise `[env]` redirection case.
        let dir = tempfile::tempdir().expect("tempdir");
        let detail = rustup_home_diagnosis(dir.path()).expect("must diagnose");
        assert!(detail.contains("no default toolchain"));
        assert!(detail.contains("rustup default stable"));
        // A configured default toolchain is healthy — silent.
        std::fs::write(
            dir.path().join("settings.toml"),
            "default_toolchain = \"stable-x86_64-pc-windows-msvc\"\n",
        )
        .expect("write settings");
        assert!(rustup_home_diagnosis(dir.path()).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn output_bounded_limits_inherited_pipes() {
        let result = output_bounded(
            Command::new("sh").args(["-c", "sleep 3 &"]),
            Duration::from_millis(250),
        )
        .unwrap();
        assert!(result.is_none());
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
