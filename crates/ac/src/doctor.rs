//! `ac doctor`: environment diagnostics.
//!
//! Reports external tool availability, daemon reachability (probed,
//! never spawned), live session count, and data-directory writability.
//! `--json` emits the full report as one JSON document; the human
//! rendering is the aligned text report.

use std::process::Command;

use serde_json::{Value, json};

use crate::client;
use crate::output::{self, Output};
use crate::proto;

/// Tool probes: label → argv whose first line is the version string.
const TOOLS: &[(&str, &[&str])] = &[
    ("rustc", &["rustc", "--version"]),
    ("cargo", &["cargo", "--version"]),
    ("g++", &["g++", "--version"]),
    ("cargo-compete", &["cargo", "compete", "--version"]),
    ("worktrunk (wt)", &["wt", "--version"]),
    ("gh", &["gh", "--version"]),
    ("bun", &["bun", "--version"]),
    ("mise", &["mise", "--version"]),
];

/// Runs the diagnostics and emits the report.
pub fn run(output: Output) {
    output::emit(output, &build_report(), render_human);
}

fn build_report() -> Value {
    let tools = TOOLS
        .iter()
        .map(|(label, argv)| {
            let entry = match Command::new(argv[0]).args(&argv[1..]).output() {
                Ok(out) if out.status.success() => {
                    let text = String::from_utf8_lossy(&out.stdout);
                    json!({
                        "available": true,
                        "version": text.lines().next().unwrap_or("").trim(),
                    })
                }
                _ => json!({ "available": false }),
            };
            ((*label).to_string(), entry)
        })
        .collect::<serde_json::Map<_, _>>();

    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "tools": Value::Object(tools),
        "daemon": daemon_report(),
        "auth": auth_report(),
        "analysis": analysis_report(),
        "data_dir": data_dir_report(),
        "dropbox": dropbox_report(),
    })
}

/// Static-analysis cores probe (#157): `ac-spec`, `ac-max`, `ac-iogen`,
/// and `ac-analysis` are compiled into the binary — pure Rust with no
/// external tool dependencies, so availability is a build fact, not an
/// environment probe. `io.generate --style proconio` output is the only
/// path that references an external crate, and only in generated code.
fn analysis_report() -> Value {
    json!({
        "cores": ["ac-spec", "ac-max", "ac-iogen", "ac-analysis"],
        "external_tools": [],
        "note": "compiled in; no external tools required",
    })
}

/// Dropbox token probe (#100): presence and file-mode check only —
/// the token value is never read into the report.
fn dropbox_report() -> Value {
    let project = match ac_services::paths::ProjectPaths::resolve_current() {
        Ok(project) => project,
        Err(err) => return json!({ "configured": false, "error": err.to_string() }),
    };
    let path = crate::dropbox::token_path(&project.data.dir);
    match crate::dropbox::load_token(&path) {
        Ok(_) => {
            // No group/other permission bits == mode 0600 or stricter.
            let mode_ok = std::fs::metadata(&path).is_ok_and(|meta| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode().trailing_zeros() >= 6
                }
                #[cfg(not(unix))]
                {
                    let _ = meta;
                    true
                }
            });
            json!({
                "configured": true,
                "path": path,
                "mode_ok": mode_ok,
            })
        }
        Err(crate::dropbox::TokenError::Missing(_)) => {
            json!({ "configured": false, "path": path })
        }
        Err(err) => json!({
            "configured": false,
            "path": path,
            "error": err.to_string(),
        }),
    }
}

