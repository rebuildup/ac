//! Project-scoped `ac doctor` checks: workspace, config, session,
//! bridge, extension, state dir, and the live `AtCoder` probe.
//! Split from `doctor.rs` to keep each file under the line gate.

use std::path::PathBuf;

use super::Check;
use crate::http::{AuthState, Client};
use crate::state::{Project, find_project, load_bridge, load_session};

pub(super) fn project_checks() -> Vec<Check> {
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
        config_check(project),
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

/// `.ac/config.json` sanity: `load_config` silently falls back to
/// defaults on malformed JSON and unknown enum-ish values, so a
/// hand-edited typo (e.g. `build_profile: "releas"` silently building
/// `dev`) would otherwise go unnoticed.
fn config_check(project: &Project) -> Check {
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
