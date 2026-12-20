//! `ac login`: browser handoff via the loopback bridge + MV3
//! extension. Opens `AtCoder`'s login page with a pairing fragment; the
//! extension delivers `REVEL_SESSION` back to the bridge.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;

use crate::atcoder;
use crate::bridge::Bridge;
use crate::browser;
use crate::commands::emit;
use crate::error::{AppError, Result};
use crate::http::Client;
use crate::state::{Project, require_project};
use crate::ui::Ui;

/// Seconds the CLI waits for the browser handoff.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
/// Pairing credentials do not expire (bridge reuses port+token).
const PAIRING_TTL_SECS: u64 = 0;

/// Runs `ac login`.
///
/// # Errors
///
/// Missing project, bridge/browser failures, rejected session.
pub fn run(json: bool) -> Result<()> {
    let ui = Ui::detect(json);
    let project = require_project()?;
    let spinner = ui.spinner("starting login");
    let account = login_flow(
        &project,
        &|url, port, extension_dir| {
            if !json {
                println!("bridge: 127.0.0.1:{port}");
                println!("pairing URL (open in your browser):\n{}", ui.link(url, url));
                println!("extension files: {}", extension_dir.display());
                println!(
                    "if the ac extension is not loaded yet: chrome://extensions → Developer mode → Load unpacked → select the directory above"
                );
                println!("sign in on AtCoder; ac picks up the session automatically…");
            }
        },
        &|phase| {
            if json {
                return;
            }
            if let Some(rest) = phase.strip_prefix("note: ") {
                spinner.println(rest);
            } else {
                spinner.set_phase(phase);
            }
        },
    )?;
    spinner.finish();
    emit(
        json,
        &json!({ "account": account, "authenticated": true }),
        || match &account {
            Some(name) => println!("{}", ui.ok(&format!("logged in as {name}"))),
            None => println!("{}", ui.ok("logged in")),
        },
    );
    Ok(())
}

/// Core login flow shared by the CLI and the TUI worker.
///
/// `on_pairing` fires once the bridge is up with the pairing URL and
/// the exported extension directory; `phase` receives progress text.
/// Returns the authenticated account name when known.
///
/// # Errors
///
/// Bridge/browser failures, rejected session.
pub(crate) fn login_flow(
    project: &Project,
    on_pairing: &(dyn Fn(&str, u16, &PathBuf) + Sync),
    phase: &(dyn Fn(&str) + Sync),
) -> Result<Option<String>> {
    let writer = crate::activity::ActivityWriter::begin(project, "login", None);
    let result = login_flow_inner(
        project,
        &|url, port, dir| {
            writer.notice(&format!("login pairing URL: {url}"));
            on_pairing(url, port, dir);
        },
        &|text| {
            if let Some(rest) = text.strip_prefix("note: ") {
                writer.notice(rest);
            } else {
                writer.phase(text);
            }
            phase(text);
        },
    );
    if let Err(err) = &result {
        writer.set_error(&err.to_string());
    }
    writer.finish();
    result
}

/// Untracked login body; see [`login_flow`].
fn login_flow_inner(
    project: &Project,
    on_pairing: &(dyn Fn(&str, u16, &PathBuf) + Sync),
    phase: &(dyn Fn(&str) + Sync),
) -> Result<Option<String>> {
    let extension_dir = browser::export_extension(project)?;
    let bridge = Bridge::start(project)?;
    let url = browser::login_url(
        bridge.info().port,
        &bridge.info().service_token,
        PAIRING_TTL_SECS,
    );

    on_pairing(&url, bridge.info().port, &extension_dir);
    if let Err(err) = browser::open_url(&url) {
        phase(&format!(
            "note: could not open a browser automatically ({err}); open the pairing URL manually"
        ));
    }

    phase("waiting for sign-in in the browser");
    let session = bridge.wait_import(LOGIN_TIMEOUT)?;
    let client = Client::new(project.clone());
    let persisted = client.import_session(&session)?;
    let (state, account) = atcoder::check_session(&client)?;
    if state != crate::http::AuthState::Authenticated {
        return Err(AppError::usage(
            "session import succeeded but /settings is not authenticated; try `ac login` again",
        ));
    }
    // Bind the handle to the generation the client ended on (a
    // rotation during `check_session` may have advanced it); a
    // concurrent login/logout makes this a no-op, not a wrong attach.
    if let Some(name) = account.as_deref().filter(|_| !persisted.is_empty()) {
        let expected = client
            .credential_generation()
            .unwrap_or_else(|| persisted.clone());
        let _ = crate::state::attach_session_handle(project, name, &expected);
    }
    Ok(account)
}