/// Auth probe (#73): credential-store reachability and stored-session
/// presence — state only, cookie values are never read into the
/// report. When the daemon is already running its `auth.status`
/// answer is included; the probe never spawns it.
fn auth_report() -> Value {
    // The credential store is a project-local file (ADR-0019): plain
    // local I/O that cannot block on an OS authorization prompt, so a
    // broken store surfaces as an error instead of hanging `doctor`.
    let credential = match ac_services::paths::ProjectPaths::resolve_current() {
        Ok(project) => {
            let store =
                ac_network::LocalCredentialStore::new(project.data.session_credential_file());
            let mut credential = match ac_network::CredentialStore::load(&store) {
                Ok(Some(_)) => json!({ "backend": "project-local", "stored": true }),
                Ok(None) => json!({ "backend": "project-local", "stored": false }),
                Err(err) => {
                    json!({ "backend": "project-local", "stored": false, "error": err })
                }
            };
            // `ac login` exports the bundled extension into the project
            // on every run; presence of the manifest means the files a
            // browser needs for load-unpacked are already staged.
            let extension_dir = project
                .data
                .dir
                .join(crate::browser::auth::EXTENSION_DIR_NAME);
            credential["extension"] = json!({
                "dir": extension_dir,
                "files_ready": extension_dir.join("manifest.json").is_file(),
            });
            credential
        }
        Err(err) => json!({
            "backend": "project-local",
            "stored": false,
            "error": err.to_string(),
        }),
    };
    let daemon = match client::probe_call(proto::AUTH_STATUS, Value::Null) {
        Ok(Some(status)) => status,
        Ok(None) => Value::Null,
        Err(err) => json!({ "error": err.to_string() }),
    };
    let mut report = credential;
    report["daemon"] = daemon;
    report
}

/// Daemon reachability via a non-spawning probe; includes the live
/// session count when the daemon answers.
fn daemon_report() -> Value {
    match client::probe_call(proto::PING, Value::Null) {
        Ok(Some(pong)) => {
            let sessions = client::probe_call(proto::SESSION_LIST, Value::Null)
                .ok()
                .flatten()
                .and_then(|v| serde_json::from_value::<proto::SessionList>(v).ok())
                .map(|list| list.sessions.len());
            json!({
                "running": true,
                "version": pong["version"],
                "build": pong["build"],
                "client_version": env!("CARGO_PKG_VERSION"),
                "client_build": client::BUILD_ID,
                "stale": client::daemon_version_stale(pong["version"].as_str())
                    || client::daemon_build_stale(pong["build"].as_str()),
                "pid": pong["pid"],
                "sessions": sessions,
                "state": pong["state"],
                "state_root_mismatch": client::daemon_state_root_mismatch(&pong),
            })
        }
        Ok(None) => json!({ "running": false }),
        Err(err) => json!({ "running": false, "error": err.to_string() }),
    }
}

/// Project and data-directory resolution and writability. `ensure_dir`
/// creates the `.ac` data dirs when missing for an already-initialized
/// project; it never initializes a project root by itself.
fn data_dir_report() -> Value {
    let project = match ac_services::paths::ProjectPaths::resolve_current() {
        Ok(project) => project,
        Err(err) => return json!({ "error": err.to_string() }),
    };
    match project.data.ensure_dir() {
        Ok(()) => json!({
            "project_root": project.root,
            "path": project.data.dir,
            "writable": true,
            "database": project.data.database,
        }),
        Err(err) => json!({
            "project_root": project.root,
            "path": project.data.dir,
            "writable": false,
            "error": err.to_string(),
        }),
    }
}

/// Auth section of the human report: project-local credential store
/// state, staged browser-extension files, and the live daemon probe.
fn render_auth(report: &Value) {
    println!("auth:");
    let auth = &report["auth"];
    if let Some(err) = auth["error"].as_str() {
        println!("  credential store error: {err}");
    } else {
        println!(
            "  credential store: {} (session stored: {})",
            auth["backend"].as_str().unwrap_or("?"),
            if auth["stored"].as_bool() == Some(true) {
                "yes"
            } else {
                "no"
            }
        );
    }
    if let Some(extension) = auth.get("extension") {
        let dir = extension["dir"].as_str().unwrap_or("?");
        if extension["files_ready"].as_bool() == Some(true) {
            println!("  browser extension files: ready ({dir})");
        } else {
            println!("  browser extension files: not prepared — `ac login` stages them at {dir}");
        }
    }
    render_auth_daemon(report);
}

