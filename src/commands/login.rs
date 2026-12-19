//! `ac login`: browser handoff via the loopback bridge + MV3
//! extension. Opens `AtCoder`'s login page with a pairing fragment; the
//! extension delivers `REVEL_SESSION` back to the bridge.

use std::time::Duration;

use serde_json::json;

use crate::atcoder;
use crate::bridge::Bridge;
use crate::browser;
use crate::commands::emit;
use crate::error::{AppError, Result};
use crate::http::Client;
use crate::state::require_project;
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
    let extension_dir = browser::export_extension(&project)?;
    let bridge = Bridge::start(&project)?;
    let url = browser::login_url(
        bridge.info().port,
        &bridge.info().service_token,
        PAIRING_TTL_SECS,
    );

    if !json {
        println!("bridge: 127.0.0.1:{}", bridge.info().port);
        println!(
            "pairing URL (open in your browser):\n{}",
            ui.link(&url, &url)
        );
        println!("extension files: {}", extension_dir.display());
        println!(
            "if the ac extension is not loaded yet: chrome://extensions → Developer mode → Load unpacked → select the directory above"
        );
        println!("sign in on AtCoder; ac picks up the session automatically…");
    }
    if let Err(err) = browser::open_url(&url) {
        if !json {
            eprintln!(
                "note: could not open a browser automatically ({err}); open the URL above manually"
            );
        }
    }

    let spinner = ui.spinner("waiting for sign-in in the browser");
    let session = bridge.wait_import(LOGIN_TIMEOUT)?;
    spinner.finish();
    let client = Client::new(project);
    client.import_session(&session)?;
    let (state, account) = atcoder::check_session(&client)?;
    if state != crate::http::AuthState::Authenticated {
        return Err(AppError::usage(
            "session import succeeded but /settings is not authenticated; try `ac login` again",
        ));
    }
    let value = json!({
        "account": account,
        "authenticated": true,
    });
    emit(json, &value, || match account {
        Some(name) => println!("{}", ui.ok(&format!("logged in as {name}"))),
        None => println!("{}", ui.ok("logged in")),
    });
    Ok(())
}
