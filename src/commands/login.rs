//! `atc login`: browser handoff via the loopback bridge + MV3
//! extension. Opens `AtCoder`'s login page with a pairing fragment; the
//! extension delivers `REVEL_SESSION` back to the bridge.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;

use crate::atcoder;
use crate::browser;
use crate::commands::emit;
use crate::error::{AppError, Result};
use crate::http::Client;
use crate::state::WorkspaceRoot;
use crate::ui::Ui;

/// Seconds the CLI waits for the browser handoff.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
/// Pairing credentials do not expire (bridge reuses port+token).
const PAIRING_TTL_SECS: u64 = 0;

const MANUAL_HINT: &str =
    "note: if the browser did not open, cancel and run `atc login --show-pairing-url`";

/// Runs `atc login`.
///
/// # Errors
///
/// Missing project, bridge/browser failures, rejected session.
pub fn run(show_pairing_url: bool, json: bool) -> Result<()> {
    if show_pairing_url && json {
        return Err(AppError::usage(
            "--show-pairing-url requires interactive text output",
        ));
    }
    let ui = Ui::detect(json);
    let project = crate::workspace::require_root()?;
    let spinner = ui.spinner("starting login");
    let account = login_flow(
        &project,
        show_pairing_url,
        &|url, port, extension_dir| {
            if !json {
                println!("bridge: 127.0.0.1:{port}");
                if let Some(notice) = pairing_notice(show_pairing_url, url, ui) {
                    println!("{notice}");
                }
                println!("extension files: {}", extension_dir.display());
                println!(
                    "if the atc extension is not loaded yet: chrome://extensions → Developer mode → Load unpacked → select the directory above"
                );
                println!("sign in on AtCoder; atc picks up the session automatically…");
            }
        },
        &|phase| {
            if json {
                if phase == MANUAL_HINT {
                    eprintln!("{MANUAL_HINT}");
                }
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

fn pairing_notice(show: bool, url: &str, ui: Ui) -> Option<String> {
    show.then(|| {
        format!(
            "private pairing URL (open in your browser only; do not share):\n{}",
            ui.link(url, url)
        )
    })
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
    project: &WorkspaceRoot,
    allow_manual: bool,
    on_pairing: &(dyn Fn(&str, u16, &PathBuf) + Sync),
    phase: &(dyn Fn(&str) + Sync),
) -> Result<Option<String>> {
    let writer = crate::activity::ActivityWriter::begin(project, "login", None);
    let result = login_flow_inner(project, allow_manual, on_pairing, &|text| {
        if let Some(rest) = text.strip_prefix("note: ") {
            writer.notice(rest);
        } else {
            writer.phase(text);
        }
        phase(text);
    });
    if let Err(err) = &result {
        writer.set_error(&err.to_string());
    }
    writer.finish();
    result
}

/// Untracked login body; see [`login_flow`].
fn login_flow_inner(
    project: &WorkspaceRoot,
    allow_manual: bool,
    on_pairing: &(dyn Fn(&str, u16, &PathBuf) + Sync),
    phase: &(dyn Fn(&str) + Sync),
) -> Result<Option<String>> {
    let extension_dir = browser::export_extension(project)?;
    // The slot may be Remote when another `atc` process (e.g. a
    // resident TUI) already serves this project's bridge: the
    // pairing URL still works because the extension delivers the
    // session to that bridge, and we collect it via `/auth/session`.
    let slot = crate::bridge::ensure(project)?;
    let port = slot.info().port;
    // Mint the attempt's trial *before* the pairing URL is published:
    // the id travels inside the URL, the extension echoes it back
    // with the session import, and only this attempt can read the
    // delivered session. Minting after `on_pairing` could exclude
    // the very import this login is waiting for.
    let trial = match slot.owned() {
        Some(bridge) => bridge.begin_login()?,
        None => slot.info().session_begin_remote()?,
    };
    let info = slot.info().clone();
    let url = browser::login_url(
        info.port,
        &info.service_token,
        &info.state_token,
        PAIRING_TTL_SECS,
        &trial,
    );

    on_pairing(&url, port, &extension_dir);
    if let Err(err) = browser::open_url(&url) {
        if !allow_manual {
            return Err(AppError::env(format!(
                "could not open the browser ({err}); run `atc login --show-pairing-url` for manual pairing"
            )));
        }
        phase("note: open the displayed private pairing URL in your browser");
    }

    if !allow_manual {
        phase(MANUAL_HINT);
    }
    phase("waiting for sign-in in the browser");
    let session = match slot.owned() {
        Some(bridge) => bridge.wait_login(&trial, LOGIN_TIMEOUT)?,
        None => slot.info().wait_imported_remote(&trial, LOGIN_TIMEOUT)?,
    };
    let client = Client::new(project.clone());
    let generation = client.import_session(&session)?;
    // The session was adopted: consume the trial so its delivery
    // can never be re-fetched (a lost ack just expires with the
    // trial TTL — the attempt already succeeded).
    match slot.owned() {
        Some(bridge) => bridge.ack_login(&trial),
        None => slot.info().session_ack_remote(&trial),
    }
    let (state, account) = atcoder::check_session(&client)?;
    if state != crate::http::AuthState::Authenticated {
        return Err(AppError::usage(
            "session import succeeded but /settings is not authenticated; try `atc login` again",
        ));
    }
    // Attach the resolved handle only while this login's generation
    // is still current — a concurrent login/logout wins otherwise.
    if let (Some(name), Some(generation)) = (&account, &generation) {
        let _ = crate::state::save_session_handle_for_generation(
            project,
            name,
            Some(generation.as_str()),
        );
    }
    Ok(account)
}

#[cfg(test)]
mod tests {
    #[test]
    fn private_pairing_url_requires_an_explicit_request() {
        let url = "https://atcoder.jp/login#private-pairing-fixture";
        let ui = crate::ui::Ui::forced(false, false);
        assert!(super::pairing_notice(false, url, ui).is_none());
        let shown = super::pairing_notice(true, url, ui).unwrap();
        assert!(shown.contains(url) && shown.contains("do not share"));
    }
}