fn render_human(report: &Value) {
    println!("ac {}", report["version"].as_str().unwrap_or("?"));
    println!();

    println!("external tools:");
    if let Some(tools) = report["tools"].as_object() {
        let width = tools.keys().map(String::len).max().unwrap_or(0);
        for (label, entry) in tools {
            if entry["available"].as_bool() == Some(true) {
                println!(
                    "  {label:<width$}  {}",
                    entry["version"].as_str().unwrap_or(""),
                    width = width
                );
            } else {
                println!("  {label:<width$}  not found");
            }
        }
    }
    println!();

    println!("daemon:");
    let daemon = &report["daemon"];
    if daemon["running"].as_bool() == Some(true) {
        let sessions = daemon["sessions"]
            .as_u64()
            .map_or_else(|| "?".to_string(), |n| n.to_string());
        println!(
            "  running (v{}, pid {}, sessions: {})",
            daemon["version"].as_str().unwrap_or("?"),
            daemon["pid"],
            sessions
        );
        if daemon["stale"].as_bool() == Some(true) {
            println!(
                "  note: daemon is stale (v{} vs client v{}); run `ac daemon restart`",
                daemon["version"].as_str().unwrap_or("?"),
                daemon["client_version"].as_str().unwrap_or("?")
            );
        }
    } else if let Some(err) = daemon["error"].as_str() {
        println!("  not running ({err})");
    } else {
        println!("  not running");
    }
    println!();

    render_auth(report);
    println!();
    render_analysis(report);
    println!();

    println!("dropbox token:");
    let dropbox = &report["dropbox"];
    if dropbox["configured"].as_bool() == Some(true) {
        let mode = if dropbox["mode_ok"].as_bool() == Some(false) {
            " (warning: file permissions are wider than 0600)"
        } else {
            ""
        };
        println!(
            "  configured at {}{}",
            dropbox["path"].as_str().unwrap_or("?"),
            mode
        );
    } else if let Some(err) = dropbox["error"].as_str() {
        println!("  error: {err}");
    } else {
        println!("  not configured (needed by `ac problem system-cases`; see docs/cli.md)");
    }
    println!();

    println!("data directory:");
    let dir = &report["data_dir"];
    if let Some(path) = dir["path"].as_str() {
        if dir["writable"].as_bool() == Some(true) {
            println!("  {path} (writable)");
        } else {
            println!(
                "  {path} (not writable: {})",
                dir["error"].as_str().unwrap_or("?")
            );
        }
    } else {
        println!("  unavailable: {}", dir["error"].as_str().unwrap_or("?"));
    }
}

/// Renders the `analysis` probe: the static-analysis cores are
/// compiled into the binary, so the line is informational.
fn render_analysis(report: &Value) {
    println!("static analysis:");
    let cores = report["analysis"]["cores"]
        .as_array()
        .map(|cores| {
            cores
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    println!("  cores: {cores} (built-in, no external tools)");
}

/// Renders the `auth.daemon` probe result. A live-but-stale daemon is
/// the common cause of probe failures like `unknown auth.status` (#86).
fn render_auth_daemon(report: &Value) {
    let daemon = &report["auth"]["daemon"];
    if daemon.is_null() {
        println!("  daemon: not running");
    } else if let Some(err) = daemon["error"].as_str() {
        if report["daemon"]["stale"].as_bool() == Some(true) {
            println!(
                "  daemon: probe failed ({err}); daemon may be stale — run `ac daemon restart`"
            );
        } else {
            println!("  daemon: probe failed ({err})");
        }
    } else {
        let live = &daemon["live"];
        let live_label = if live["ok"].as_bool() == Some(true) {
            live["state"].as_str().unwrap_or("?").to_string()
        } else {
            format!("check failed ({})", live["error"].as_str().unwrap_or("?"))
        };
        println!(
            "  daemon: state={} stored={} live={}",
            daemon["state"].as_str().unwrap_or("?"),
            if daemon["stored"].as_bool() == Some(true) {
                "yes"
            } else {
                "no"
            },
            live_label
        );
    }
}
