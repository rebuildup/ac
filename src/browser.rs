//! Browser handoff: pairing URL, default-browser launch, and
//! exporting the bundled MV3 extension into `.ac/browser-extension/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{AppError, Result, io};
use crate::state::Project;

/// Extension files embedded in the binary.
const EXTENSION_FILES: &[(&str, &str)] = &[
    ("manifest.json", include_str!("resources/manifest.json")),
    ("background.js", include_str!("resources/background.js")),
    ("content.js", include_str!("resources/content.js")),
];

/// Login pairing fragment value: `ac-login=<port>.<token>.<expiresAtMs>`.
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
    format!("ac-login={port}.{token}.{expires}")
}

/// Full login URL carrying the pairing fragments: the one-time
/// `ac-login` session pairing plus the persistent `ac-service`
/// Turnstile pairing (same port+token while `bridge.json` is stable).
#[must_use]
pub fn login_url(port: u16, token: &str, ttl_secs: u64) -> String {
    format!(
        "https://atcoder.jp/login#{}&ac-service={port}.{token}",
        pairing_fragment(port, token, ttl_secs)
    )
}

/// `ac-turnstile=<port>.<token>` fragment for the submit wake-up URL.
#[must_use]
pub fn turnstile_fragment(port: u16, token: &str) -> String {
    format!("ac-turnstile={port}.{token}")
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
    let (program, args): (&str, Vec<String>) = if cfg!(target_os = "macos") {
        ("open", vec![url.to_owned()])
    } else if cfg!(windows) {
        (
            "cmd",
            vec![
                "/c".to_owned(),
                "start".to_owned(),
                String::new(),
                url.to_owned(),
            ],
        )
    } else {
        ("xdg-open", vec![url.to_owned()])
    };
    Command::new(program)
        .args(&args)
        .spawn()
        .map_err(|e| AppError::env(format!("cannot open browser ({program}): {e}")))?;
    Ok(())
}

/// Writes the bundled MV3 extension into `.ac/browser-extension/`,
/// returning the directory. Existing files are overwritten.
///
/// # Errors
///
/// I/O failures.
pub fn export_extension(project: &Project) -> Result<PathBuf> {
    let dir = project.ac_dir().join("browser-extension");
    fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
    for (name, contents) in EXTENSION_FILES {
        let path = dir.join(name);
        fs::write(&path, contents).map_err(|e| io(&path, e))?;
    }
    Ok(dir)
}

/// Removes stale extension exports (used by doctor/cleanup paths).
#[allow(dead_code)]
pub fn remove_extension(project: &Project) -> Result<()> {
    let dir = project.ac_dir().join("browser-extension");
    match fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io(&dir, err)),
    }
}
