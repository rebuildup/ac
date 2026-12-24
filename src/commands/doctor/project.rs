//! WorkspaceRoot-scoped `atc doctor` checks: workspace, config, session,
//! bridge, extension, state dir, and the live `AtCoder` probe.
//! Split from `doctor.rs` to keep each file under the line gate.

use std::path::PathBuf;

use super::Check;
use crate::http::{AuthState, Client};
use crate::state::{WorkspaceRoot, load_bridge, load_session};
use crate::workspace::find_root;

pub(super) fn project_checks() -> Vec<Check> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    match find_root(&cwd) {
        Some(project) => project_detail_checks(&project),
        None => vec![Check::fail(
            "project",
            "not inside an atc workspace; run `atc init` first".to_owned(),
        )],
    }
}

fn project_detail_checks(project: &WorkspaceRoot) -> Vec<Check> {
    let mut checks = vec![
        Check::ok("project", project.root.display().to_string()),
        contest_checks(project),
        config_check(project),
        if load_session(project).is_some() {
            Check::ok("session", "credential stored".to_owned())
        } else {
            Check::warn("session", "not logged in (run `atc login`)".to_owned())
        },
        match load_bridge(project) {
            Some(info) => Check::ok("bridge", format!("127.0.0.1:{} configured", info.port)),
            None => Check::warn("bridge", "no bridge.json yet".to_owned()),
        },
        extension_check(project),
        atc_dir_check(project),
    ];
    if load_session(project).is_some() {
        checks.push(atcoder_check(project));
    }
    checks
}

/// Contest-package sanity: `atc` no longer owns a root `Cargo.toml` —
/// each contest directory is its own package. Warn when none exist
/// yet (fresh `atc init`) and when a package manifest is missing.
fn contest_checks(project: &WorkspaceRoot) -> Check {
    let contests = crate::workspace::list_contests(project);
    if contests.is_empty() {
        return Check::warn(
            "workspace",
            "no contest packages yet; run `atc join <contest>`".to_owned(),
        );
    }
    let missing: Vec<String> = contests
        .iter()
        .filter(|c| !c.manifest().is_file())
        .map(|c| c.name.clone())
        .collect();
    if missing.is_empty() {
        Check::ok(
            "workspace",
            format!("{} contest package(s)", contests.len()),
        )
    } else {
        Check::warn(
            "workspace",
            format!(
                "contest package(s) missing Cargo.toml: {}",
                missing.join(", ")
            ),
        )
    }
}

/// `.atc/config.json` sanity: `load_config` silently falls back to
/// defaults on malformed JSON and unknown enum-ish values, so a
/// hand-edited typo (e.g. `build_profile: "releas"` silently building
/// `dev`) would otherwise go unnoticed.
fn config_check(project: &WorkspaceRoot) -> Check {
    let path = project.config_file();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Check::ok("config", "defaults (no config.json)".to_owned());
    };
    let value: serde_json::Value = match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(value) if value.is_object() => value,
        Ok(_) => {
            return Check::warn(
                "config",
                format!("{} is not an object; defaults in use", path.display()),
            );
        }
        Err(e) => {
            return Check::warn(
                "config",
                format!("{} malformed ({e}); defaults in use", path.display()),
            );
        }
    };
    let mut unknown = Vec::new();
    for (key, allowed) in [
        ("build_profile", &["debug", "release"][..]),
        ("theme", &["dark", "high_contrast", "minimal"][..]),
        ("density", &["auto", "compact", "wide"][..]),
    ] {
        if let Some(v) = value.get(key).and_then(serde_json::Value::as_str) {
            if !allowed.contains(&v) {
                unknown.push(format!("{key} `{v}`"));
            }
        }
    }
    if unknown.is_empty() {
        Check::ok("config", path.display().to_string())
    } else {
        Check::warn(
            "config",
            format!(
                "{}: unrecognized {} (defaults apply)",
                path.display(),
                unknown.join(", ")
            ),
        )
    }
}

fn extension_check(project: &WorkspaceRoot) -> Check {
    let manifest = project.atc_dir().join("browser-extension/manifest.json");
    if manifest.is_file() {
        Check::ok(
            "extension",
            "exported under .atc/browser-extension".to_owned(),
        )
    } else {
        Check::warn(
            "extension",
            "not exported (run `atc login` once)".to_owned(),
        )
    }
}

fn atc_dir_check(project: &WorkspaceRoot) -> Check {
    let probe = project.atc_dir().join(".write-probe");
    if let Err(e) = project.check_state_path(&probe) {
        return Check::fail(
            "state-dir",
            format!("{} unsafe: {e}", project.atc_dir().display()),
        );
    }
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            Check::ok(
                "state-dir",
                format!("{} writable", project.atc_dir().display()),
            )
        }
        Err(e) => Check::fail(
            "state-dir",
            format!("{} not writable: {e}", project.atc_dir().display()),
        ),
    }
}

fn atcoder_check(project: &WorkspaceRoot) -> Check {
    let client = Client::new(project.clone());
    match client.check_session() {
        Ok((AuthState::Authenticated, _)) => Check::ok("atcoder", "session live".to_owned()),
        Ok(_) => Check::warn("atcoder", "session rejected; run `atc login`".to_owned()),
        Err(e) => Check::warn("atcoder", format!("check failed: {e}")),
    }
}
