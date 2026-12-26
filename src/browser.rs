//! Browser handoff: pairing URL, default-browser launch, and
//! exporting the bundled MV3 extension into `.atc/browser-extension/`.

use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{AppError, Result};

mod extension;
#[cfg(test)]
mod tests;

pub use extension::export_extension;
pub(crate) use extension::extension_files;

/// Login pairing fragment value: `atc-login=<port>.<token>.<expiresAtMs>`.
/// `ttl_secs == 0` yields `expiresAtMs = 0` (no expiry) — the bridge
/// reuses port+token across runs, so credentials stay valid.
#[must_use]
pub fn pairing_fragment(port: u16, token: &str, ttl_secs: u64) -> String {
    let expires = if ttl_secs == 0 {
        0
    } else {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        now_ms.saturating_add(ttl_secs.saturating_mul(1000))
    };
    format!("atc-login={port}.{token}.{expires}")
}

/// Full login URL carrying the pairing fragments: the one-time
/// `atc-login` session pairing (bound to `trial`), the `atc-trial`
/// attempt capability the extension echoes back with the session
/// import, the persistent `atc-service` Turnstile pairing, and the
/// read-only `atc-state` pairing (same port+token while
/// `bridge.json` is stable).
#[must_use]
pub fn login_url(port: u16, token: &str, state_token: &str, ttl_secs: u64, trial: &str) -> String {
    format!(
        "https://atcoder.jp/login#{}&atc-trial={trial}&atc-service={port}.{token}&atc-state={port}.{state_token}",
        pairing_fragment(port, token, ttl_secs)
    )
}

/// `atc-turnstile=<port>.<token>` wake-up fragment for the submit
/// URL, plus the read-only `atc-state=<port>.<token>` pairing so a
/// submit-only flow still arms state polling.
#[must_use]
pub fn turnstile_fragment(port: u16, token: &str, state_token: &str) -> String {
    format!("atc-turnstile={port}.{token}&atc-state={port}.{state_token}")
}

/// Best-effort default-browser name for doctor output.
#[must_use]
pub fn detect_browser() -> &'static str {
    if cfg!(target_os = "macos") {
        for (app, name) in [
            ("Google Chrome", "Google Chrome"),
            ("Chromium", "Chromium"),
            ("Microsoft Edge", "Microsoft Edge"),
            ("Safari", "Safari"),
            ("Firefox", "Firefox"),
            ("Brave Browser", "Brave"),
            ("Arc", "Arc"),
        ] {
            if Path::new(&format!("/Applications/{app}.app")).exists() {
                return name;
            }
        }
        return "Safari";
    }
    "default browser"
}

/// Opens `url` in the platform default browser.
///
/// # Errors
///
/// When no opener exists or it fails to launch.
pub fn open_url(url: &str) -> Result<()> {
    let (program, args) = open_argv(url);
    Command::new(program)
        .args(&args)
        .spawn()
        .map_err(|e| AppError::env(format!("cannot open browser ({program}): {e}")))?;
    Ok(())
}

/// `(program, args)` used by [`open_url`]. Split out so the Windows
/// argument shape is unit-testable.
fn open_argv(url: &str) -> (&'static str, Vec<String>) {
    if cfg!(target_os = "macos") {
        ("open", vec![url.to_owned()])
    } else if cfg!(windows) {
        windows_open_argv(url)
    } else {
        ("xdg-open", vec![url.to_owned()])
    }
}

/// Windows opener: `rundll32 url.dll,FileProtocolHandler` hands the
/// URL to the shell's URL association without a cmd/powershell layer,
/// so `#` fragments and `&` separators survive verbatim. `cmd /c
/// start` reparses the command line and splits on unquoted `&`.
fn windows_open_argv(url: &str) -> (&'static str, Vec<String>) {
    (
        "rundll32",
        vec!["url.dll,FileProtocolHandler".to_owned(), url.to_owned()],
    )
}
