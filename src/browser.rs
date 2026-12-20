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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_fragment_roundtrip_shape() {
        let frag = pairing_fragment(41000, "tok.en", 3600);
        assert!(frag.starts_with("ac-login=41000.tok.en."));
        assert!(frag.len() > "ac-login=41000.tok.en.".len());
        // ttl 0 → no expiry marker.
        assert!(pairing_fragment(1, "t", 0).ends_with(".0"));
    }

    #[test]
    fn login_url_carries_both_fragments() {
        let url = login_url(41000, "tok", 0);
        assert!(url.starts_with("https://atcoder.jp/login#ac-login=41000.tok.0"));
        assert!(url.contains("&ac-service=41000.tok"));
    }

    #[test]
    fn windows_open_argv_preserves_fragment_and_ampersand() {
        let url = format!(
            "https://atcoder.jp/login#{}&ac-service=1.t",
            pairing_fragment(1, "t", 0)
        );
        let (program, args) = windows_open_argv(&url);
        assert_eq!(program, "rundll32");
        assert_eq!(args, vec!["url.dll,FileProtocolHandler".to_owned(), url]);
        // The URL must arrive as ONE argument: no shell re-splitting.
        assert_eq!(args.len(), 2);
    }
}
